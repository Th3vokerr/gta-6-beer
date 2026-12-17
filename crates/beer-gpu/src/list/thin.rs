//! List calls that only write down their arguments (`BEER_DEFER_LISTS=1`);
//! what they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title's render workers spend most of their time inside our
//! translation of its list calls. An xperf at a heavy spot (12/07,
//! beer-r4-720p): six recording threads about 55% busy each, 72% of their
//! time inside beer and the driver below it, 28% in the title's own code;
//! the title's submitting thread hands them a phase of work and waits for
//! all of them (66% of its time), so the frame is that loop, while the rest
//! of a 36-thread processor sits idle. On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a
//! list of ours ([`Recording::back`]) the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), many
//! lists at a time. A submission waits until its lists are translated
//! (`crate::queue` takes the lists of ours in their place).
//!
//! The design is upstream's thin lists, made
//! for beer's lists without its line of submissions: the title's submitting
//! thread waits at its submission, and translates the list itself if no
//! thread of ours has begun it.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the console's card looks at when the list runs (descriptor heaps,
//! tables, constants, upload memory, indirect arguments) must stay as it is
//! until the list has run. What D3D12 reads at the call is copied at the
//! call: the arrays and structures passed, and the render target, depth and
//! clear views, whose slots may be written again right after. What the
//! title's thread told us just before the call (a table it filled,
//! `crate::tablefill::noted`; a root view's size, `crate::rootsize`) is
//! taken at the call. A rewrite of a global block's table, once a frame,
//! excludes draws taking snapshots of that table until the rewrite ends
//! ([`drain`]). The rewrite puts a null entry there for a moment.
//!
//! A method not written down here still works: its function reaches the
//! list through `with_state` / `host_list`, which wait until the stream so
//! far is translated and give it the list of ours ([`for_external`]).
//!
//! `BEER_DEFER_LISTS=auto`: lists are written down, and whether threads of
//! ours or the title's own translate them is tried and chosen while the
//! title runs ([`adapt`]).
//!
//! Translating threads: the logical processors less two, at most 8 (the
//! best of 4, 8, 16 and 32 at a heavy spot; more contend inside
//! translation).

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Words after which a stream is handed to the translating threads (384:
/// the best of 128, 384, 1024 and 4096 at a heavy spot).
const CHUNK: usize = 384;

fn chunk() -> usize {
    CHUNK
}

/// Translating threads with a lock of their own of each table ([`LOCKS`]);
/// more share the last.
const MOST_THREADS: usize = 32;

/// Whether list calls are only written down (`BEER_DEFER_LISTS=1`, with a
/// host device).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("BEER_DEFER_LISTS").ok().map(|v| v.trim().to_ascii_lowercase());
        // A hybrid CPU can have eight translator workers competing with
        // title workers on a smaller fast-core set. Compare both routes
        // in the current scene when the title is bound to that subset.
        let restricted = std::thread::available_parallelism()
            .is_ok_and(|total| crate::host::effective_frame_threads() < total.get());
        let auto = asked.as_deref() == Some("auto") || (asked.is_none() && restricted);
        // Default ON in BEER (benchmarked +6.8% city FPS, 100% GPU util); opt out via `BEER_DEFER_LISTS=0`/`off`.
        let enabled = match asked.as_deref() {
            Some("0" | "off" | "false" | "no") => false,
            _ => true,
        };
        if !enabled {
            return false;
        }
        // Asked for but no host device yet: said, so a tester does not take a run without it
        // for one with it (jfm1894 on #3863; every caller today comes after the device).
        if crate::host::host().is_none() {
            tracing::warn!(asked = asked.as_deref(), "BEER_DEFER_LISTS asked for before the host device was made: off for this run");
            return false;
        }
        let _ = AUTO.set(auto);
        start();
        true
    })
}

mod adapt;
mod trace;

/// `BEER_DEFER_LISTS=auto` ([`adapt`]).
static AUTO: OnceLock<bool> = OnceLock::new();
/// Whether threads of ours translate what is handed over now (always with
/// `BEER_DEFER_LISTS=1`; as [`adapt`] decides with `auto`).
static DEFERRING: AtomicBool = AtomicBool::new(true);
static ADAPT: Mutex<Option<adapt::Adapt>> = Mutex::new(None);

fn deferring() -> bool {
    DEFERRING.load(Relaxed)
}

/// A frame the title presented (`crate::host`'s meter): with
/// `BEER_DEFER_LISTS=auto`, tells [`adapt`], which may switch who translates.
pub(crate) fn frame(now: std::time::Instant) {
    if !AUTO.get().copied().unwrap_or(false) {
        return;
    }
    let mut adapt = held(&ADAPT);
    let adapt = adapt.get_or_insert_with(|| {
        tracing::info!("deferred lists (auto): trying threads of ours and the title's own in turn");
        adapt::Adapt::new(now)
    });
    let verdict = adapt.frame(now, crate::draw::drawn());
    DEFERRING.store(adapt.defer(), Relaxed);
    if let Some(v) = verdict {
        tracing::info!(
            ours = v.defer,
            pairs = v.pairs,
            ours_better_in = v.wins,
            score_ours_over_titles = format_args!("{:.3}", v.ratio),
            "deferred lists (auto): {} translate for the next {} s",
            if v.defer { "threads of ours" } else { "the title's threads" },
            adapt::HOLD.as_secs(),
        );
    }
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Calls COM `IUnknown::AddRef` (vtable slot 1) on a non-null object pointer.
///
/// # Safety
/// `ptr` must be null or point to a live COM `Object` whose vtable slot 1 is `AddRef`.
#[inline]
unsafe fn com_add_ref(ptr: This) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: every console/host COM object starts with a vtable pointer whose
    // slot 1 is `extern "system" fn(This) -> u32` (`AddRef`).
    let vtable = unsafe { (*ptr).table() };
    let add_ref: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*vtable.add(1)) };
    add_ref(ptr);
}

/// Calls COM `IUnknown::Release` (vtable slot 2) on a non-null object pointer.
///
/// # Safety
/// `ptr` must match a prior [`com_add_ref`] call on a live COM `Object`.
#[inline]
unsafe fn com_release(ptr: This) {
    if ptr.is_null() {
        return;
    }
    let vtable = unsafe { (*ptr).table() };
    let release: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*vtable.add(2)) };
    release(ptr);
}

fn release_refs(refs: Vec<usize>) {
    for ptr in refs {
        // SAFETY: every entry came from `Front::retain`, which called `com_add_ref`.
        unsafe { com_release(ptr as This) };
    }
}

/// What a title list keeps: the recording being written and its words not
/// handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    /// COM objects (`Pipeline`, `Resource`, `Heap`, `Signature`, ...) referenced
    /// by `words` that have been `AddRef`d on the title thread and will move
    /// into [`Recording`]'s `inner.refs` at [`Self::hand_over`].
    refs: Vec<usize>,
    /// Last object retained for this recording (avoids redundant atomics on
    /// repeated binds of the same PSO/heap).
    last_ref: usize,
    closed: bool,
    submitted: bool,
    /// Blocks [`allocate_upload`] handed out while nothing was recorded (the
    /// list closed): kept until the next reset, as without the deferral.
    unrecorded: Vec<Vec<u8>>,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Pins a COM object pointer (`Pipeline`, `Resource`, `Heap`, `Signature`, ...)
    /// until this recording finishes translating or drops, preventing UAF on
    /// `beer-list-*` translator threads if the title frees the object early.
    #[inline]
    fn retain(&mut self, ptr: This) {
        if self.closed || self.recording.is_none() || ptr.is_null() {
            return;
        }
        let addr = ptr as usize;
        if addr == self.last_ref {
            return;
        }
        // SAFETY: title is actively passing this COM pointer into a list call.
        unsafe { com_add_ref(ptr) };
        self.refs.push(addr);
        self.last_ref = addr;
    }

    /// Lets go of the recording there is: one never submitted is not run
    /// any further (its calls are passed over).
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        // Only this unfinished chunk is still ours. Handed-off chunks move
        // out of self.words and their uploads belong to the translator.
        for (op, args) in commands(&self.words) {
            if op == UPLOAD {
                // SAFETY: allocate_upload records each owned box exactly once.
                unsafe { drop(Box::from_raw(args[0] as *mut Upload)) };
            }
        }
        self.words.clear();
        self.last_ref = 0;
        let refs = std::mem::take(&mut self.refs);
        if !refs.is_empty() {
            release_refs(refs);
        }
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        if self.words.capacity() == 0 && back_lists() {
            // (Given up at its close.)
            self.words = take_word_buf();
        }
        let recording = Arc::new(Recording::new(kind));
        self.recording = Some(recording);
        self.unrecorded.clear();
        self.closed = false;
        self.submitted = false;
        self.retain(pipeline);
        self.put(RESET, &[pipeline as u64]);
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.words.len() >= chunk() {
            self.hand_over();
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        let at = self.words.len();
        self.words.push(0);
        self.words.extend_from_slice(args);
        for blob in blobs {
            let from = self.words.len();
            self.words.resize(from + blob.len().div_ceil(8), 0);
            // SAFETY: the words just made hold the bytes; plain data.
            unsafe {
                std::ptr::copy_nonoverlapping(blob.as_ptr(), self.words.as_mut_ptr().add(from).cast(), blob.len())
            };
        }
        let len = (self.words.len() - at - 1) as u64;
        self.words[at] = op | len << 16;
        if self.words.len() >= chunk() {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        // A closed list records nothing until it begins again: with
        // [`back_lists`] it keeps no buffer meanwhile.
        let words = if self.closed && back_lists() {
            std::mem::take(&mut self.words)
        } else {
            std::mem::replace(&mut self.words, take_word_buf())
        };
        let word_count = words.len() as u64;
        let scheduling = quantum();
        let refs = std::mem::take(&mut self.refs);
        recording.handed.fetch_add(1, Release);
        let schedule = {
            let mut inner = held(&recording.inner);
            // (Counted under the lock, as the translating thread counts what
            // it has done: the work left that [`largest_first`] weighs. Only
            // the switch weighs it.)
            if scheduling {
                add(&recording.handed_words, word_count);
            }
            inner.chunks.push_back(words);
            if !refs.is_empty() {
                inner.refs.extend(refs);
            }
            let newly = !std::mem::replace(&mut inner.scheduled, true);
            if newly && let Some(t) = inner.trace_mut() {
                t.queued = Some(std::time::Instant::now());
            }
            newly
        };
        if !schedule {
            // A thread (of ours, or the title's) is on it and takes this
            // chunk too, in order.
            return;
        }
        // Not deferring: translated here, at once, as without the deferral
        // ([`adapt`]). Not while this thread rewrites a global table: the
        // translation would wait for the rewrite it is inside.
        if !deferring() && !REWRITING.get() {
            recording.clone().run_guarded();
            return;
        }
        if !scheduling {
            held(&READY).queue.push_back(recording.clone());
            WORK.notify_one();
            return;
        }
        // A recording a submission waits for goes first; a thread is woken
        // only if one sleeps (all busy: one takes it at its next chunk).
        let wake = {
            let mut ready = held(&READY);
            if recording.required.load(Acquire) {
                ready.queue.push_front(recording.clone());
            } else {
                ready.queue.push_back(recording.clone());
            }
            ready.idle != 0
        };
        if wake {
            WORK.notify_one();
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Pool> = Mutex::new(Pool::new());

/// The most bytes of streams [`WORDS`] keeps: a stream is usually made with
/// `chunk() + 256` words (5 KiB), so 1,024 of them are 5 MiB. Without a
/// ceiling in bytes, 1,024 streams grown to `16 * CHUNK` words would be kept
/// for good (48 MiB).
const POOL_BYTES: usize = 8 << 20;

/// Streams kept to use again, at most 1,024 and [`POOL_BYTES`].
struct Pool {
    streams: Vec<Vec<u64>>,
    bytes: usize,
}

impl Pool {
    const fn new() -> Self {
        Pool { streams: Vec::new(), bytes: 0 }
    }

    fn take(&mut self) -> Option<Vec<u64>> {
        let s = self.streams.pop()?;
        self.bytes -= s.capacity() * 8;
        Some(s)
    }

    /// Moves `s` into the pool if it fits; else it is left with the caller,
    /// who frees it (after letting go of the pool's lock).
    fn keep(&mut self, s: &mut Vec<u64>) {
        let bytes = s.capacity() * 8;
        if self.streams.len() < 1024 && s.capacity() <= 16 * CHUNK && self.bytes + bytes <= POOL_BYTES {
            s.clear();
            self.bytes += bytes;
            self.streams.push(std::mem::take(s));
        }
    }
}

/// Thread-local word-buffer cache so recording & translator threads recycle
/// 384-word chunks without hitting the global `WORDS` mutex on every hand-over.
const TLS_WORDS_MAX: usize = 8;
const TLS_WORDS_BATCH: usize = 4;

thread_local! {
    static TLS_WORDS: std::cell::RefCell<Vec<Vec<u64>>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn take_word_buf() -> Vec<u64> {
    if let Ok(Some(buf)) = TLS_WORDS.try_with(|c| c.borrow_mut().pop()) {
        return buf;
    }
    let mut pulled = [const { None }; TLS_WORDS_BATCH];
    let mut n = 0;
    {
        let mut pool = held(&WORDS);
        while n < TLS_WORDS_BATCH {
            if let Some(s) = pool.take() {
                pulled[n] = Some(s);
                n += 1;
            } else {
                break;
            }
        }
    }
    if n == 0 {
        return Vec::with_capacity(chunk() + 256);
    }
    let first = pulled[0].take().unwrap();
    if n > 1 {
        let _ = TLS_WORDS.try_with(|c| {
            let mut local = c.borrow_mut();
            for slot in &mut pulled[1..n] {
                if let Some(s) = slot.take() {
                    local.push(s);
                }
            }
        });
    }
    first
}

fn give_back(streams: Vec<Vec<u64>>) {
    give_back_to(streams, &WORDS);
}

/// The thread's own slots first, then `pool`; a stream neither keeps is
/// freed after the pool's lock is let go.
fn give_back_to(streams: Vec<Vec<u64>>, pool: &Mutex<Pool>) {
    if streams.is_empty() {
        return;
    }
    let mut streams = streams.into_iter();
    let kept_local = TLS_WORDS.try_with(|c| {
        let mut local = c.borrow_mut();
        while local.len() < TLS_WORDS_MAX {
            let Some(mut s) = streams.next() else { break };
            if s.capacity() <= 16 * CHUNK {
                s.clear();
                local.push(s);
            }
        }
    });
    if kept_local.is_ok() && streams.len() != 0 {
        let mut words = held(pool);
        for s in streams.as_mut_slice() {
            words.keep(s);
        }
    }
}

/// Recordings with words to translate, waiting for a thread, and how many
/// threads of ours sleep for one (under the same lock, so a hand-over that
/// sees none asleep cannot miss one going to sleep).
struct ReadyQueue {
    queue: VecDeque<Arc<Recording>>,
    idle: usize,
}

impl ReadyQueue {
    const fn new() -> Self {
        Self { queue: VecDeque::new(), idle: 0 }
    }
}

/// Recordings with words to translate, waiting for a thread.
static READY: Mutex<ReadyQueue> = Mutex::new(ReadyQueue::new());
static WORK: Condvar = Condvar::new();

/// Adds `n` to a count only its one writer at a time changes (under the
/// recording's lock): a plain store, published to readers.
fn add(count: &AtomicU64, n: u64) {
    count.store(count.load(Relaxed).wrapping_add(n), Release);
}

/// `BEER_WORKER_QUANTUM=1` (off): the translating threads' order of work.
/// A submission marks every recording of its lists as wanted
/// ([`Recording::required`]) before it closes them; a thread of ours takes
/// a wanted recording before any other, the heaviest first
/// ([`largest_first`]), and one translating a recording nothing waits for
/// gives it back at its next chunk ([`WORKER_QUANTUM`]) when a wanted one is
/// queued. A recording handed over is put first when it is wanted, and a
/// thread is woken only when one sleeps; a submission puts its queued
/// recordings first, heaviest first, translates the first itself, and is
/// woken by a translating thread only when a recording is done; with
/// `BEER_THIN_PRIORITY`'s default the thread translating a wanted one is
/// raised while the submission waits. Without the switch the order is the
/// order of hand-over, as before. Read once.
fn quantum() -> bool {
    #[cfg(test)]
    if let Some(on) = QUANTUM_HERE.get() {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("BEER_WORKER_QUANTUM").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                early_priority = early_env(),
                largest_first = largest_env(),
                "deferred lists: a submission's lists are translated first, the heaviest first (BEER_WORKER_QUANTUM=1)"
            );
        }
        on
    })
}

#[cfg(test)]
thread_local! {
    /// A test's choice of [`quantum`] on its own thread.
    static QUANTUM_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Chunks a thread translates of a recording nothing waits for before it
/// gives it back for a wanted one: one, so wanted work never waits behind
/// the many chunks of a list for a later frame.
const WORKER_QUANTUM: usize = 1;

/// Submissions waiting for their lists' translation now.
static SUBMITTING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// A switch on unless set to `0`, `off`, `false` or `no`.
fn default_on_flag(asked: Option<&str>) -> bool {
    !asked.map(str::trim).is_some_and(|v| {
        v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("no")
    })
}

/// With [`quantum`]: a submission marks its recordings wanted
/// (`BEER_THIN_EARLY_PRIORITY=0` leaves that out).
fn early_priority() -> bool {
    quantum() && early_env()
}

fn early_env() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| default_on_flag(std::env::var("BEER_THIN_EARLY_PRIORITY").ok().as_deref()))
}

/// With [`quantum`]: of the wanted recordings the one with the most words
/// left goes first (`BEER_THIN_LARGEST_FIRST=0`: in the order queued).
fn largest_first() -> bool {
    quantum() && largest_env()
}

fn largest_env() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| default_on_flag(std::env::var("BEER_THIN_LARGEST_FIRST").ok().as_deref()))
}

/// A submission waiting for its lists ([`SUBMITTING`]) while it lives.
struct Submission;

impl Submission {
    fn begin() -> Self {
        SUBMITTING.fetch_add(1, AcqRel);
        Self
    }
}

impl Drop for Submission {
    fn drop(&mut self) {
        SUBMITTING.fetch_sub(1, Release);
    }
}

/// The first wanted recording queued, or with `by_size` the one with the
/// most work left (the first of equals).
fn take_required(ready: &mut VecDeque<Arc<Recording>>, by_size: bool) -> Option<Arc<Recording>> {
    if !by_size {
        let index = ready.iter().position(|r| r.required.load(Acquire))?;
        return ready.remove(index);
    }
    let mut best: Option<(usize, u64)> = None;
    for (i, r) in ready.iter().enumerate() {
        if !r.required.load(Acquire) {
            continue;
        }
        let work = r.remaining_work();
        // Strictly more: equals keep their order.
        if best.is_none_or(|(_, best_work)| work > best_work) {
            best = Some((i, work));
        }
    }
    let (index, _) = best?;
    ready.remove(index)
}

/// What a thread of ours takes next: a wanted recording while a submission
/// waits, else the first queued.
fn take_ready(ready: &mut VecDeque<Arc<Recording>>, submitting: bool, by_size: bool) -> Option<Arc<Recording>> {
    if submitting && let Some(required) = take_required(ready, by_size) {
        return Some(required);
    }
    ready.pop_front()
}

/// At a chunk boundary of `current` (its lock held, before its next chunk
/// is taken): a wanted recording queued in its place, `current` queued at
/// the back with its chunks left, still scheduled, for the thread that
/// takes it next. None when `current` is wanted itself or waited for.
fn handoff(ready: &mut VecDeque<Arc<Recording>>, current: &Arc<Recording>, by_size: bool) -> Option<Arc<Recording>> {
    if current.required.load(Acquire) || current.waiters.load(Acquire) != 0 {
        return None;
    }
    let next = take_required(ready, by_size)?;
    ready.push_back(current.clone());
    Some(next)
}


/// Lists of ours no recording uses (without [`back_lists`]).
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// The most of them kept.
const BACKS_MOST: usize = 256;

/// With [`back_lists`]: lists of ours no recording uses, by the type of
/// their host list (`[0]` direct, `[1]` compute), at most
/// [`BACKS_TYPE_MOST`] of each.
static BACKS_BY_TYPE: [Mutex<Vec<usize>>; 2] = [Mutex::new(Vec::new()), Mutex::new(Vec::new())];
/// 96 in all: each holds its host list and allocator, and a frame's
/// recordings use far fewer at once.
const BACKS_TYPE_MOST: usize = 48;

/// `BEER_BACK_LIST=1` (off): lists of ours are handled off the locks the
/// recording and submitting threads wait on. A translating thread takes or
/// makes the list of ours of a recording without holding the recording's
/// lock (making one creates a host command list); kept lists are pooled by
/// the type of their host list, 48 of each in place of 256 in all, so
/// taking one looks at only its own type; a list closed gives its word
/// buffer up with its last chunk rather than keeping one idle until it is
/// recorded again; and a recording let go of closes its list of ours before
/// its words are given back (the close may still read them). Read once.
fn back_lists() -> bool {
    #[cfg(test)]
    if let Some(on) = BACK_LISTS_HERE.get() {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("BEER_BACK_LIST").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                most = BACKS_TYPE_MOST * 2,
                "deferred lists: lists of ours taken off the recording's lock and kept by type (BEER_BACK_LIST=1)"
            );
        }
        on
    })
}

/// Where lists of ours whose host list is a compute list (`compute`) or not
/// are kept, and the most kept there.
fn backs_pool(compute: bool) -> (&'static Mutex<Vec<usize>>, usize) {
    if back_lists() { (&BACKS_BY_TYPE[usize::from(compute)], BACKS_TYPE_MOST) } else { (&BACKS, BACKS_MOST) }
}

#[cfg(test)]
thread_local! {
    /// A test's choice of [`back_lists`] on its own thread.
    static BACK_LISTS_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Lists of ours kept to use again (a count to log).
#[cfg(any(test, feature = "diagnostics"))]
pub(crate) fn backs_kept() -> usize {
    held(&BACKS).len() + BACKS_BY_TYPE.iter().map(|b| held(b).len()).sum::<usize>()
}

/// A title list's calls, handed over in chunks, and the list of ours they
/// are made on.
pub(crate) struct Recording {
    kind: u32,
    inner: Mutex<Inner>,
    /// Translated to its end.
    done: AtomicBool,
    /// A submission waits for it ([`quantum`]); set before the submission
    /// closes it. A reset begins a new recording.
    required: AtomicBool,
    /// Number of threads currently waiting on [`Self::moved`]; avoids calling
    /// `Condvar::notify_all()` on every chunk when no submitter is waiting.
    waiters: std::sync::atomic::AtomicU32,
    /// Mirror of `inner.back` for lock-free reads once created.
    back_ptr: std::sync::atomic::AtomicUsize,
    /// Told when chunks are translated and when it is done.
    moved: Condvar,
    abandoned: AtomicBool,
    /// Chunks handed over, and translated.
    handed: AtomicU64,
    translated: AtomicU64,
    /// Words handed over, and translated: the work left, finer than chunks
    /// ([`largest_first`]).
    handed_words: AtomicU64,
    translated_words: AtomicU64,
    /// The translator thread running it: its slot in [`WORKER_THREADS`] plus
    /// one, 0 when none is ([`boost_owner`]).
    owner: std::sync::atomic::AtomicUsize,
    /// With [`quantum`]: the translator thread running it and that thread's
    /// turn ([`pack_owner`]), 0 when none is ([`WorkerSlot`]).
    epoch_owner: AtomicU64,
}

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// COM objects (`This`) pinned via `AddRef` for the duration of this
    /// recording; released after `CLOSE` finishes translating or on `Drop`.
    refs: Vec<usize>,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
    /// Threads waiting for a chunk's translation, not the whole: with
    /// [`quantum`] only they, and the waiters at the end, are woken.
    progress_waiters: usize,
    /// Its times, with `BEER_THIN_TRACE_MS` ([`trace`]).
    trace: Option<Arc<trace::RecordingTrace>>,
}

impl Inner {
    /// The times to add to (a submission's report may still hold the ones
    /// so far: those are left to it).
    fn trace_mut(&mut self) -> Option<&mut trace::RecordingTrace> {
        self.trace.as_mut().map(Arc::make_mut)
    }
}

/// `BEER_THIN_TRACE_MS=<ms>` (off): a submission that waits at least that
/// long logs where the time went ([`trace`]). Read once.
fn trace_us() -> u64 {
    static US: OnceLock<u64> = OnceLock::new();
    *US.get_or_init(|| {
        let us = std::env::var("BEER_THIN_TRACE_MS")
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
            .unwrap_or(0)
            .saturating_mul(1_000);
        if us != 0 {
            tracing::info!(
                threshold_us = us,
                "deferred lists: submissions that wait this long log where the time went (BEER_THIN_TRACE_MS)"
            );
        }
        us
    })
}

impl Recording {
    fn new(kind: u32) -> Self {
        Recording {
            kind,
            inner: Mutex::new(Inner {
                trace: (trace_us() != 0).then(Arc::<trace::RecordingTrace>::default),
                ..Inner::default()
            }),
            done: AtomicBool::new(false),
            required: AtomicBool::new(false),
            waiters: std::sync::atomic::AtomicU32::new(0),
            back_ptr: std::sync::atomic::AtomicUsize::new(0),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            handed: AtomicU64::new(0),
            translated: AtomicU64::new(0),
            handed_words: AtomicU64::new(0),
            translated_words: AtomicU64::new(0),
            owner: std::sync::atomic::AtomicUsize::new(0),
            epoch_owner: AtomicU64::new(0),
        }
    }

    /// The work left: words when counted, else chunks.
    #[inline]
    fn remaining_work(&self) -> u64 {
        let words = self.handed_words.load(Relaxed).saturating_sub(self.translated_words.load(Relaxed));
        if words != 0 { words } else { self.handed.load(Relaxed).saturating_sub(self.translated.load(Relaxed)) }
    }

    fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// The list of ours it went to (null: none yet).
    fn back(&self) -> This {
        let p = self.back_ptr.load(Acquire);
        if p != 0 {
            return p as This;
        }
        held(&self.inner).back as This
    }

    /// Takes it out of [`READY`] if no thread has taken it yet: the caller
    /// translates it ([`Self::run`]).
    fn claim(self: &Arc<Self>) -> bool {
        let mut ready = held(&READY);
        match ready.queue.iter().position(|r| Arc::ptr_eq(r, self)) {
            Some(i) => {
                ready.queue.remove(i);
                true
            }
            None => false,
        }
    }

    /// Waits until the chunks handed over so far are translated (and with
    /// `whole`, until it is done); translates it here if no thread of ours
    /// has taken it.
    fn wait(self: &Arc<Self>, whole: bool) {
        let target = self.handed.load(Acquire);
        loop {
            let finished = if whole { self.done() } else { self.translated.load(Acquire) >= target };
            if finished {
                return;
            }
            if self.claim() {
                self.run_guarded();
                continue;
            }
            let inner = held(&self.inner);
            let finished = if whole { self.done() } else { self.translated.load(Acquire) >= target };
            if finished {
                return;
            }
            // (Timed: a chunk handed after the check is told too, but a
            // claim of ours races the thread that takes it.)
            self.wait_for_change(inner, whole, std::time::Duration::from_millis(2), true);
        }
    }

    /// Sleeps until a translating thread tells of a chunk done (`whole`:
    /// of the end) or `timeout` passes: whether it was told. Counted as a
    /// waiter meanwhile, under the lock the translating thread counts its
    /// chunks under; with `boost`, the thread running it is raised then.
    fn wait_for_change(
        self: &Arc<Self>,
        mut inner: std::sync::MutexGuard<'_, Inner>,
        whole: bool,
        timeout: std::time::Duration,
        boost: bool,
    ) -> bool {
        // (Only the switch wakes them apart: [`Self::needs_wake`].)
        let counted = !whole && quantum();
        if counted {
            inner.progress_waiters += 1;
        }
        self.waiters.fetch_add(1, AcqRel);
        if boost {
            boost_owner(self);
        }
        let (mut inner, result) = self.moved.wait_timeout(inner, timeout).unwrap_or_else(|e| e.into_inner());
        self.waiters.fetch_sub(1, Release);
        if counted {
            inner.progress_waiters -= 1;
        }
        !result.timed_out()
    }

    /// Whether a translating thread wakes the waiters after a chunk
    /// (`closed`: the last). With [`quantum`], a submission waiting for the
    /// whole recording is woken only at its end, not to look at a batch still
    /// running after every chunk; one waiting for a chunk is woken at each.
    fn needs_wake(&self, inner: &Inner, closed: bool, quantum: bool) -> bool {
        if quantum {
            inner.progress_waiters != 0 || (closed && self.waiters.load(Acquire) != 0)
        } else {
            self.waiters.load(Acquire) != 0
        }
    }

    /// Translates what there is, here (a thread that does not take
    /// recordings in turn: it finishes this one).
    fn run_guarded(self: &Arc<Self>) {
        let _ = self.run_slice(false, None);
    }

    /// [`Self::run`] on a thread of ours (`worker`, in translator slot
    /// `slot`), which may give the recording back for a wanted one: that one,
    /// to run next ([`handoff`]).
    fn run_slice(self: &Arc<Self>, worker: bool, slot: Option<usize>) -> Option<Arc<Self>> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run(worker, slot)))
            .unwrap_or_else(|_| crate::host::fail(format_args!("a thread that translates lists panicked")))
    }

    /// Translates what there is. Combines recording the previous chunk's
    /// completion with popping the next chunk under a single `self.inner` lock.
    /// With [`quantum`], a thread of ours (`worker`) gives a recording nothing
    /// waits for back at a chunk boundary while a submission waits and a
    /// wanted one is queued: that one comes back, and the thread runs it.
    fn run(self: &Arc<Self>, worker: bool, slot: Option<usize>) -> Option<Arc<Self>> {
        let quantum = quantum();
        let scheduling = worker && quantum;
        let by_size = largest_first();
        // With `BEER_THIN_PRIORITY`'s default, a turn of this thread on the
        // recording ([`WorkerSlot`]): a waiter raises it only for this turn,
        // and the recording a submission waits for raises it itself, also
        // when it becomes wanted later.
        let turn = slot.filter(|_| scheduling && priority_mode() == PriorityMode::Demand).map(|s| {
            let epoch = WORKER_SLOTS[s].begin_recording();
            let token = pack_owner(s, epoch);
            self.epoch_owner.store(token, Release);
            (s, epoch, OwnerGuard { owner: &self.epoch_owner, worker: &WORKER_SLOTS[s], token })
        });
        let raise = || {
            if let Some((s, epoch, _)) = &turn
                && !WORKER_SLOTS[*s].is_boosted()
                && self.required.load(Acquire)
                && SUBMITTING.load(Acquire) != 0
            {
                WORKER_SLOTS[*s].boost_if_epoch(*epoch, true);
            }
        };
        raise();
        let mut completed = 0usize;
        let off_lock = back_lists();
        let mut prev: Option<(Vec<u64>, bool)> = None;
        let mut tracing = false;
        let mut timing = None;
        let mut back: This = std::ptr::null();
        loop {
            let mut need_back = false;
            let (chunk, wake_done) = {
                let mut inner = held(&self.inner);
                if let Some((done_chunk, closed)) = prev.take() {
                    if let Some(sample) = timing.take()
                        && let Some(t) = inner.trace_mut()
                    {
                        t.chunk(sample);
                    }
                    if quantum {
                        add(&self.translated_words, done_chunk.len() as u64);
                    }
                    inner.kept.push(done_chunk);
                    self.translated.fetch_add(1, Release);
                    let wake = self.needs_wake(&inner, closed, quantum);
                    if closed {
                        inner.closed = true;
                        let kept = std::mem::take(&mut inner.kept);
                        let next_chunk = inner.chunks.pop_front();
                        let refs = if next_chunk.is_none() {
                            inner.scheduled = false;
                            std::mem::take(&mut inner.refs)
                        } else {
                            Vec::new()
                        };
                        self.done.store(true, Release);
                        drop(inner);
                        give_back(kept);
                        if !refs.is_empty() {
                            release_refs(refs);
                        }
                        if wake {
                            self.moved.notify_all();
                        }
                        let Some(next_chunk) = next_chunk else {
                            return None;
                        };
                        prev = Some((next_chunk, false));
                        // Re-enter with `next_chunk` already popped below.
                        let (c, _) = prev.take().unwrap();
                        (c, false)
                    } else {
                        completed += 1;
                        if scheduling
                            && SUBMITTING.load(Acquire) != 0
                            && completed.is_multiple_of(WORKER_QUANTUM)
                            && !self.required.load(Acquire)
                            && !inner.chunks.is_empty()
                            && !wake
                            && let Ok(mut ready) = READY.try_lock()
                            && let Some(next) = handoff(&mut ready.queue, self, by_size)
                        {
                            // One running recording exchanged for one queued:
                            // as many to run as before. This one stays
                            // scheduled, queued with its chunks left.
                            if let Some(t) = inner.trace_mut() {
                                t.queued = Some(std::time::Instant::now());
                                t.handoffs += 1;
                            }
                            return Some(next);
                        }
                        let next_chunk = inner.chunks.pop_front();
                        if next_chunk.is_none() {
                            inner.scheduled = false;
                            drop(inner);
                            if wake {
                                self.moved.notify_all();
                            }
                            return None;
                        }
                        (next_chunk.unwrap(), wake)
                    }
                } else {
                    let Some(chunk) = inner.chunks.pop_front() else {
                        inner.scheduled = false;
                        let wake = self.waiters.load(Acquire) != 0;
                        drop(inner);
                        if wake {
                            self.moved.notify_all();
                        }
                        return None;
                    };
                    if let Some(t) = inner.trace_mut() {
                        tracing = true;
                        t.resume(std::time::Instant::now());
                    }
                    if inner.back == 0 && off_lock {
                        // Taken below, with the lock let go.
                        need_back = true;
                    } else {
                        if inner.back == 0 {
                            let b = back_list(self.kind) as usize;
                            inner.back = b;
                            self.back_ptr.store(b, Release);
                        }
                        back = inner.back as This;
                    }
                    (chunk, false)
                }
            };
            if wake_done {
                self.moved.notify_all();
            }
            if need_back {
                // Only this thread runs the recording, so no other takes one
                // meanwhile; the submission and the recording's waiters do
                // not wait behind the pool or a new host list.
                let b = back_list(self.kind) as usize;
                self.back_ptr.store(b, Release);
                held(&self.inner).back = b;
                back = b as This;
            }
            raise();
            // (A global table is read under [`reading`], at each draw.)
            let start = tracing.then(trace::Start::now);
            let (calls, closed) = translate(back, &chunk, &self.abandoned);
            if let Some(start) = start {
                timing = Some(start.finish(calls, closed, worker));
            }
            prev = Some((chunk, closed));
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        let split = back_lists();
        if !split {
            give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        }
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                super::close(inner.back as This);
            }
            let (pool, most) = backs_pool(super::compute_hosted(self.kind));
            let keep = {
                let mut backs = held(pool);
                (backs.len() < most).then(|| backs.push(inner.back)).is_some()
            };
            if !keep {
                // SAFETY: `back_list` made it with `Box::into_raw`; nobody uses it.
                unsafe { drop(Box::from_raw(inner.back as *mut List)) };
            }
        }
        if split {
            // After the close: a recording left in the middle may still
            // name places in its words while its list is closed.
            give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        }
        let refs = std::mem::take(&mut inner.refs);
        if !refs.is_empty() {
            release_refs(refs);
        }
    }
}

/// A list of ours, closed (opened by its stream's first call, a reset).
fn back_list(kind: u32) -> This {
    // One whose host list is of the type the queue of `kind` runs
    // (`super::compute_hosted`: a list keeps the type it was made with, and
    // a queue runs only its own), the newest of them. All are alike unless
    // the host compute queue is a compute queue.
    let compute = super::compute_hosted(kind);
    let kept = {
        let mut backs = held(backs_pool(compute).0);
        // SAFETY: lists of ours nobody uses.
        let at = backs.iter().rposition(|&back| super::compute_hosted(unsafe { (*(back as *const List)).kind }) == compute);
        at.map(|at| backs.swap_remove(at))
    };
    if let Some(back) = kept {
        // SAFETY: a list of ours nobody uses.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    Box::into_raw(super::back_list_boxed(kind)).cast_const().cast()
}

thread_local! {
    /// This thread is one of ours that translates.
    static TRANSLATOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn threads() -> usize {
    if let Ok(raw) = std::env::var("BEER_THIN_THREADS")
        && let Ok(n) = raw.trim().parse::<usize>()
        && n >= 1
    {
        return n.min(MOST_THREADS);
    }
    let cpus = std::thread::available_parallelism().map_or(8, |n| n.get());
    // Empirical 6C/12T A/B benchmark (Ryzen 6C/12T city pure-CPU): 6 translators
    // hit 43.00 median FPS (23.30 ms, cpu_med 6.00 ms) vs 40.80 FPS with 10
    // (+2.20 FPS / +5.4%) because 10 translators oversubscribe 6 physical cores
    // alongside the Xbox title threads. Half logical cores (6 on 12T, 8 on 16T+)
    // keeps both title and translator threads off each other's cores.
    (cpus / 2).clamp(2, 8)
}

/// How the translator threads' priority is set (`BEER_THIN_PRIORITY`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PriorityMode {
    /// `0`, `normal`, `off`: `NORMAL` at all times.
    Normal,
    /// The default: `NORMAL`, so translation that nothing waits for does not
    /// take the title's own threads' cores on a 6- or 8-core processor; a
    /// thread is raised to `ABOVE_NORMAL` while a submission waits on the
    /// recording it translates, and lowered when it is done with it.
    Demand,
    /// `1`, `on`, `above`, `always`: `ABOVE_NORMAL` at all times (0.10's).
    AboveNormal,
    /// `normal-unthrottled`: `NORMAL` at all times, as `Normal`, but kept
    /// off Windows' power throttling as the raised modes are, so a thread
    /// is not parked on a slow core while a submission waits for it.
    NormalUnthrottled,
}

impl PriorityMode {
    fn parse(asked: Option<&str>) -> Self {
        match asked.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("0" | "normal" | "off") => Self::Normal,
            Some("1" | "on" | "true" | "above" | "above_normal" | "always") => Self::AboveNormal,
            Some("normal-unthrottled") => Self::NormalUnthrottled,
            _ => Self::Demand,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Demand => "normal, above_normal while waited on",
            Self::AboveNormal => "above_normal",
            Self::NormalUnthrottled => "normal, not power-throttled",
        }
    }

    /// Whether its threads are kept off Windows' power throttling.
    fn disable_throttling(self) -> bool {
        self != Self::Normal
    }
}

fn priority_mode() -> PriorityMode {
    static MODE: OnceLock<PriorityMode> = OnceLock::new();
    *MODE.get_or_init(|| PriorityMode::parse(std::env::var("BEER_THIN_PRIORITY").ok().as_deref()))
}

/// Each translator thread's handle (0: none), by slot, for [`boost_owner`].
static WORKER_THREADS: [std::sync::atomic::AtomicUsize; MOST_THREADS] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; MOST_THREADS];
/// Whether the slot's thread was raised for a waiter.
static BOOSTED: [AtomicBool; MOST_THREADS] = [const { AtomicBool::new(false) }; MOST_THREADS];
/// Raises (diagnostics).
static BOOSTS: AtomicU64 = AtomicU64::new(0);

fn set_priority(handle: usize, above: bool) {
    use windows_sys::Win32::System::Threading::{SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL};
    let priority = if above { THREAD_PRIORITY_ABOVE_NORMAL } else { THREAD_PRIORITY_NORMAL };
    // SAFETY: a handle of one of our translator threads, open for the process's life.
    unsafe { SetThreadPriority(handle as windows_sys::Win32::Foundation::HANDLE, priority) };
}

/// A submission waits on `rec`: in [`PriorityMode::Demand`], raises the
/// translator thread running it until it is done with it. A thread that
/// finished it meanwhile may stay raised for the recording after; it is
/// lowered when done with that one.
fn boost_owner(rec: &Recording) {
    if priority_mode() != PriorityMode::Demand {
        return;
    }
    if quantum() {
        // Only while the thread is still on it: a turn ended is not raised.
        if let Some((slot, epoch)) = unpack_owner(rec.epoch_owner.load(Acquire)) {
            WORKER_SLOTS[slot].boost_if_epoch(epoch, false);
        }
        return;
    }
    let Some(slot) = rec.owner.load(Acquire).checked_sub(1) else { return };
    let (Some(handle), Some(boosted)) = (WORKER_THREADS.get(slot), BOOSTED.get(slot)) else { return };
    let handle = handle.load(Acquire);
    if handle != 0 && !boosted.swap(true, AcqRel) {
        set_priority(handle, true);
        let raised = BOOSTS.fetch_add(1, Relaxed) + 1;
        if raised >= 64 && raised.is_power_of_two() {
            tracing::debug!(raised, "deferred lists: translator threads raised for waiting submissions");
        }
    }
}

/// The translator thread in `slot` is done with a recording: lowered again
/// if a waiter raised it.
fn unboost(slot: usize) {
    if BOOSTED.get(slot).is_some_and(|b| b.swap(false, AcqRel)) {
        if let Some(handle) = WORKER_THREADS.get(slot).map(|h| h.load(Acquire)).filter(|&h| h != 0) {
            set_priority(handle, false);
        }
    }
}

/// [`Recording::epoch_owner`]: the slot and the turn of the thread running a
/// recording, in one word.
#[inline]
fn pack_owner(slot: usize, epoch: u64) -> u64 {
    ((slot as u64) + 1) | (epoch << 8)
}

#[inline]
fn unpack_owner(packed: u64) -> Option<(usize, u64)> {
    let tag = (packed & 0xff) as usize;
    if tag == 0 || tag > MOST_THREADS {
        return None;
    }
    Some((tag - 1, packed >> 8))
}

/// Sets a translator thread's priority: by `handle`, or with none, this
/// thread's own when `is_self`. Whether Windows took it.
fn set_thread_priority_os(handle: usize, is_self: bool, above_normal: bool) -> bool {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL,
    };
    let target: HANDLE = if handle != 0 {
        handle as HANDLE
    } else if is_self {
        // SAFETY: this thread's pseudo-handle, used here at once.
        unsafe { GetCurrentThread() }
    } else {
        return false;
    };
    let level = if above_normal { THREAD_PRIORITY_ABOVE_NORMAL } else { THREAD_PRIORITY_NORMAL };
    // SAFETY: this thread's pseudo-handle or a translator thread's handle,
    // open for the process's life.
    unsafe { SetThreadPriority(target, level) != 0 }
}

struct WorkerCtrl {
    handle: usize,
    boosted: bool,
}

/// With [`quantum`] and `BEER_THIN_PRIORITY`'s default: a translator thread's
/// raising, by turns. Its `epoch` is odd while it runs a recording and even
/// between them; a waiter raises it only for the turn it saw
/// ([`Recording::epoch_owner`]), so a thread that finished meanwhile is not
/// raised for whatever it runs next. Raising publishes `boosted` and then
/// looks at the turn again, and the thread ends a turn and then looks at
/// `boosted` (both sequentially consistent), so a raise that lands as the
/// turn ends is seen and undone by the thread itself ([`Self::ensure_normal`])
/// before it sleeps or takes a recording nothing waits for.
#[repr(align(64))]
struct WorkerSlot {
    epoch: AtomicU64,
    boosted: AtomicBool,
    ctrl: Mutex<WorkerCtrl>,
}

impl WorkerSlot {
    const fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            boosted: AtomicBool::new(false),
            ctrl: Mutex::new(WorkerCtrl { handle: 0, boosted: false }),
        }
    }

    fn register(&self, handle: usize) {
        held(&self.ctrl).handle = handle;
    }

    #[inline]
    fn is_boosted(&self) -> bool {
        // (Sequentially consistent: the other half of the raise's ordering.)
        self.boosted.load(SeqCst)
    }

    /// A turn begins: its number (odd).
    fn begin_recording(&self) -> u64 {
        self.epoch.fetch_add(1, SeqCst) + 1
    }

    fn end_recording(&self) {
        self.epoch.fetch_add(1, SeqCst);
    }

    fn boost_if_epoch(&self, epoch: u64, is_self: bool) -> bool {
        self.boost_if_epoch_with(epoch, is_self, set_thread_priority_os)
    }

    /// Raises the thread if it is still in turn `epoch` and not raised yet
    /// (`set_prio`: the call to Windows). Whether it raised it now.
    fn boost_if_epoch_with(&self, epoch: u64, is_self: bool, set_prio: impl FnOnce(usize, bool, bool) -> bool) -> bool {
        if epoch & 1 == 0 || self.epoch.load(Acquire) != epoch || self.boosted.load(Acquire) {
            return false;
        }
        let mut ctrl = held(&self.ctrl);
        if ctrl.boosted || self.epoch.load(SeqCst) != epoch {
            return false;
        }
        // Published before the turn is looked at again: a thread ending the
        // turn after this sees it and lowers itself once the lock is let go.
        self.boosted.store(true, SeqCst);
        if self.epoch.load(SeqCst) != epoch {
            self.boosted.store(false, Release);
            return false;
        }
        if set_prio(ctrl.handle, is_self, true) {
            ctrl.boosted = true;
            true
        } else {
            self.boosted.store(false, Release);
            false
        }
    }

    fn ensure_normal(&self) -> bool {
        self.ensure_normal_with(set_thread_priority_os)
    }

    /// The thread itself, raised: lowered to normal again. Whether it was.
    fn ensure_normal_with(&self, mut set_prio: impl FnMut(usize, bool, bool) -> bool) -> bool {
        if !self.is_boosted() {
            return false;
        }
        let mut ctrl = held(&self.ctrl);
        if !ctrl.boosted {
            self.boosted.store(false, Release);
            return false;
        }
        // By its handle, else by this thread's own pseudo-handle.
        let restored = set_prio(ctrl.handle, true, false) || (ctrl.handle != 0 && set_prio(0, true, false));
        if !restored {
            // Still raised; tried again at the next turn. (The thread
            // sleeps either way.)
            drop(ctrl);
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| tracing::warn!("deferred lists: a translator thread could not be lowered to normal"));
            return false;
        }
        ctrl.boosted = false;
        self.boosted.store(false, Release);
        true
    }
}

static WORKER_SLOTS: [WorkerSlot; MOST_THREADS] = [const { WorkerSlot::new() }; MOST_THREADS];

/// A thread's turn on a recording: at its end the recording names no owner
/// (unless given back and taken by another thread meanwhile, which owns it
/// now) and the turn ends.
struct OwnerGuard<'a> {
    owner: &'a AtomicU64,
    worker: &'a WorkerSlot,
    token: u64,
}

impl Drop for OwnerGuard<'_> {
    fn drop(&mut self) {
        let _ = self.owner.compare_exchange(self.token, 0, Release, Relaxed);
        self.worker.end_recording();
    }
}

/// This thread's own handle, usable from other threads (0 when Windows
/// refuses one).
fn own_thread_handle() -> usize {
    use windows_sys::Win32::System::Threading::{GetCurrentThreadId, OpenThread, THREAD_SET_INFORMATION, THREAD_QUERY_LIMITED_INFORMATION};
    // SAFETY: opens the calling thread; the handle is kept for the process's life.
    let h = unsafe { OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION, 0, GetCurrentThreadId()) };
    h as usize
}

fn start() {
    let n = threads();
    let mode = priority_mode();
    let scheduling = quantum();
    let by_size = largest_first();
    let boost_prio = mode.disable_throttling();
    let fast_cores = matches!(
        std::env::var("BEER_THIN_CORES").ok().as_deref().map(str::trim),
        Some("1" | "fast" | "pcores" | "FAST" | "PCORES")
    );
    for i in 0..n {
        let worker = move || {
            TRANSLATOR.set(true);
            SHARD.set(i.min(MOST_THREADS - 1));
            if fast_cores {
                crate::host::frame_thread();
            }
            if boost_prio {
                crate::host::disable_thread_power_throttling();
            }
            if mode == PriorityMode::AboveNormal {
                // SAFETY: plain call on our own translator thread.
                unsafe {
                    use windows::Win32::System::Threading::{
                        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
                    };
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
                }
            }
            let slot = i.min(MOST_THREADS - 1);
            // With `BEER_WORKER_QUANTUM=1`, raised by turns ([`WorkerSlot`]).
            let turns = scheduling && mode == PriorityMode::Demand && i < MOST_THREADS;
            if turns {
                WORKER_SLOTS[slot].register(own_thread_handle());
            } else if mode == PriorityMode::Demand && i < MOST_THREADS {
                WORKER_THREADS[slot].store(own_thread_handle(), Release);
            }
            loop {
                let mut recording = {
                    let mut ready = held(&READY);
                    // Raised and about to sleep: lowered first (once, off the
                    // queue's lock; the queue is looked at again after).
                    if turns && ready.queue.is_empty() && WORKER_SLOTS[slot].is_boosted() {
                        drop(ready);
                        WORKER_SLOTS[slot].ensure_normal();
                        ready = held(&READY);
                    }
                    loop {
                        let next = if scheduling {
                            take_ready(&mut ready.queue, SUBMITTING.load(Acquire) != 0, by_size)
                        } else {
                            ready.queue.pop_front()
                        };
                        if let Some(r) = next {
                            break r;
                        }
                        // (Only the switch's hand-over looks at the count.)
                        if scheduling {
                            ready.idle += 1;
                        }
                        ready = WORK.wait(ready).unwrap_or_else(|e| e.into_inner());
                        if scheduling {
                            ready.idle -= 1;
                        }
                    }
                };
                // (Only with `BEER_WORKER_QUANTUM=1` does a recording come
                // back for a wanted one, which this thread runs next.)
                loop {
                    let next = if turns {
                        // Raised for a submission that no longer waits on
                        // this one: lowered before it.
                        if WORKER_SLOTS[slot].is_boosted()
                            && (!recording.required.load(Acquire) || SUBMITTING.load(Acquire) == 0)
                        {
                            WORKER_SLOTS[slot].ensure_normal();
                        }
                        recording.run_slice(true, Some(slot))
                    } else if mode == PriorityMode::Demand && i < MOST_THREADS {
                        recording.owner.store(slot + 1, Release);
                        let next = recording.run_slice(true, Some(slot));
                        recording.owner.store(0, Release);
                        unboost(slot);
                        next
                    } else {
                        recording.run_slice(true, None)
                    };
                    match next {
                        Some(next) => recording = next,
                        None => break,
                    }
                }
            }
        };
        if let Err(e) = crate::pipeline::worker_builder().name(format!("beer-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "deferred lists: a thread less to translate them");
        }
    }
    tracing::info!(
        threads = n,
        priority = mode.label(),
        cores = if fast_cores { "fast" } else { "all" },
        "deferred lists: list calls are written down and translated by threads of ours (BEER_DEFER_LISTS=1, or auto: as tried)"
    );
}

/// The front of a title list whose calls are written down, for its
/// recording methods: without the lock, as the title records a list on one
/// thread at a time.
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { (*this.cast_mut().cast::<List>()).thin.get_mut() }.unwrap_or_else(|e| e.into_inner())
}

/// The front for the calls that may come from another thread than the one
/// recording (close, reset, upload blocks, a submission, a look-up made
/// outside the stream): locked with `BEER_LIST_LOCKFREE=1`, which takes the
/// other locks away from the recorder; as [`front`] otherwise. The guard is
/// let go before waiting for a translation or taking another front.
fn locked_front<'a>(this: This) -> FrontRef<'a> {
    if super::lockfree() {
        // SAFETY: a live front.
        FrontRef::Locked(held(unsafe { &(*this.cast::<List>()).thin }))
    } else {
        FrontRef::Own(front(this))
    }
}

/// [`locked_front`]'s front.
enum FrontRef<'a> {
    Locked(std::sync::MutexGuard<'a, Front>),
    Own(&'a mut Front),
}

impl std::ops::Deref for FrontRef<'_> {
    type Target = Front;
    fn deref(&self) -> &Front {
        match self {
            FrontRef::Locked(guard) => guard,
            FrontRef::Own(own) => own,
        }
    }
}

impl std::ops::DerefMut for FrontRef<'_> {
    fn deref_mut(&mut self) -> &mut Front {
        match self {
            FrontRef::Locked(guard) => guard,
            FrontRef::Own(own) => own,
        }
    }
}

/// Whether `this` is a title list whose calls are written down.
pub(crate) fn is_front(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    // SAFETY: an object whose first field is its function table.
    let table = unsafe { this.cast::<*const ()>().read() };
    table == super::THIN_FUNCTIONS.0.as_ptr().cast() || table == super::NEWER_THIN_FUNCTIONS.0.as_ptr().cast()
}

/// The list of ours to use for `this` now, for a call made outside the
/// stream (a method not written down, an upscaler's or a ray tracing
/// build's recording): what was handed over before is translated first, so
/// the call takes its place in order. `this` itself if it is not a title
/// list written down; null if it has no recording.
pub(crate) fn for_external(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    let recording = {
        let mut front = locked_front(this);
        front.hand_over();
        front.recording.clone()
    };
    let Some(recording) = recording else {
        return std::ptr::null();
    };
    recording.wait(false);
    recording.back()
}

/// The list a submission of `this` will name in its place ([`submitted`]):
/// the list of ours of its recording so far (no wait), else `this`.
pub(crate) fn submitted_as(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    match &locked_front(this).recording {
        Some(recording) => recording.back(),
        None => this,
    }
}

/// The lists of ours for the title lists of a submission, in order, each
/// translated to its end (lists not written down as they are).
///
/// Batch-aware submission drain (BEER Wave 8): closes and marks every front
/// list in the batch upfront, promotes still-queued recordings of this
/// blocking submission to the front of [`READY`] ahead of next-frame lists,
/// and lets the submitting thread steal & translate any queued recording in
/// the batch before ever sleeping on a condvar.
pub(crate) fn submitted(lists: &[This]) -> Vec<This> {
    if quantum() {
        return submitted_scheduled(lists);
    }
    let thin_t0 = std::time::Instant::now();
    let mut times = SubmitTimes::new();
    let mut out = Vec::with_capacity(lists.len());
    let mut slots: Vec<Option<Arc<Recording>>> = Vec::with_capacity(lists.len());
    let mut pending: Vec<Arc<Recording>> = Vec::new();
    for &l in lists {
        if !is_front(l) {
            out.push(l);
            slots.push(None);
            continue;
        }
        let mut front = locked_front(l);
        front.close();
        front.submitted = true;
        if let Some(recording) = front.recording.clone() {
            if !recording.done() {
                pending.push(recording.clone());
            }
            out.push(std::ptr::null());
            slots.push(Some(recording));
        }
    }
    times.closed(thin_t0, pending.len());
    if !pending.is_empty() {
        // Promote every queued recording in this blocking submission to the
        // front of `READY` (preserving batch order) and immediately claim one
        // for this thread if available.
        let mut first_claimed: Option<Arc<Recording>> = None;
        {
            let mut ready = held(&READY);
            let ready = &mut ready.queue;
            if !ready.is_empty() {
                let mut promoted: Vec<Arc<Recording>> = Vec::new();
                for rec in &pending {
                    if !rec.done()
                        && let Some(pos) = ready.iter().position(|r| Arc::ptr_eq(r, rec))
                        && let Some(r) = ready.remove(pos)
                    {
                        promoted.push(r);
                    }
                }
                if let Some((first, rest)) = promoted.split_first() {
                    first_claimed = Some(first.clone());
                    for r in rest.iter().rev() {
                        ready.push_front(r.clone());
                    }
                }
            }
        }
        if let Some(rec) = first_claimed {
            times.inline(&rec);
        }
        // Drain all remaining incomplete recordings: prefer stealing any
        // queued item in this batch over sleeping on an in-flight item.
        loop {
            pending.retain(|r| !r.done());
            if pending.is_empty() {
                break;
            }
            let claimed = {
                let mut ready = held(&READY);
                let mut found = None;
                for rec in &pending {
                    if let Some(pos) = ready.queue.iter().position(|r| Arc::ptr_eq(r, rec)) {
                        found = ready.queue.remove(pos);
                        break;
                    }
                }
                found
            };
            if let Some(rec) = claimed {
                times.inline(&rec);
                continue;
            }
            // All remaining recordings are actively running on `beer-list-*`
            // threads; wait briefly on the first one.
            let target = &pending[0];
            let inner = held(&target.inner);
            if !target.done() {
                let slept = times.sleeping();
                target.waiters.fetch_add(1, AcqRel);
                let res = target.moved.wait_timeout(inner, std::time::Duration::from_millis(1));
                target.waiters.fetch_sub(1, Release);
                drop(res);
                times.slept(slept);
            }
        }
    }
    let last_done = times.last_done(&slots, thin_t0);
    let mut final_out = Vec::with_capacity(out.len());
    for (i, slot) in slots.into_iter().enumerate() {
        match slot {
            None => final_out.push(out[i]),
            Some(recording) => {
                let back = recording.back();
                if !back.is_null() {
                    final_out.push(back);
                }
            }
        }
    }
    let total_us = thin_t0.elapsed().as_micros() as u64;
    crate::host::note_hitch_us(crate::host::HITCH_THIN_WAIT, total_us);
    times.report(total_us, lists.len(), last_done, thin_t0);
    final_out
}

/// A submission's own time, with `BEER_THIN_TRACE_MS` ([`trace`]): closing
/// its lists, translating some here, sleeping for the rest.
struct SubmitTimes {
    threshold: u64,
    closed_us: u64,
    inline_us: u64,
    sleep_us: u64,
    inline_lists: usize,
    waits: usize,
    incomplete: usize,
}

impl SubmitTimes {
    fn new() -> Self {
        SubmitTimes {
            threshold: trace_us(),
            closed_us: 0,
            inline_us: 0,
            sleep_us: 0,
            inline_lists: 0,
            waits: 0,
            incomplete: 0,
        }
    }

    /// The lists are closed; `incomplete` of them not translated yet.
    fn closed(&mut self, t0: std::time::Instant, incomplete: usize) {
        if self.threshold != 0 {
            self.closed_us = t0.elapsed().as_micros() as u64;
            self.incomplete = incomplete;
        }
    }

    /// Translates `rec` here.
    fn inline(&mut self, rec: &Arc<Recording>) {
        let start = (self.threshold != 0).then(std::time::Instant::now);
        rec.run_guarded();
        if let Some(start) = start {
            self.inline_us += start.elapsed().as_micros() as u64;
            self.inline_lists += 1;
        }
    }

    fn sleeping(&self) -> Option<std::time::Instant> {
        (self.threshold != 0).then(std::time::Instant::now)
    }

    fn slept(&mut self, start: Option<std::time::Instant>) {
        if let Some(start) = start {
            self.sleep_us += start.elapsed().as_micros() as u64;
            self.waits += 1;
        }
    }

    /// Of a long submission's recordings, the times of the one that
    /// finished last.
    fn last_done(&self, slots: &[Option<Arc<Recording>>], t0: std::time::Instant) -> Option<Arc<trace::RecordingTrace>> {
        if self.threshold != 0 && t0.elapsed().as_micros() >= u128::from(self.threshold) {
            trace::last_done(slots, t0)
        } else {
            None
        }
    }

    fn report(self, total_us: u64, lists: usize, last_done: Option<Arc<trace::RecordingTrace>>, t0: std::time::Instant) {
        if self.threshold == 0 || total_us < self.threshold {
            return;
        }
        tracing::info!(
            total_us,
            closed_us = self.closed_us,
            inline_us = self.inline_us,
            sleep_us = self.sleep_us,
            inline_lists = self.inline_lists,
            waits = self.waits,
            incomplete = self.incomplete,
            lists,
            other_us = total_us.saturating_sub(self.closed_us + self.inline_us + self.sleep_us),
            "deferred lists: submission time on the calling thread"
        );
        if let Some(t) = last_done {
            t.report(t0);
        }
    }
}

/// Puts the queued ones of a submission's `pending` recordings first in
/// `queue`, the heaviest first with `by_size` (the order of the submission's
/// lists is not changed, only the order they are translated in): the first,
/// for the submitting thread to translate, and how many sleeping threads to
/// wake for the rest.
fn promote_pending(
    pending: &mut [Arc<Recording>],
    queue: &Mutex<ReadyQueue>,
    by_size: bool,
) -> (Option<Arc<Recording>>, usize) {
    if by_size && pending.len() > 1 {
        // Each key once: the threads of ours go on while this sorts.
        pending.sort_by_cached_key(|r| std::cmp::Reverse(r.remaining_work()));
    }
    let mut promoted = smallvec::SmallVec::<[Arc<Recording>; 8]>::new();
    let mut ready = held(queue);
    if ready.queue.is_empty() {
        return (None, 0);
    }
    // For a large batch, scan the ready queue once while its lock is held.
    // Preserve the requested order, and leave unrelated work in FIFO order.
    if pending.len() >= 8 && ready.queue.len() >= 8 {
        let ranks: std::collections::HashMap<_, _> = pending
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, rec)| !rec.done())
            .map(|(rank, rec)| (Arc::as_ptr(rec), rank))
            .collect();
        let mut found = smallvec::SmallVec::<[(usize, Arc<Recording>); 8]>::new();
        let len = ready.queue.len();
        for _ in 0..len {
            let Some(rec) = ready.queue.pop_front() else { break };
            if let Some(&rank) = ranks.get(&Arc::as_ptr(&rec)) {
                found.push((rank, rec));
            } else {
                ready.queue.push_back(rec);
            }
        }
        found.sort_unstable_by_key(|(rank, _)| *rank);
        promoted.extend(found.into_iter().map(|(_, rec)| rec));
    } else {
        for rec in pending {
            if !rec.done()
                && let Some(pos) = ready.queue.iter().position(|r| Arc::ptr_eq(r, rec))
                && let Some(r) = ready.queue.remove(pos)
            {
                promoted.push(r);
            }
        }
    }
    let mut ordered = promoted.into_iter();
    let first = ordered.next();
    let remaining = ordered.len();
    for r in ordered.rev() {
        ready.queue.push_front(r);
    }
    let wake = remaining.min(ready.idle);
    (first, wake)
}

fn wake_workers(count: usize) {
    if count > 1 {
        WORK.notify_all();
    } else if count == 1 {
        WORK.notify_one();
    }
}

/// [`submitted`] with `BEER_WORKER_QUANTUM=1` ([`quantum`]): every recording
/// of the batch not done yet is marked wanted before any is closed, so a
/// thread waking or at a chunk boundary sees the whole batch; the queued
/// ones go first, the heaviest first, and the submitting thread translates
/// the first itself and any other still queued before it waits; the threads
/// running the rest are raised (`BEER_THIN_PRIORITY`'s default) while it
/// waits; and it is woken when a recording is done (or after 5 ms, when it
/// looks at the queue again).
fn submitted_scheduled(lists: &[This]) -> Vec<This> {
    let thin_t0 = std::time::Instant::now();
    let mut times = SubmitTimes::new();
    let prioritize = early_priority();
    let by_size = largest_first();
    let demand_boost = priority_mode() == PriorityMode::Demand;
    let mut priority = None;
    let mut out = Vec::with_capacity(lists.len());
    let mut slots: Vec<Option<Arc<Recording>>> = Vec::with_capacity(lists.len());
    let mut pending: Vec<Arc<Recording>> = Vec::new();
    // Marked before any list is closed, so the large lists near the end of
    // the batch are wanted as early as the first.
    if prioritize && lists.len() > 1 {
        for &l in lists {
            if is_front(l)
                && let Some(r) = &locked_front(l).recording
                && !r.done()
            {
                priority.get_or_insert_with(Submission::begin);
                r.required.store(true, Release);
            }
        }
    }
    for &l in lists {
        if !is_front(l) {
            out.push(l);
            slots.push(None);
            continue;
        }
        let mut front = locked_front(l);
        // Threads of ours may take work while this closes the rest.
        if prioritize
            && let Some(r) = &front.recording
            && !r.done()
        {
            priority.get_or_insert_with(Submission::begin);
            r.required.store(true, Release);
        }
        front.close();
        front.submitted = true;
        if let Some(recording) = front.recording.clone() {
            if !recording.done() {
                pending.push(recording.clone());
            }
            out.push(std::ptr::null());
            slots.push(Some(recording));
        }
    }
    times.closed(thin_t0, pending.len());
    if !pending.is_empty() {
        // The threads already translating a recording of the batch are
        // raised now, to run beside the translation made here.
        if demand_boost {
            for rec in &pending {
                boost_owner(rec);
            }
        }
        let (first, wake) = promote_pending(&mut pending, &READY, by_size);
        wake_workers(wake);
        if let Some(rec) = first {
            times.inline(&rec);
        }
        // Translate here any recording of the batch still queued before
        // waiting for one a thread of ours runs.
        let mut check_ready = true;
        loop {
            pending.retain(|r| !r.done());
            if pending.is_empty() {
                break;
            }
            if check_ready {
                let claimed = {
                    let mut ready = held(&READY);
                    let mut found = None;
                    for rec in &pending {
                        if let Some(pos) = ready.queue.iter().position(|r| Arc::ptr_eq(r, rec)) {
                            found = ready.queue.remove(pos);
                            break;
                        }
                    }
                    found
                };
                if let Some(rec) = claimed {
                    times.inline(&rec);
                    continue;
                }
                // The rest run on threads of ours, closed and wanted: none is
                // given back to the queue while the submission waits, so the
                // queue is looked at again only after a wait times out.
                check_ready = false;
            }
            if demand_boost {
                for rec in &pending {
                    boost_owner(rec);
                }
            }
            let target = &pending[0];
            let inner = held(&target.inner);
            if !target.done() {
                let slept = times.sleeping();
                if !target.wait_for_change(inner, true, std::time::Duration::from_millis(5), false) {
                    check_ready = true;
                }
                times.slept(slept);
            }
        }
    }
    drop(priority);
    let last_done = times.last_done(&slots, thin_t0);
    // The submission's lists in order; a recording with no list of ours
    // leaves its place out.
    let mut written = 0;
    for (i, slot) in slots.into_iter().enumerate() {
        let list = match slot {
            None => out[i],
            Some(recording) => {
                let back = recording.back();
                if back.is_null() {
                    continue;
                }
                back
            }
        };
        out[written] = list;
        written += 1;
    }
    out.truncate(written);
    let total_us = thin_t0.elapsed().as_micros() as u64;
    crate::host::note_hitch_us(crate::host::HITCH_THIN_WAIT, total_us);
    times.report(total_us, lists.len(), last_done, thin_t0);
    out
}

/// Before the title rewrites a global block's table (once a frame): while the
/// returned guard lives, each persistent table this thread writes is kept from
/// the draws being translated, from its first write on ([`table_writing`]).
/// The caller lets one rewrite run at a time (the front end's lock): a rewrite
/// takes tables' locks in the order it writes them. (Waiting first for
/// everything handed over to be translated cost the title's threads ~119 ms a
/// frame at a heavy spot.)
pub(crate) fn drain() -> Option<Rewriting> {
    on().then(Rewriting::begin)
}

/// The title's persistent tables: 62 global blocks, two frame halves each. A
/// set of them is a `u128`; more tables would share locks.
const TABLES: usize = 128;

/// Per persistent table, a lock per translating thread (and one for the
/// others), each on its own cache line: a draw being translated reads a table
/// under its thread's ([`reading`]); a rewrite takes them all. With one lock
/// for all tables every draw stayed out of any rewrite: in a trace of a heavy
/// spot, seven or eight of eight translating threads stood at it a quarter of
/// the time a submission waited for them. A draw holds one table's lock at a
/// time and waits for no other, so a rewrite may take them in any order.
#[repr(align(64))]
struct Shard(std::sync::RwLock<()>);
const SHARDS: usize = MOST_THREADS + 1;
static LOCKS: [[Shard; SHARDS]; TABLES] = [const { [const { Shard(std::sync::RwLock::new(())) }; SHARDS] }; TABLES];

/// The locks a table has in use: one for each translating thread and one for
/// the others.
fn lanes() -> usize {
    static LANES: OnceLock<usize> = OnceLock::new();
    *LANES.get_or_init(|| threads().min(MOST_THREADS) + 1)
}

thread_local! {
    /// This thread's lock of each table.
    static SHARD: std::cell::Cell<usize> = const { std::cell::Cell::new(MOST_THREADS) };
    /// A rewrite is under way on this thread (what it hands over then goes to
    /// threads of ours, whatever [`adapt`] says), the tables it has locked,
    /// and their locks.
    static REWRITING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LOCKED: std::cell::Cell<u128> = const { std::cell::Cell::new(0) };
    static HELD: std::cell::RefCell<Vec<std::sync::RwLockWriteGuard<'static, ()>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A rewrite of a global table under way on this thread (not `Send`: the locks
/// it takes are the thread's).
pub(crate) struct Rewriting(std::marker::PhantomData<*const ()>);

impl Rewriting {
    fn begin() -> Self {
        REWRITING.set(true);
        Rewriting(std::marker::PhantomData)
    }
}

impl Drop for Rewriting {
    fn drop(&mut self) {
        REWRITING.set(false);
        LOCKED.set(0);
        HELD.with_borrow_mut(Vec::clear);
    }
}

/// Whether this thread is rewriting a global table.
pub(crate) fn rewriting() -> bool {
    REWRITING.get()
}

/// Persistent table `i` is about to be written on this thread: in a rewrite,
/// no draw reads it until the rewrite ends.
pub(crate) fn table_writing(i: u32) {
    if i as usize >= TABLES {
        // Tables past the locks' count share them (more waiting, no lock missed): said once.
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!(table = i, locks = TABLES, "deferred lists: a table past the lock count; it shares a lock"));
    }
    let table = i as usize % TABLES;
    if !REWRITING.get() || LOCKED.get() >> table & 1 != 0 {
        return;
    }
    HELD.with_borrow_mut(|held| {
        let shards = &LOCKS[table][..lanes()];
        // Grow before taking the first lane so allocation never stalls
        // readers behind a partially acquired table.
        held.reserve(shards.len());
        held.extend(shards.iter().map(|s| s.0.write().unwrap_or_else(|e| e.into_inner())));
    });
    LOCKED.set(LOCKED.get() | 1 << table);
}

/// Protect a draw's snapshot of table `i` and its write count. Descriptor
/// construction can proceed from those words after releasing this guard.
pub(crate) fn reading(i: u32) -> Option<std::sync::RwLockReadGuard<'static, ()>> {
    if !on() {
        return None;
    }
    let lane = SHARD.get().min(lanes() - 1);
    Some(LOCKS[i as usize % TABLES][lane].0.read().unwrap_or_else(|e| e.into_inner()))
}

// ---------------------------------------------------------------------------
// The words of a call.

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
    /// Retain any COM object pointer carried by this argument.
    #[inline]
    fn retain(self, _front: &mut Front) {}
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64);
impl Word for This {
    #[inline]
    fn word(self) -> u64 {
        self as u64
    }
    #[inline]
    fn unword(w: u64) -> Self {
        w as This
    }
    #[inline]
    fn retain(self, front: &mut Front) {
        front.retain(self);
    }
}
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// The methods whose arguments are all plain values: the one the title
/// calls, and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            let f = front(this);
            $(Word::retain($a, f);)*
            f.put(Plain::$op as u64, &[$(Word::word($a)),*]);
        })*
        /// Whether `op` was one of them; made on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    let _ = $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    QUAD_MASK quad_mask = state::quad_mask, (mask: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    BEGIN_QUERY begin_query = super::begin_query, (heap: This, kind: u32, index: u32);
    END_QUERY end_query = super::end_query, (heap: This, kind: u32, index: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u32, mask: u32, flags: u32);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64, flags: u32);
    SYNC_CACHE sync_cache = super::sync_cache, (flags: u32, control: u32, address: u64, size: u64);
    SYNC_WAIT sync_wait = super::sync_wait, (flags: u32, control: u32, address: u64, size: u64);
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
const TABLE: u64 = after(17);
const ROOT_VIEW: u64 = after(18);
// after(19) .. after(21): UAV clears and discards, recorded where the list has them (not in this line:
// its list table leaves those methods unimplemented, so they are not written down).

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A render target or depth view's record: as large as `RtvRecord` (the
/// title's view slots are 128 bytes apart).
const RECORD: usize = size_of::<crate::descriptor::RtvRecord>().div_ceil(8);
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a view slot the title passes (larger than a record).
        unsafe {
            std::ptr::copy_nonoverlapping(
                handle as *const u8,
                words.as_mut_ptr().cast(),
                size_of::<crate::descriptor::RtvRecord>(),
            )
        };
    }
    words
}

// ---------------------------------------------------------------------------
// The methods that write their calls down.

extern "system" fn list_close(this: This) -> HRESULT {
    locked_front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    locked_front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}

/// A block handed out by [`allocate_upload`]: ours until the list of ours
/// takes it (its stream's `UPLOAD`), or until a recording let go of before
/// its chunk was handed over frees it ([`Front::leave`]).
struct Upload {
    block: Vec<u8>,
    place: u64,
    size: u64,
    #[cfg(test)]
    _lifetime: Option<Arc<()>>,
}

/// As [`super::allocate_upload`]: the block is made now (the title writes
/// it at once); the list of ours keeps it and its state is told its range
/// in order.
extern "system" fn allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    let (size, align) = (u64::from(size), (alignment as usize).max(16));
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let mut f = locked_front(this);
    let mut block = vec![0u8; len];
    let start = block.as_mut_ptr();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    if f.closed || f.recording.is_none() {
        // Not null: without the deferral a block is handed out whatever the
        // list's state, and the title reads through what it is given.
        f.unrecorded.push(block);
        return place;
    }
    // (Moving the vector keeps its heap block where it is.)
    let upload = Box::new(Upload {
        block,
        place: place as u64,
        size,
        #[cfg(test)]
        _lifetime: None,
    });
    f.put(UPLOAD, &[Box::into_raw(upload) as u64]);
    place
}

extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        let f = front(this);
        // SAFETY: the title passes `count` barriers.
        let slice = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
        for b in slice {
            f.retain(b.first);
            if b.kind == 1 {
                f.retain(b.second as This);
            }
        }
        f.put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}

/// `D3D12_BARRIER_GROUP` as the title builds it (`crate::barriers`): its
/// records' size by kind (global, texture, buffer).
#[repr(C)]
#[derive(Clone, Copy)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}
const _: () = assert!(size_of::<Group>() == 16);
fn group_record_size(kind: u32) -> Option<usize> {
    match kind {
        0 => Some(16),
        1 => Some(64),
        2 => Some(40),
        _ => None,
    }
}
/// The most groups and records a call has (as `crate::barriers` reads them).
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

/// The groups and their records copied: `(count, carried)`, then per group
/// its kind and count, then the records. Not carried (a group of a kind
/// unknown, too many): null groups, which `crate::barriers` takes as a full
/// barrier.
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    let carried = !groups.is_null() && count > 0 && count <= MOST_GROUPS && {
        // SAFETY: the title passes `count` groups.
        let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        gs.iter().all(|g| {
            group_record_size(g.kind).is_some() && (g.count == 0 || (!g.records.is_null() && g.count <= MOST_RECORDS))
        })
    };
    if !carried {
        front(this).put(BARRIER_GROUPS, &[u64::from(count), 0]);
        return;
    }
    // SAFETY: as above.
    let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    let f = front(this);
    // The words and blobs of a usual call (up to eight groups) stay on the
    // stack: this runs for every barrier call the title makes, and the heap
    // vectors it made were freed again at once. The stream is the same.
    let mut args: smallvec::SmallVec<[u64; 10]> = smallvec::SmallVec::with_capacity(2 + gs.len());
    args.push(u64::from(count));
    args.push(1);
    let mut blobs: smallvec::SmallVec<[&[u8]; 8]> = smallvec::SmallVec::with_capacity(gs.len());
    for g in gs {
        args.push(u64::from(g.kind) | u64::from(g.count) << 32);
        let size = group_record_size(g.kind).unwrap_or(0);
        let bytes = bytes_of(g.records, size * g.count as usize);
        // Retain every `ID3D12Resource*` referenced by texture (offset 24, stride 64)
        // or buffer (offset 16, stride 40) barrier records.
        let res_off = match g.kind {
            1 => Some(24usize),
            2 => Some(16usize),
            _ => None,
        };
        if let Some(off) = res_off
            && size >= off + size_of::<usize>()
        {
            for rec in bytes.chunks_exact(size) {
                let raw = usize::from_ne_bytes(rec[off..off + size_of::<usize>()].try_into().unwrap());
                f.retain(raw as This);
            }
        }
        blobs.push(bytes);
    }
    f.put_with(BARRIER_GROUPS, &args, &blobs);
}

extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    let f = front(this);
    if count > 0 {
        // SAFETY: the title passes `count` descriptor heap pointers.
        for &heap in unsafe { std::slice::from_raw_parts(items, count as usize) } {
            f.retain(heap);
        }
    }
    f.put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}

/// A table bound: with the layout of the fill this thread made just before
/// (`crate::tablefill::noted`, taken now: it is this thread's).
fn bind_table(this: This, compute: bool, slot: u32, handle: u64) {
    let noted = crate::tablefill::noted(handle);
    front(this).put(
        TABLE,
        &[u64::from(compute) | u64::from(noted.is_some()) << 1 | u64::from(slot) << 32, handle, noted.unwrap_or(0)],
    );
}
extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
    bind_table(this, true, slot, handle);
}
extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
    bind_table(this, false, slot, handle);
}

/// A root shader resource or unordered access view: with the size the
/// engine's setter stored on this thread (`crate::rootsize`, taken now).
fn root_view(this: This, compute: bool, uav: bool, slot: u32, address: u64) {
    let size = state::root_size(compute, uav, slot, address);
    front(this).put(ROOT_VIEW, &[u64::from(compute) | u64::from(slot) << 32, address, size]);
}
extern "system" fn compute_srv(this: This, slot: u32, address: u64) {
    root_view(this, true, false, slot, address);
}
extern "system" fn graphics_srv(this: This, slot: u32, address: u64) {
    root_view(this, false, false, slot, address);
}
extern "system" fn compute_uav(this: This, slot: u32, address: u64) {
    root_view(this, true, true, slot, address);
}
extern "system" fn graphics_uav(this: This, slot: u32, address: u64) {
    root_view(this, false, true, slot, address);
}

extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, if given { count as usize } else { 0 })],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views 128 bytes apart.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let f = front(this);
    // SAFETY: checked non-null; the title passes copy locations.
    unsafe {
        f.retain((*dst).resource);
        f.retain((*src).resource);
    }
    let boxed = !source_box.is_null();
    f.put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

// ---------------------------------------------------------------------------
// The calls made of the words.

/// The commands of a stream: each one's op and arguments. Abandonment must
/// skip complete payloads, including inline data that happens to look like
/// an upload command, exactly as [`translate`] walks a stream.
fn commands(mut stream: &[u64]) -> impl Iterator<Item = (u64, &[u64])> {
    std::iter::from_fn(move || {
        let (&header, rest) = stream.split_first()?;
        let (args, next) = rest.split_at(((header >> 16) as usize).min(rest.len()));
        stream = next;
        Some((header & 0xffff, args))
    })
}

/// Makes the calls of a stream on `list`: how many, and whether the last
/// one closed it. A recording let go of passes its calls over (all but
/// its reset and close, and the upload blocks it took).
fn translate(list: This, stream: &[u64], abandoned: &AtomicBool) -> (u64, bool) {
    translate_with(list, stream, abandoned, super::lockfree())
}

/// [`translate`]; with `direct` (`BEER_LIST_LOCKFREE=1`) the calls that set
/// draw state or draw are made here on the list of ours ([`direct_call`])
/// rather than through the title's methods, which look the list up again
/// and lock its draw state for each call.
fn translate_with(list: This, stream: &[u64], abandoned: &AtomicBool, direct: bool) -> (u64, bool) {
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut counts = super::ChunkCounts::default();
    let mut skip = abandoned.load(Acquire);
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..(i + 1 + len).min(stream.len())];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = abandoned.load(Acquire);
        }
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let Upload { block, place, size, .. } = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: a list of ours, which this thread translates.
            let back = unsafe { &mut *list.cast_mut().cast::<List>() };
            if direct {
                back.uploads.get_mut().unwrap_or_else(|e| e.into_inner()).push(block);
                if back.host.is_some() && !skip {
                    back.state.get_mut().unwrap_or_else(|e| e.into_inner()).upload_block(place, size);
                }
                continue;
            }
            back.uploads.lock().unwrap_or_else(|e| e.into_inner()).push(block);
            if back.host.is_some() && !skip {
                back.state.lock().unwrap_or_else(|e| e.into_inner()).upload_block(place, size);
            }
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        if direct && direct_call(list, op, w, &mut counts) {
            continue;
        }
        if run_plain(op, list, w) {
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                // (Only whether there is an allocator is looked at.)
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, w[0] as This);
            }
            CLOSE => {
                super::close(list);
                closed = true;
            }
            BARRIER => {
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => {
                let carried = w.get(1) == Some(&1);
                if !carried {
                    super::barrier_groups(list, n as u32, std::ptr::null());
                    continue;
                }
                // On the stack up to eight groups, as they were recorded.
                let mut groups: smallvec::SmallVec<[Group; 8]> = smallvec::SmallVec::with_capacity(n);
                let mut from = 2 + n;
                for k in 0..n {
                    let head = w[2 + k];
                    let (kind, count) = (head as u32, (head >> 32) as u32);
                    let bytes = group_record_size(kind).unwrap_or(0) * count as usize;
                    groups.push(Group { kind, count, records: at(w, from, bytes) });
                    from += bytes.div_ceil(8);
                }
                super::barrier_groups(list, n as u32, groups.as_ptr().cast());
            }
            VIEWPORTS => state::viewports(list, n as u32, at(w, 1, n)),
            SCISSORS => state::scissors(list, n as u32, at(w, 1, n)),
            BLEND_FACTOR => state::blend_factor(list, at(w, 1, n)),
            HEAPS => state::heaps(list, n as u32, at(w, 1, n)),
            COMPUTE_CONSTANTS => {
                state::compute_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            GRAPHICS_CONSTANTS => {
                state::graphics_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            TABLE => {
                let (compute, noted, slot) = (w[0] & 1 != 0, w[0] & 2 != 0, (w[0] >> 32) as u32);
                let (handle, layout) = (w[1], noted.then_some(w[2]));
                with_state(list, |_, s| s.set_table_noted(compute, slot, handle, layout));
            }
            ROOT_VIEW => {
                let (compute, slot) = (w[0] & 1 != 0, (w[0] >> 32) as u32);
                let (address, size) = (w[1], w[2]);
                with_state(list, |_, s| s.set_view(compute, slot, address, size));
            }
            INDEX_BUFFER => state::index_buffer(list, at(w, 1, n)),
            VERTEX_BUFFERS => {
                let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
                state::vertex_buffers(list, w[0] as u32, (w[0] >> 32) as u32, views);
            }
            TARGETS => {
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                state::targets(list, n as u32, handles.as_ptr(), 0, &depth);
            }
            CLEAR_RTV => {
                super::clear_rtv(list, w[1..].as_ptr() as u64, at_or(w, 1 + RECORD), n as u32, at(w, 1 + RECORD + 2, n));
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
    }
    (calls, closed)
}

/// A call of a stream made directly on `list`, a list of ours this thread
/// translates (`BEER_LIST_LOCKFREE=1`): whether `op` was one made here. Each
/// does what the title's method of the call does ([`run_plain`] and the
/// matches of [`translate_with`] make those), in the same order, with the
/// same arguments read from the same words; it only reaches the host list
/// and draw state without looking the list up again ([`super::for_external`]
/// on a list of ours finds itself) and without their lock. Draws and
/// dispatches are counted once for the chunk (`counts`).
fn direct_call(list: This, op: u64, w: &[u64], counts: &mut super::ChunkCounts) -> bool {
    use super::state::items;
    use super::with_back;
    let word = |i: usize| w.get(i).copied().unwrap_or(0);
    let n = w.first().map_or(0, |&n| n as usize);
    match op {
        op if op == Plain::SET_PIPELINE as u64 => {
            let _zone = beer_tracy::zone_fine!("list: set pipeline");
            let pipeline = word(0) as This;
            crate::pipeline::bound(pipeline);
            with_back(list, |_, s| s.set_pipeline(pipeline));
        }
        op if op == Plain::TOPOLOGY as u64 => {
            let topology = word(0) as u32;
            with_back(list, |l, s| s.set_topology(l, topology));
        }
        op if op == Plain::STENCIL_REF as u64 => {
            let reference = word(0) as u32;
            with_back(list, |l, s| s.set_stencil_ref(l, reference));
        }
        op if op == Plain::DEPTH_BOUNDS as u64 => {
            let (min, max): (f32, f32) = (Word::unword(word(0)), Word::unword(word(1)));
            with_back(list, |l, s| s.set_depth_bounds(l, min, max));
        }
        op if op == Plain::QUAD_MASK as u64 => {
            let mask = word(0);
            with_back(list, |_, s| s.set_quad_mask(mask));
        }
        op if op == Plain::COMPUTE_CONSTANT as u64 || op == Plain::GRAPHICS_CONSTANT as u64 => {
            let compute = op == Plain::COMPUTE_CONSTANT as u64;
            let (slot, value, offset) = (word(0) as u32, word(1) as u32, word(2) as u32);
            with_back(list, |_, s| s.set_constants(compute, slot, &[value], offset));
        }
        op if op == Plain::COMPUTE_VIEW as u64 || op == Plain::GRAPHICS_VIEW as u64 => {
            let _zone = beer_tracy::zone_fine!("list: root view");
            let compute = op == Plain::COMPUTE_VIEW as u64;
            let (slot, address) = (word(0) as u32, word(1));
            #[cfg(feature = "diagnostics")]
            crate::writers::view(compute, slot, address, false);
            with_back(list, |_, s| s.set_view(compute, slot, address, 0));
        }
        op if op == Plain::DRAW as u64 => {
            let _zone = beer_tracy::zone_fine!("list: draw");
            counts.draws += 1;
            let (vertices, instances, first, first_instance) = (word(0) as u32, word(1) as u32, word(2) as u32, word(3) as u32);
            with_back(list, |l, s| s.draw(l, vertices, instances, first, first_instance));
        }
        op if op == Plain::DRAW_INDEXED as u64 => {
            let _zone = beer_tracy::zone_fine!("list: draw");
            counts.draws += 1;
            let (indices, instances, first, base, first_instance) =
                (word(0) as u32, word(1) as u32, word(2) as u32, word(3) as i32, word(4) as u32);
            with_back(list, |l, s| s.draw_indexed(l, indices, instances, first, base, first_instance));
        }
        op if op == Plain::DISPATCH as u64 => {
            let _zone = beer_tracy::zone_fine!("list: dispatch");
            counts.dispatches += 1;
            let (x, y, z) = (word(0) as u32, word(1) as u32, word(2) as u32);
            with_back(list, |l, s| s.dispatch(l, x, y, z, false));
        }
        op if op == Plain::DISPATCH_X as u64 => {
            let _zone = beer_tracy::zone_fine!("list: dispatch");
            let (x, y, z, flags) = (word(0) as u32, word(1) as u32, word(2) as u32, word(3) as u32);
            #[cfg(feature = "diagnostics")]
            super::note_dispatch_x_flags(flags);
            counts.dispatches += 1;
            let threads = flags & super::USE_THREAD_DIMENSIONS != 0;
            with_back(list, |l, s| s.dispatch(l, x, y, z, threads));
        }
        op if op == Plain::DISPATCH_MESH as u64 => {
            let _zone = beer_tracy::zone_fine!("list: mesh dispatch");
            counts.draws += 1;
            let (x, y, z) = (word(0) as u32, word(1) as u32, word(2) as u32);
            if y * z != 1 {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!(x, y, z, "mesh dispatches: one with y or z groups; only x is run (said once)"));
            }
            with_back(list, |l, s| s.dispatch_mesh(l, x));
        }
        op if op == Plain::DISPATCH_MESH_X as u64 => {
            let _zone = beer_tracy::zone_fine!("list: mesh dispatch");
            counts.draws += 1;
            let (x, indirect) = (word(0) as u32, word(2));
            if indirect != 0 {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!("mesh dispatches: an indirect one dropped (said once)"));
            } else {
                with_back(list, |l, s| s.dispatch_mesh(l, x));
            }
        }
        TABLE => {
            let (compute, noted, slot) = (w[0] & 1 != 0, w[0] & 2 != 0, (w[0] >> 32) as u32);
            let (handle, layout) = (w[1], noted.then_some(w[2]));
            with_back(list, |_, s| s.set_table_noted(compute, slot, handle, layout));
        }
        ROOT_VIEW => {
            let (compute, slot) = (w[0] & 1 != 0, (w[0] >> 32) as u32);
            let (address, size) = (w[1], w[2]);
            with_back(list, |_, s| s.set_view(compute, slot, address, size));
        }
        COMPUTE_CONSTANTS | GRAPHICS_CONSTANTS => {
            let _zone = beer_tracy::zone_fine!("list: constants");
            let compute = op == COMPUTE_CONSTANTS;
            let (slot, offset, count) = (w[0] as u32, (w[0] >> 32) as u32, w[1] as u32);
            let values = items(at::<u32>(w, 2, count as usize), count);
            with_back(list, |_, s| s.set_constants(compute, slot, values, offset));
        }
        VIEWPORTS => {
            let viewports = items(at::<D3D12_VIEWPORT>(w, 1, n), n as u32);
            with_back(list, |l, s| s.set_viewports(l, viewports));
        }
        SCISSORS => {
            let rects = items(at::<RECT>(w, 1, n), n as u32);
            with_back(list, |l, s| s.set_scissors(l, rects));
        }
        BLEND_FACTOR => {
            // SAFETY: four floats in the stream, or null.
            let factor = unsafe { at::<[f32; 4]>(w, 1, n).as_ref() };
            with_back(list, |l, s| s.set_blend_factor(l, factor));
        }
        HEAPS => {
            let heaps = items(at::<This>(w, 1, n), n as u32);
            with_back(list, |_, s| s.set_heaps(heaps));
        }
        INDEX_BUFFER => {
            let _zone = beer_tracy::zone_fine!("list: index buffer");
            // SAFETY: a view in the stream, or null.
            let view = unsafe { at::<IndexView>(w, 1, n).as_ref() };
            with_back(list, |_, s| s.set_index_buffer(view));
        }
        VERTEX_BUFFERS => {
            let _zone = beer_tracy::zone_fine!("list: vertex buffers");
            let (start, count) = (w[0] as u32, (w[0] >> 32) as u32);
            if w[1] == 0 {
                with_back(list, |_, s| s.clear_vertex_buffers(start, count));
            } else {
                let views = items(at_or::<VertexView>(w, 2), count);
                with_back(list, |_, s| s.set_vertex_buffers(start, views));
            }
        }
        TARGETS => {
            let _zone = beer_tracy::zone_fine!("list: targets");
            let count = n.min(8);
            let mut handles = [0u64; 8];
            let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
            for (k, h) in handles.iter_mut().enumerate().take(count) {
                if w[1] >> k & 1 != 0 {
                    *h = place(k);
                }
            }
            let depth = if w[2] != 0 { place(count) } else { 0 };
            with_back(list, |l, s| s.set_targets(l, &handles[..count], depth));
        }
        _ => return false,
    }
    true
}

/// The table of a list whose calls are written down: that of the others
/// with the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[142] = quad_mask as *const ();
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 56] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (28, begin_query as *const ()),
    (29, end_query as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_srv as *const ()),
    (44, graphics_srv as *const ()),
    (45, compute_uav as *const ()),
    (46, graphics_uav as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync_cache as *const ()),
    (130, sync_wait as *const ()),
    (137, list_reset_x as *const ()),
    // (Kept as they are, written here so the table says so: they do not
    // touch the list.)
    (33, super::ignored_state as *const ()),
    (34, super::ignored_state as *const ()),
    (73, super::ignored_state as *const ()),
    (124, super::ignored_state as *const ()),
];

#[cfg(test)]
mod priority_tests {
    use super::PriorityMode;

    #[test]
    fn translators_are_raised_on_demand_unless_asked_otherwise() {
        for asked in [None, Some(""), Some("demand"), Some("auto"), Some("2")] {
            assert_eq!(PriorityMode::parse(asked), PriorityMode::Demand, "{asked:?}");
        }
        for asked in ["0", "normal", "OFF", " off "] {
            assert_eq!(PriorityMode::parse(Some(asked)), PriorityMode::Normal, "{asked}");
        }
        for asked in ["1", "on", "above", "ABOVE_NORMAL", "always"] {
            assert_eq!(PriorityMode::parse(Some(asked)), PriorityMode::AboveNormal, "{asked}");
        }
    }

    #[test]
    fn normal_unthrottled_changes_only_throttling() {
        assert!(!PriorityMode::Normal.disable_throttling());
        assert!(PriorityMode::Demand.disable_throttling());
        assert!(PriorityMode::AboveNormal.disable_throttling());
        for asked in ["normal-unthrottled", " NORMAL-UNTHROTTLED "] {
            let mode = PriorityMode::parse(Some(asked));
            assert_eq!(mode, PriorityMode::NormalUnthrottled);
            assert!(mode.disable_throttling());
            // Never raised: neither always nor on demand.
            assert_ne!(mode, PriorityMode::AboveNormal);
            assert_ne!(mode, PriorityMode::Demand);
        }
    }
}

#[cfg(test)]
mod scheduler_tests {
    use super::*;

    #[test]
    fn early_priority_and_largest_first_default_on_with_opt_out() {
        for asked in [None, Some(""), Some("1"), Some("on"), Some("true"), Some("yes")] {
            assert!(default_on_flag(asked));
        }
        for asked in ["0", "off", "OFF", "false", "FALSE", "no", " NO "] {
            assert!(!default_on_flag(Some(asked)));
        }
    }

    fn job(required: bool) -> Arc<Recording> {
        let r = Arc::new(Recording::new(0));
        r.required.store(required, Release);
        r
    }

    #[test]
    fn promotion_orders_only_pending_work_and_claims_each_recording_once() {
        let [small, big, tie, running, other] = std::array::from_fn(|_| job(false));
        small.handed.store(10, Release);
        small.translated.store(9, Release);
        big.handed.store(5, Release);
        tie.handed.store(7, Release);
        tie.translated.store(2, Release);
        running.handed.store(20, Release);
        let slots = [small.clone(), big.clone(), running.clone(), tie.clone(), big.clone()];
        for by_size in [false, true] {
            let mut pending = slots.clone();
            let queue = Mutex::new(ReadyQueue {
                queue: VecDeque::from([other.clone(), tie.clone(), small.clone(), big.clone()]),
                idle: 4,
            });
            let (first, wake) = promote_pending(&mut pending, &queue, by_size);
            let first = first.unwrap();
            assert_eq!(wake, 2);
            let expected = if by_size { [&big, &tie, &small] } else { [&small, &big, &tie] };
            assert!(Arc::ptr_eq(&first, expected[0]));
            let ready = held(&queue);
            assert_eq!(ready.queue.len(), 3);
            assert!(Arc::ptr_eq(&ready.queue[0], expected[1]));
            assert!(Arc::ptr_eq(&ready.queue[1], expected[2]));
            assert!(Arc::ptr_eq(&ready.queue[2], &other));
        }
    }

    #[test]
    fn promotion_caps_wake_count_to_idle_workers_and_prefers_word_volume() {
        let [tiny_one_chunk, heavy_one_chunk, multi_chunk] = std::array::from_fn(|_| job(true));
        tiny_one_chunk.handed.store(1, Release);
        tiny_one_chunk.handed_words.store(4, Release);
        heavy_one_chunk.handed.store(1, Release);
        heavy_one_chunk.handed_words.store(360, Release);
        multi_chunk.handed.store(3, Release);
        multi_chunk.handed_words.store(1100, Release);
        multi_chunk.translated_words.store(384, Release); // 716 left > 360 > 4

        let mut pending = [tiny_one_chunk.clone(), heavy_one_chunk.clone(), multi_chunk.clone()];
        let queue = Mutex::new(ReadyQueue {
            queue: VecDeque::from([tiny_one_chunk.clone(), heavy_one_chunk.clone(), multi_chunk.clone()]),
            idle: 1,
        });
        let (first, wake) = promote_pending(&mut pending, &queue, true);
        assert!(Arc::ptr_eq(&first.unwrap(), &multi_chunk));
        // Two more put first, but one thread asleep: one woken.
        assert_eq!(wake, 1);
        let ready = held(&queue);
        assert!(Arc::ptr_eq(&ready.queue[0], &heavy_one_chunk));
        assert!(Arc::ptr_eq(&ready.queue[1], &tiny_one_chunk));
    }

    #[test]
    fn promotion_of_nothing_queued_wakes_nobody() {
        let pending_one = job(true);
        let mut pending = [pending_one.clone()];
        let queue = Mutex::new(ReadyQueue { queue: VecDeque::new(), idle: 3 });
        let (first, wake) = promote_pending(&mut pending, &queue, true);
        assert!(first.is_none());
        assert_eq!(wake, 0);
    }

    #[test]
    fn submission_waits_for_close_but_external_calls_see_each_chunk() {
        QUANTUM_HERE.set(Some(true));
        let rec = job(false);
        let mut inner = held(&rec.inner);
        assert!(!rec.needs_wake(&inner, true, true));
        rec.waiters.store(1, Release);
        assert!(!rec.needs_wake(&inner, false, true));
        assert!(rec.needs_wake(&inner, true, true));
        inner.progress_waiters += 1;
        rec.waiters.fetch_add(1, AcqRel);
        assert!(rec.needs_wake(&inner, false, true));
        assert!(rec.needs_wake(&inner, true, true));
        inner.progress_waiters -= 1;
        rec.waiters.fetch_sub(1, Release);
        assert!(!rec.needs_wake(&inner, false, true));
        assert!(rec.needs_wake(&inner, true, true));
        // Without the switch every chunk wakes a waiter, as before.
        QUANTUM_HERE.set(Some(false));
        assert!(rec.needs_wake(&inner, false, false));
        rec.waiters.store(0, Release);
        assert!(!rec.needs_wake(&inner, true, false));
        QUANTUM_HERE.set(None);
    }

    #[test]
    fn partial_and_close_waiters_are_notified_before_timeout() {
        QUANTUM_HERE.set(Some(true));
        let rec = job(false);
        // A list of ours with no host list: the calls change nothing on the
        // card (a host list would want a reset before its close).
        let back = Box::into_raw(super::upload_tests::closed_list()) as usize;
        held(&rec.inner).back = back;
        rec.back_ptr.store(back, Release);
        for whole in [false, true] {
            {
                let mut inner = held(&rec.inner);
                inner.scheduled = true;
                inner.chunks.push_back(if whole { vec![CLOSE] } else { vec![] });
                rec.handed.fetch_add(1, Release);
            }
            std::thread::scope(|scope| {
                let (tx, rx) = std::sync::mpsc::channel();
                let r = &rec;
                let waiter = scope.spawn(move || {
                    QUANTUM_HERE.set(Some(true));
                    let mut inner = held(&r.inner);
                    tx.send(()).unwrap();
                    while if whole { !r.done() } else { r.translated.load(Acquire) == 0 } {
                        assert!(r.wait_for_change(inner, whole, std::time::Duration::from_secs(5), false));
                        inner = held(&r.inner);
                    }
                });
                rx.recv().unwrap();
                // The lock is the waiter's until it sleeps counted.
                assert!(rec.run(false, None).is_none());
                waiter.join().unwrap();
            });
            assert_eq!(rec.done(), whole);
            assert_eq!(rec.waiters.load(Acquire), 0);
            assert_eq!(held(&rec.inner).progress_waiters, 0);
        }
        let back = std::mem::take(&mut held(&rec.inner).back);
        rec.back_ptr.store(0, Release);
        // SAFETY: the threads are joined; the list is the test's, kept out
        // of the pool of lists of ours.
        unsafe { drop(Box::from_raw(back as *mut List)) };
        QUANTUM_HERE.set(None);
    }

    #[test]
    fn early_priority_is_stable_and_normal_work_stays_fifo() {
        let [a, b, c, d] = [job(false), job(true), job(false), job(true)];
        let mut queue = VecDeque::from([a.clone(), b.clone(), c.clone(), d.clone()]);
        let mut fifo = queue.clone();
        for expected in [&b, &d, &a, &c] {
            assert!(Arc::ptr_eq(&take_ready(&mut queue, true, false).unwrap(), expected));
        }
        assert!(queue.is_empty());
        for expected in [&a, &b, &c, &d] {
            assert!(Arc::ptr_eq(&take_ready(&mut fifo, false, true).unwrap(), expected));
        }
    }

    #[test]
    fn large_submission_promotes_in_batch_order_and_retains_unrelated_fifo() {
        let jobs: Vec<_> = (0..12).map(|_| job(false)).collect();
        let queue = Mutex::new(ReadyQueue { queue: jobs.iter().cloned().collect(), idle: 3 });
        let mut batch: Vec<_> = jobs[2..10].iter().rev().cloned().collect();
        let (first, wake) = promote_pending(&mut batch, &queue, false);
        assert!(Arc::ptr_eq(&first.unwrap(), &jobs[9]));
        assert_eq!(wake, 3);
        let ready = held(&queue);
        let expected = [8, 7, 6, 5, 4, 3, 2, 0, 1, 10, 11];
        assert_eq!(ready.queue.len(), expected.len());
        for (actual, index) in ready.queue.iter().zip(expected) {
            assert!(Arc::ptr_eq(actual, &jobs[index]));
        }
    }

    #[test]
    fn take_required_largest_first_picks_heaviest_and_breaks_ties_fifo() {
        let [bg, small, tie_a, huge, tie_b] = [job(false), job(true), job(true), job(true), job(true)];
        bg.handed_words.store(9999, Release);
        small.handed_words.store(100, Release);
        tie_a.handed_words.store(500, Release);
        huge.handed_words.store(2000, Release);
        tie_b.handed_words.store(500, Release);
        let mut queue = VecDeque::from([bg.clone(), small.clone(), tie_a.clone(), huge.clone(), tie_b.clone()]);
        for expected in [&huge, &tie_a, &tie_b, &small, &bg] {
            assert!(Arc::ptr_eq(&take_ready(&mut queue, true, true).unwrap(), expected));
        }
        assert!(queue.is_empty());
    }

    #[test]
    fn handoff_only_exchanges_a_background_job_for_a_required_one() {
        let active = job(false);
        let other = job(false);
        let small_urgent = job(true);
        let big_urgent = job(true);
        small_urgent.handed_words.store(120, Release);
        big_urgent.handed_words.store(900, Release);
        let mut queue = VecDeque::from([other.clone()]);
        let mut inner = held(&active.inner);
        inner.scheduled = true;
        inner.chunks.extend([vec![0], vec![11], vec![22]]);
        let first = inner.chunks.pop_front().unwrap();
        inner.kept.push(first);
        // Nothing wanted queued.
        assert!(handoff(&mut queue, &active, true).is_none());
        queue.push_back(small_urgent.clone());
        queue.push_back(big_urgent.clone());
        // Waited for, or wanted itself: kept.
        active.waiters.store(1, Release);
        assert!(handoff(&mut queue, &active, true).is_none());
        active.waiters.store(0, Release);
        active.required.store(true, Release);
        assert!(handoff(&mut queue, &active, true).is_none());
        active.required.store(false, Release);
        assert!(Arc::ptr_eq(&handoff(&mut queue, &active, true).unwrap(), &big_urgent));
        assert_eq!(queue.len(), 3);
        assert!(Arc::ptr_eq(&queue[0], &other));
        assert!(Arc::ptr_eq(&queue[1], &small_urgent));
        assert!(Arc::ptr_eq(&queue[2], &active));
        // Given back still scheduled, its chunks left in order.
        assert!(inner.scheduled);
        drop(inner);
        let resumed = queue.pop_back().unwrap();
        let mut inner = held(&resumed.inner);
        for value in [11, 22] {
            let next = inner.chunks.pop_front().unwrap();
            assert_eq!(next, [value]);
            inner.kept.push(next);
        }
        assert!(inner.chunks.is_empty());
        assert_eq!(std::mem::take(&mut inner.kept), [vec![0], vec![11], vec![22]]);
    }

    #[test]
    fn outgoing_owner_does_not_clear_a_successor_after_handoff() {
        let first = WorkerSlot::new();
        let next = WorkerSlot::new();
        let token = pack_owner(0, first.begin_recording());
        let owner = AtomicU64::new(token);
        let outgoing = OwnerGuard { owner: &owner, worker: &first, token };

        let successor = pack_owner(1, next.begin_recording());
        owner.store(successor, Release);
        let incoming = OwnerGuard { owner: &owner, worker: &next, token: successor };
        drop(outgoing);
        assert_eq!(owner.load(Acquire), successor);
        assert_eq!(first.epoch.load(Acquire), 2);
        assert_eq!(next.epoch.load(Acquire), 1);
        drop(incoming);
        assert_eq!(owner.load(Acquire), 0);
        assert_eq!(next.epoch.load(Acquire), 2);
    }

    #[test]
    fn worker_priority_inheritance_boosts_matching_epoch_and_restores_cleanly() {
        use std::sync::atomic::AtomicI32;

        let slot = WorkerSlot::new();
        held(&slot.ctrl).handle = 0x1234;
        let level = AtomicI32::new(0);
        let calls = AtomicU64::new(0);
        let mock_set = |handle: usize, is_self: bool, above: bool| {
            if handle == 0 && !is_self {
                return false;
            }
            calls.fetch_add(1, Relaxed);
            level.store(i32::from(above), Relaxed);
            true
        };

        // Between turns (even): not raised from outside.
        assert!(!slot.boost_if_epoch_with(0, false, mock_set));
        assert!(!slot.is_boosted());
        assert_eq!(calls.load(Relaxed), 0);

        // A turn (1, odd): raised once; again changes nothing.
        let ep1 = slot.begin_recording();
        assert_eq!(ep1, 1);
        let packed = pack_owner(3, ep1);
        assert_eq!(unpack_owner(packed), Some((3, 1)));
        assert_eq!(unpack_owner(0), None);
        assert!(slot.boost_if_epoch_with(ep1, false, mock_set));
        assert!(slot.is_boosted());
        assert_eq!(level.load(Relaxed), 1);
        assert_eq!(calls.load(Relaxed), 1);
        assert!(!slot.boost_if_epoch_with(ep1, true, mock_set));
        assert_eq!(calls.load(Relaxed), 1);

        // The turn ends (2): lowered to normal, once.
        slot.end_recording();
        assert!(slot.ensure_normal_with(mock_set));
        assert!(!slot.is_boosted());
        assert_eq!(level.load(Relaxed), 0);
        assert_eq!(calls.load(Relaxed), 2);
        assert!(!slot.ensure_normal_with(mock_set));
        assert_eq!(calls.load(Relaxed), 2);

        // The next turn (3): a raise for turn 1 is not taken.
        let ep3 = slot.begin_recording();
        assert_eq!(ep3, 3);
        assert!(!slot.boost_if_epoch_with(ep1, false, mock_set));
        assert!(!slot.is_boosted());
        assert_eq!(calls.load(Relaxed), 2);

        // No handle: not raised from outside, but by the thread itself.
        held(&slot.ctrl).handle = 0;
        assert!(!slot.boost_if_epoch_with(ep3, false, mock_set));
        assert!(!slot.is_boosted());
        assert!(slot.boost_if_epoch_with(ep3, true, mock_set));
        assert!(slot.is_boosted());
        slot.end_recording();
        assert!(slot.ensure_normal_with(mock_set));
        assert_eq!(level.load(Relaxed), 0);
    }

    #[test]
    fn worker_priority_restore_falls_back_to_the_current_thread() {
        let slot = WorkerSlot::new();
        held(&slot.ctrl).handle = 0x1234;
        let ep = slot.begin_recording();
        assert!(slot.boost_if_epoch_with(ep, false, |_, _, _| true));
        slot.end_recording();

        let mut calls = Vec::new();
        assert!(slot.ensure_normal_with(|handle, is_self, above| {
            calls.push((handle, is_self, above));
            handle == 0 && is_self
        }));
        assert_eq!(calls, [(0x1234, true, false), (0, true, false)]);
        assert!(!slot.is_boosted());
        assert!(!held(&slot.ctrl).boosted);
    }

    #[test]
    fn worker_priority_restore_bounds_failed_attempts_and_can_recover() {
        for handle in [0, 0x1234] {
            let slot = WorkerSlot::new();
            held(&slot.ctrl).handle = handle;
            let ep = slot.begin_recording();
            assert!(slot.boost_if_epoch_with(ep, true, |_, _, _| true));
            slot.end_recording();

            let mut calls = 0;
            assert!(!slot.ensure_normal_with(|_, _, _| {
                calls += 1;
                assert!(calls <= 2);
                false
            }));
            assert_eq!(calls, if handle == 0 { 1 } else { 2 });
            assert!(slot.is_boosted());
            assert!(held(&slot.ctrl).boosted);
            assert!(slot.ensure_normal_with(|_, _, _| true));
            assert!(!slot.is_boosted());
        }
    }

    #[test]
    fn worker_priority_inheritance_never_stays_stuck_boosted_under_concurrent_finish() {
        use std::sync::atomic::AtomicI32;

        struct StopBooster<'a>(&'a AtomicBool);
        impl Drop for StopBooster<'_> {
            fn drop(&mut self) {
                self.0.store(true, Release);
            }
        }

        let slot = WorkerSlot::new();
        held(&slot.ctrl).handle = 0x5678;
        let level = AtomicI32::new(0);
        let mock_set = |_handle: usize, _is_self: bool, above: bool| {
            level.store(i32::from(above), Release);
            true
        };
        let owner = AtomicU64::new(0);
        let done = AtomicBool::new(false);

        std::thread::scope(|scope| {
            let booster = scope.spawn(|| {
                while !done.load(Acquire) {
                    if let Some((_, ep)) = unpack_owner(owner.load(Acquire)) {
                        slot.boost_if_epoch_with(ep, false, mock_set);
                    }
                    std::hint::spin_loop();
                }
            });
            // Stops the booster before the scope joins it, also when an
            // assertion fails.
            let stop = StopBooster(&done);
            for _ in 0..4_000 {
                let ep = slot.begin_recording();
                owner.store(pack_owner(0, ep), Release);
                std::hint::spin_loop();
                owner.store(0, Release);
                slot.end_recording();
                slot.ensure_normal_with(mock_set);
                // A raise for a turn just ended may set `boosted` for a
                // moment before it gives up: only what is settled under the
                // lock is looked at.
                let ctrl = held(&slot.ctrl);
                assert!(!ctrl.boosted);
                assert!(!slot.is_boosted());
                assert_eq!(level.load(Acquire), 0);
            }
            drop(stop);
            booster.join().unwrap();
        });
        assert!(!slot.is_boosted());
        assert_eq!(level.load(Acquire), 0);
    }

    #[test]
    fn a_submission_counts_itself_only_while_it_waits() {
        // (No other test submits with the switch on.)
        let before = SUBMITTING.load(Acquire);
        {
            let _one = Submission::begin();
            assert_eq!(SUBMITTING.load(Acquire), before + 1);
        }
        assert_eq!(SUBMITTING.load(Acquire), before);
    }

    #[test]
    fn remaining_work_counts_words_then_chunks() {
        let rec = job(false);
        assert_eq!(rec.remaining_work(), 0);
        rec.handed.store(3, Release);
        rec.translated.store(1, Release);
        assert_eq!(rec.remaining_work(), 2);
        rec.handed_words.store(700, Release);
        rec.translated_words.store(200, Release);
        assert_eq!(rec.remaining_work(), 500);
    }

    #[test]
    fn hand_over_counts_the_words_it_hands() {
        QUANTUM_HERE.set(Some(true));
        let mut front = Front::default();
        front.begin(0, std::ptr::null());
        let recording = front.recording.clone().unwrap();
        // Taken as scheduled, so no thread of ours runs it.
        held(&recording.inner).scheduled = true;
        let words = front.words.len() as u64;
        front.hand_over();
        assert_eq!(recording.handed_words.load(Acquire), words);
        assert_eq!(recording.remaining_work(), words);
        held(&recording.inner).chunks.clear();
        QUANTUM_HERE.set(None);
    }
}

#[cfg(test)]
mod back_list_tests {
    use super::*;

    #[test]
    fn closed_front_releases_its_chunk_buffer_instead_of_hoarding_it() {
        for on in [false, true] {
            BACK_LISTS_HERE.set(Some(on));
            let mut front = Front::default();
            front.begin(0, std::ptr::null());
            if on {
                assert!(front.words.capacity() >= chunk());
            }
            let recording = front.recording.clone().unwrap();
            // Taken as scheduled, so no thread of ours runs it.
            held(&recording.inner).scheduled = true;
            front.close();
            assert!(front.words.is_empty());
            // Without the switch a buffer is kept for the next recording.
            assert_eq!(front.words.capacity() == 0, on);
            assert!(recording.remaining_work() > 0);
            held(&recording.inner).chunks.clear();
            // Begun again: a buffer again.
            front.begin(0, std::ptr::null());
            assert!(front.words.capacity() >= chunk());
            let next = front.recording.clone().unwrap();
            held(&next.inner).scheduled = true;
            front.close();
            held(&next.inner).chunks.clear();
        }
        BACK_LISTS_HERE.set(None);
    }

    #[test]
    fn backs_cache_is_tightly_bounded() {
        assert!(BACKS_TYPE_MOST <= 48);
        assert!(BACKS_TYPE_MOST * 2 <= 96);
        assert!(BACKS_TYPE_MOST * 2 < BACKS_MOST);
    }

    /// Lists of ours given back by recordings let go of are kept up to the
    /// cap of their type, taken again by the next recordings, and the count
    /// returns to where it was.
    #[test]
    fn lists_of_ours_kept_by_type_are_capped_and_taken_again() {
        BACK_LISTS_HERE.set(Some(true));
        let pool = usize::from(super::super::compute_hosted(0));
        let before = held(&BACKS_BY_TYPE[pool]).len();
        let made = BACKS_TYPE_MOST + 8;
        for _ in 0..made {
            let rec = Recording::new(0);
            {
                let mut inner = held(&rec.inner);
                inner.back = Box::into_raw(super::upload_tests::closed_list()) as usize;
                // Closed by its stream: nothing to close at the drop.
                inner.closed = true;
            }
            drop(rec);
        }
        let kept = held(&BACKS_BY_TYPE[pool]).len();
        assert_eq!(kept, BACKS_TYPE_MOST.max(before));
        // (The one pool is other tests' too: only at least.)
        let counted = backs_kept();
        assert!(counted >= kept);
        // Taken again, newest first, until the ones kept are gone.
        let mut taken = Vec::new();
        for _ in before..kept {
            let back = back_list(0);
            assert!(!back.is_null());
            taken.push(back);
        }
        assert_eq!(held(&BACKS_BY_TYPE[pool]).len(), before);
        for back in taken {
            // SAFETY: made with `Box::into_raw` above; nobody uses them.
            unsafe { drop(Box::from_raw(back.cast_mut().cast::<List>())) };
        }

        // The thread translating a recording takes its list of ours with
        // the recording's lock let go, and the stream still goes to it.
        let back = Box::into_raw(super::upload_tests::closed_list()) as usize;
        // Kept, so the translation takes it rather than making one.
        held(&BACKS_BY_TYPE[pool]).push(back);
        let rec = Arc::new(Recording::new(0));
        {
            let mut inner = held(&rec.inner);
            inner.scheduled = true;
            inner.chunks.push_back(vec![CLOSE]);
            rec.handed.fetch_add(1, Release);
        }
        assert!(rec.run(false, None).is_none());
        assert!(rec.done());
        assert_eq!(rec.back() as usize, back);
        assert_eq!(held(&rec.inner).back, back);
        assert_eq!(held(&BACKS_BY_TYPE[pool]).len(), before);
        let mine = std::mem::take(&mut held(&rec.inner).back);
        rec.back_ptr.store(0, Release);
        // SAFETY: made with `Box::into_raw` above; the recording let go of it.
        unsafe { drop(Box::from_raw(mine as *mut List)) };
        drop(rec);
        assert_eq!(held(&BACKS_BY_TYPE[pool]).len(), before);
        BACK_LISTS_HERE.set(None);
    }

    /// Without the switch a list of ours goes to the one pool, as before;
    /// with it, to the pool of its type.
    #[test]
    fn without_the_switch_lists_of_ours_go_to_the_one_pool() {
        for compute in [false, true] {
            BACK_LISTS_HERE.set(Some(false));
            let (pool, most) = backs_pool(compute);
            assert!(std::ptr::eq(pool, &BACKS));
            assert_eq!(most, BACKS_MOST);
            BACK_LISTS_HERE.set(Some(true));
            let (pool, most) = backs_pool(compute);
            assert!(std::ptr::eq(pool, &BACKS_BY_TYPE[usize::from(compute)]));
            assert_eq!(most, BACKS_TYPE_MOST);
        }
        BACK_LISTS_HERE.set(None);
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[test]
    fn the_pool_keeps_at_most_its_bytes() {
        let mut pool = Pool::new();
        // 1,024 streams grown to the most a stream may be kept at: 48 MiB
        // without the ceiling.
        for _ in 0..1024 {
            pool.keep(&mut Vec::with_capacity(16 * CHUNK));
        }
        assert!(pool.bytes <= POOL_BYTES, "{} bytes kept", pool.bytes);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        // Bigger than a stream is kept at: freed.
        let before = pool.streams.len();
        let mut pool2 = Pool::new();
        pool2.keep(&mut Vec::with_capacity(16 * CHUNK + 1));
        assert!(pool2.streams.is_empty() && pool2.bytes == 0);
        // Taking gives the bytes back, and room for another.
        let mut s = pool.take().expect("a stream kept");
        assert!(s.is_empty());
        assert_eq!(pool.streams.len(), before - 1);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        pool.keep(&mut s);
        assert_eq!(pool.streams.len(), before);
        assert!(pool.bytes <= POOL_BYTES);
    }

    #[test]
    fn only_accepted_streams_transfer_their_storage() {
        let mut pool = Pool::new();
        let mut oversized = vec![7; 16 * CHUNK + 1];
        pool.keep(&mut oversized);
        assert_eq!(oversized.len(), 16 * CHUNK + 1);

        let mut reused = vec![9; CHUNK];
        let storage = reused.as_ptr();
        pool.keep(&mut reused);
        assert_eq!(reused.capacity(), 0);
        let buffer = pool.take().unwrap();
        assert_eq!(buffer.as_ptr(), storage);
        assert!(buffer.is_empty());
        assert_eq!(pool.bytes, 0);
    }

    #[test]
    fn streams_fill_local_slots_before_the_shared_pool_and_skip_oversized_buffers() {
        std::thread::spawn(|| {
            let mut streams = vec![vec![1; 16 * CHUNK + 1], vec![2; CHUNK]];
            let first = streams[1].as_ptr();
            streams.extend((1..TLS_WORDS_MAX).map(|_| vec![3; CHUNK]));
            let shared = Mutex::new(Pool::new());
            let a = vec![4; CHUNK];
            let b = vec![5; 2 * CHUNK];
            let storage = [a.as_ptr(), b.as_ptr()];
            let bytes = (a.capacity() + b.capacity()) * 8;
            streams.extend([a, vec![6; 16 * CHUNK + 1], b]);

            give_back_to(streams, &shared);
            TLS_WORDS.with_borrow(|local| {
                assert_eq!(local.len(), TLS_WORDS_MAX);
                assert_eq!(local[0].as_ptr(), first);
                assert!(local.iter().all(Vec::is_empty));
            });
            let mut pool = shared.into_inner().unwrap();
            assert_eq!(pool.streams.len(), 2);
            assert_eq!(pool.bytes, bytes);
            for ptr in storage.into_iter().rev() {
                let stream = pool.take().unwrap();
                assert!(stream.is_empty());
                assert_eq!(stream.as_ptr(), ptr);
            }
            assert_eq!(pool.bytes, 0);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn streams_of_the_usual_size_are_kept_as_before() {
        let mut pool = Pool::new();
        for _ in 0..2000 {
            pool.keep(&mut Vec::with_capacity(chunk() + 256));
        }
        // The count, not the bytes, is what stops them (5 MiB < 8 MiB).
        assert_eq!(pool.streams.len(), 1024);
        let mut extra = vec![42; CHUNK];
        pool.keep(&mut extra);
        assert_eq!(extra.len(), CHUNK);
        assert!(pool.bytes <= POOL_BYTES);
        while pool.take().is_some() {}
        assert_eq!(pool.bytes, 0);
    }
}

#[cfg(test)]
mod table_tests {
    use super::*;

    /// Methods of the list table that a list written down may keep as they
    /// are: they do not touch the list's host side, or only for PIX (a
    /// front list has no host list, so its markers are logged only).
    fn kept_as_is() -> [*const (); 6] {
        [
            super::super::list_query as *const (),
            super::super::list_release as *const (),
            object::parent_device as *const (),
            super::super::list_type as *const (),
            super::super::ignored_state as *const (),
            super::super::driver_hint as *const (),
        ]
    }

    /// Every method the list table implements is written down by a list
    /// whose calls are written down, or is one of [`kept_as_is`]: a method
    /// added to the table later and not written down would reach the front
    /// list, which has no host list, and its call would be lost.
    #[test]
    fn every_implemented_list_method_is_written_down_or_kept_on_purpose() {
        let missing = object::d3d12_object(object::missing_table::<LIST, 160>());
        let kept = kept_as_is();
        for newer in [false, true] {
            let plain = super::super::list_table(newer);
            let thin = table(newer);
            for slot in 0..160 {
                if plain[slot] == missing[slot] {
                    assert_eq!(thin[slot], missing[slot], "slot {slot} (newer {newer}) is new in the thin table only");
                    continue;
                }
                if kept.contains(&plain[slot]) {
                    continue;
                }
                assert_ne!(
                    thin[slot], plain[slot],
                    "slot {slot} (newer {newer}): implemented by the list table but not written down (thin::MINE)"
                );
            }
        }
    }
}

#[cfg(test)]
mod table_lock_tests {
    use super::*;

    /// No lock of table `i` is held for writing.
    fn free(i: usize) -> bool {
        LOCKS[i][..lanes()].iter().all(|s| s.0.try_read().is_ok())
    }

    #[test]
    fn a_rewrite_covers_the_inline_lane_and_every_worker_until_drop() {
        const TABLE: usize = 23;
        let rewrite = Rewriting::begin();
        table_writing(TABLE as u32);
        table_writing(TABLE as u32);
        assert_eq!(HELD.with_borrow(Vec::len), lanes());
        for shard in &LOCKS[TABLE][..lanes()] {
            assert!(matches!(shard.0.try_read(), Err(std::sync::TryLockError::WouldBlock)));
        }
        drop(rewrite);
        assert!(free(TABLE));
        assert!(HELD.with_borrow(Vec::is_empty));
    }

    #[test]
    fn a_rewrite_keeps_draws_from_the_tables_it_writes_and_no_others() {
        // Outside a rewrite nothing is taken.
        table_writing(6);
        assert!(free(6));
        let rewrite = Rewriting::begin();
        assert!(free(6) && free(9));
        table_writing(6);
        table_writing(6);
        assert!(!free(6) && free(9));
        // A second table of the same rewrite (a block's setter binding another).
        table_writing(9);
        assert!(!free(6) && !free(9));
        drop(rewrite);
        assert!(free(6) && free(9) && !rewriting());
    }
}

#[cfg(test)]
mod upload_tests {
    use super::super::*;

    pub(super) fn closed_list() -> Box<List> {
        let mut list = Box::new(List {
            object: Object::new(&NEWER_LIST_FUNCTIONS),
            kind: 0,
            put: [0; 5],
            reserved: [0; 64],
            graphics_root_headers: [0; 128],
            compute_root_headers: [0; 128],
            pipeline_shadow: [0; 8],
            newer: [0; 256],
            uploads: Default::default(),
            host: None,
            state: Default::default(),
            earlier: Vec::new(),
            gate: Vec::new(),
            taken: std::sync::atomic::AtomicBool::new(false),
            worked: std::sync::atomic::AtomicBool::new(false),
            syncs: std::sync::atomic::AtomicU32::new(0),
            thin: Default::default(),
        });
        list.thin.get_mut().unwrap().closed = true;
        list
    }

    /// A list closed (or never recorded) still gets a block, aligned and
    /// kept until its next reset, as without the deferral: the title reads
    /// through the pointer it is given.
    #[test]
    fn a_closed_list_still_gets_an_upload_block() {
        let mut list = closed_list();
        let this: This = (&raw mut *list).cast_const().cast();
        let place = super::allocate_upload(this, 100, 256);
        assert!(!place.is_null());
        assert_eq!(place as usize % 256, 0);
        // SAFETY: 100 bytes were handed out.
        unsafe { std::ptr::write_bytes(place, 0xab, 100) };
        assert_eq!(list.thin.get_mut().unwrap().unrecorded.len(), 1);
        assert!(list.thin.get_mut().unwrap().words.is_empty(), "nothing is written down on a closed list");
    }

    #[test]
    fn reset_and_drop_release_only_unhanded_uploads() {
        use super::{Front, RESET, UPLOAD, Upload};
        use std::sync::Arc;

        let owners = Arc::new(());
        let record = |front: &mut Front| {
            let upload = Box::new(Upload { block: vec![0; 64], place: 0, size: 64, _lifetime: Some(owners.clone()) });
            front.put(UPLOAD, &[Box::into_raw(upload) as u64]);
        };
        let mut front = Front::default();
        front.begin(0, std::ptr::null());
        record(&mut front);
        // A payload can look like an upload header. Only visit command boundaries.
        front.put(RESET, &[UPLOAD | (1 << 16), 0]);
        record(&mut front);
        assert_eq!(Arc::strong_count(&owners), 3);
        front.begin(0, std::ptr::null());
        assert_eq!(Arc::strong_count(&owners), 1);
        record(&mut front);
        drop(front);
        assert_eq!(Arc::strong_count(&owners), 1);
    }

    #[test]
    fn deferred_recording_pins_com_objects_until_drop() {
        use std::sync::atomic::{AtomicBool, Ordering};
        #[repr(C)]
        struct Dummy {
            object: Object,
            dropped: *const AtomicBool,
        }
        impl Drop for Dummy {
            fn drop(&mut self) {
                unsafe { (*self.dropped).store(true, Ordering::SeqCst) };
            }
        }
        extern "system" fn dummy_release(this: This) -> u32 {
            object::release_boxed::<Dummy>(this)
        }
        static DUMMY_TABLE: Table<8> = {
            let mut f = object::missing_table::<{ object::PIPELINE }, 8>();
            f[2] = dummy_release as *const ();
            Table(f)
        };

        let dropped = AtomicBool::new(false);
        let dummy = Box::into_raw(Box::new(Dummy {
            object: Object::new(&DUMMY_TABLE),
            dropped: &dropped,
        }))
        .cast_const()
        .cast::<Object>();
        object::add_ref(dummy); // title's initial ref = 1

        let mut list = closed_list();
        let this: This = (&*list as *const List).cast();
        // Closed list must not retain.
        list.thin.get_mut().unwrap().retain(dummy);
        assert!(list.thin.get_mut().unwrap().refs.is_empty());

        // Begin a recording and bind `dummy` as pipeline.
        list.thin.get_mut().unwrap().begin(0, dummy);
        // Repeated consecutive bind is deduplicated (still 1 retained ref).
        super::set_pipeline(this, dummy);
        assert_eq!(list.thin.get_mut().unwrap().refs.len(), 1);

        // Simulate title releasing its own reference while the deferred recording is still live!
        assert_eq!(dummy_release(dummy), 1);
        assert!(!dropped.load(Ordering::SeqCst), "recording must keep COM object alive");

        // Leaving/dropping the recording must release the pinned ref and free `Dummy`.
        list.thin.get_mut().unwrap().leave();
        assert!(dropped.load(Ordering::SeqCst), "pinned COM object must be released when recording ends");
    }

    /// Barrier groups recorded with the stack buffers read back as they were
    /// written, at up to eight groups (on the stack) and past it (spilled).
    #[test]
    fn stack_barrier_groups_round_trips_inline_and_spilled_batches() {
        for group_count in [1usize, 4, 8, 12] {
            let mut list = closed_list();
            list.thin.get_mut().unwrap().begin(0, std::ptr::null());
            list.thin.get_mut().unwrap().words.clear();
            let this: This = (&raw mut *list).cast_const().cast();

            let global_recs: Vec<[u32; 4]> =
                (0..group_count).map(|i| [i as u32, (i as u32) + 1, 0x10, 0x20]).collect();
            let groups: Vec<super::Group> = global_recs
                .iter()
                .map(|rec| super::Group {
                    kind: 0, // global barrier (16 bytes)
                    count: 1,
                    records: rec.as_ptr().cast(),
                })
                .collect();
            super::barrier_groups(this, group_count as u32, groups.as_ptr().cast());
            let stream = std::mem::take(&mut list.thin.get_mut().unwrap().words);

            let cmds: Vec<_> = super::commands(&stream).collect();
            assert_eq!(cmds.len(), 1);
            let (op, w) = cmds[0];
            assert_eq!(op, super::BARRIER_GROUPS);
            assert_eq!(w[0], group_count as u64);
            assert_eq!(w[1], 1);
            for k in 0..group_count {
                let head = w[2 + k];
                assert_eq!(head as u32, 0);
                assert_eq!((head >> 32) as u32, 1);
            }
            // The records follow the heads, in order.
            let records = &w[2 + group_count..];
            for (k, rec) in global_recs.iter().enumerate() {
                let words = &records[k * 2..k * 2 + 2];
                assert_eq!(words[0], u64::from(rec[0]) | u64::from(rec[1]) << 32);
                assert_eq!(words[1], u64::from(rec[2]) | u64::from(rec[3]) << 32);
            }

            // Translated on a list with no host list: decoded without a panic.
            let mut back = closed_list();
            let back_this: This = (&raw mut *back).cast_const().cast();
            let abandoned = std::sync::atomic::AtomicBool::new(false);
            let (calls, closed) = super::translate(back_this, &stream, &abandoned);
            assert_eq!(calls, 1);
            assert!(!closed);
        }
    }

    /// The draws and dispatches of a chunk made directly are counted once
    /// for the chunk, also when its translation unwinds, and add up across
    /// threads as the title's methods' counts do.
    #[test]
    fn sharded_list_counters_and_direct_translate_accumulate_draws_and_dispatches() {
        // Keep the unwind check in this test so no parallel counter drain
        // can consume its increments.
        let _ = super::super::take_counts();
        let unwound = std::panic::catch_unwind(|| {
            let _counts = super::super::ChunkCounts { draws: 7, dispatches: 3 };
            panic!("interrupted translation");
        });
        assert!(unwound.is_err());
        let (draws, dispatches) = super::super::take_counts();
        assert!(draws >= 7 && dispatches >= 3);

        let barrier = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let mut front_list = closed_list();
                    front_list.thin.get_mut().unwrap().begin(0, std::ptr::null());
                    let front_this: This = (&raw mut *front_list).cast_const().cast();
                    super::draw(front_this, 3, 1, 0, 0);
                    super::draw_indexed(front_this, 6, 1, 0, 0, 0);
                    super::dispatch_mesh(front_this, 2, 1, 1);
                    super::dispatch(front_this, 4, 1, 1);
                    super::dispatch_x(front_this, 64, 1, 1, super::super::USE_THREAD_DIMENSIONS);
                    let stream = std::mem::take(&mut front_list.thin.get_mut().unwrap().words);

                    let mut back = closed_list();
                    let back_this: This = (&raw mut *back).cast_const().cast();
                    let abandoned = std::sync::atomic::AtomicBool::new(false);

                    barrier.wait();
                    let (calls, closed) = super::translate_with(back_this, &stream, &abandoned, true);
                    assert_eq!(calls, 6); // RESET + 3 draws + 2 dispatches
                    assert!(!closed);
                });
            }
        });
        let (draws, dispatches) = super::super::take_counts();
        assert!(draws >= 12, "expected at least 12 sharded draws across 4 threads, got {draws}");
        assert!(dispatches >= 8, "expected at least 8 sharded dispatches across 4 threads, got {dispatches}");
    }

    /// A stream of every kind of call reads the same calls made directly as
    /// through the title's methods, and closes the same; a direct call is
    /// only one the methods would make on the draw state.
    #[test]
    fn direct_calls_read_the_stream_as_the_methods_do() {
        let mut front_list = closed_list();
        front_list.thin.get_mut().unwrap().begin(0, std::ptr::null());
        let this: This = (&raw mut *front_list).cast_const().cast();
        let viewport = super::D3D12_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: 64.0, Height: 32.0, MinDepth: 0.0, MaxDepth: 1.0 };
        let rect = super::RECT { left: 0, top: 0, right: 64, bottom: 32 };
        let constants = [1u32, 2, 3, 4, 5];
        super::topology(this, 4);
        super::viewports(this, 1, &viewport);
        super::scissors(this, 1, &rect);
        super::blend_factor(this, &[0.5; 4]);
        super::blend_factor(this, std::ptr::null());
        super::stencil_ref(this, 3);
        super::depth_bounds(this, 0.25, 0.75);
        super::quad_mask(this, 0xffff);
        super::compute_constants(this, 1, constants.len() as u32, constants.as_ptr(), 2);
        super::graphics_constants(this, 0, 0, std::ptr::null(), 0);
        super::compute_constant(this, 1, 7, 0);
        super::graphics_constant(this, 2, 8, 1);
        super::compute_view(this, 3, 0x1000);
        super::graphics_view(this, 3, 0x2000);
        super::compute_srv(this, 4, 0x3000);
        super::graphics_uav(this, 5, 0x4000);
        super::compute_table(this, 6, 0);
        super::index_buffer(this, std::ptr::null());
        super::vertex_buffers(this, 0, 2, std::ptr::null());
        super::targets(this, 0, std::ptr::null(), 0, std::ptr::null());
        super::draw(this, 3, 1, 0, 0);
        super::draw_indexed(this, 6, 1, 0, 0, 0);
        super::dispatch(this, 1, 1, 1);
        super::dispatch_x(this, 64, 1, 1, 0);
        super::dispatch_mesh(this, 2, 1, 1);
        super::dispatch_mesh_x(this, 2, 0, 0, 0);
        super::heaps(this, 0, std::ptr::null());
        super::set_pipeline(this, std::ptr::null());
        front_list.thin.get_mut().unwrap().put(super::CLOSE, &[]);
        let stream = std::mem::take(&mut front_list.thin.get_mut().unwrap().words);
        let ops: Vec<u64> = super::commands(&stream).map(|(op, _)| op).collect();

        let mut made = Vec::new();
        for direct in [false, true] {
            let mut back = closed_list();
            let back_this: This = (&raw mut *back).cast_const().cast();
            let abandoned = std::sync::atomic::AtomicBool::new(false);
            made.push(super::translate_with(back_this, &stream, &abandoned, direct));
        }
        assert_eq!(made[0], made[1]);
        assert_eq!(made[0], (ops.len() as u64, true));
        // Every call kind but the reset and close is one made directly.
        let mut back = closed_list();
        let back_this: This = (&raw mut *back).cast_const().cast();
        for (op, w) in super::commands(&stream) {
            let mut counts = super::super::ChunkCounts::default();
            let direct = super::direct_call(back_this, op, w, &mut counts);
            assert_eq!(direct, op != super::RESET && op != super::CLOSE, "op {op}");
            std::mem::forget(counts);
        }
    }

    /// With `BEER_LIST_LOCKFREE=1`, submissions of one written-down list on
    /// several threads at once find its one recording and its list of ours,
    /// and its upload blocks go to one of them.
    #[test]
    fn concurrent_submissions_of_one_list_share_its_recording() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let mut back = closed_list();
        back.uploads.get_mut().unwrap().push(vec![42]);
        let addr = (&raw mut *back) as usize;
        let mut front = closed_list();
        front.object = Object::new(&THIN_FUNCTIONS);
        let recording = std::sync::Arc::new(super::Recording::new(0));
        // A completed recording whose list of ours the test owns (kept out of
        // the pool of lists of ours: its `inner.back` stays 0).
        recording.back_ptr.store(addr, Ordering::Release);
        recording.done.store(true, Ordering::Release);
        front.thin.get_mut().unwrap().recording = Some(recording);
        let title = (&raw mut *front) as usize;
        let barrier = std::sync::Barrier::new(4);
        let transfers = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for worker in 0..4 {
                let barrier = &barrier;
                let transfers = &transfers;
                scope.spawn(move || {
                    LOCKFREE_HERE.set(Some(true));
                    barrier.wait();
                    for _ in 0..64 {
                        let lists = super::submitted(&[title as This, title as This]);
                        assert_eq!(lists, [addr as This; 2]);
                        assert_eq!(super::submitted_as(title as This), addr as This);
                        if worker < 2 {
                            tables_done(&lists);
                            continue;
                        }
                        // SAFETY: the list of ours lives until the scope ends.
                        let uploads = unsafe { &(*lists[0].cast::<List>()).uploads };
                        let taken = std::mem::take(&mut *uploads.lock().unwrap());
                        if !taken.is_empty() {
                            assert_eq!(taken, [vec![42]]);
                            transfers.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        assert!(front.thin.get_mut().unwrap().submitted);
        assert_eq!(transfers.load(Ordering::Relaxed), 1);
    }

    /// A submission names, in order, the lists not written down, the list of
    /// ours of each written-down one (again where it is named again), and
    /// leaves out one with no list of ours.
    #[test]
    fn submitted_keeps_direct_and_duplicate_slots_after_a_missing_back() {
        use std::sync::atomic::Ordering::Release;
        let mut direct = closed_list();
        let direct_ptr: This = (&raw mut *direct).cast_const().cast();
        let mut back = closed_list();
        let back_ptr: This = (&raw mut *back).cast_const().cast();
        let finished = |ptr: This| {
            let mut list = closed_list();
            list.object = Object::new(&THIN_FUNCTIONS);
            let recording = std::sync::Arc::new(super::Recording::new(0));
            // The test owns the list: only its pointer is published, keeping
            // it out of the pool of lists of ours.
            recording.back_ptr.store(ptr as usize, Release);
            recording.done.store(true, Release);
            list.thin.get_mut().unwrap().recording = Some(recording);
            list
        };
        // The same with `BEER_WORKER_QUANTUM=1`'s submission.
        for quantum in [false, true] {
            super::QUANTUM_HERE.set(Some(quantum));
            let mut missing = finished(std::ptr::null());
            let mut translated = finished(back_ptr);
            let gap: This = (&raw mut *missing).cast_const().cast();
            let front: This = (&raw mut *translated).cast_const().cast();
            assert_eq!(
                super::submitted(&[gap, direct_ptr, front, gap, std::ptr::null(), front]),
                [direct_ptr, back_ptr, std::ptr::null(), back_ptr]
            );
            assert!(super::submitted(&[gap]).is_empty());
        }
        super::QUANTUM_HERE.set(None);
    }

    /// Upload blocks handed over belong to the translation, even after the
    /// title's list is let go: the list of ours keeps them.
    #[test]
    fn a_worker_still_owns_uploads_after_the_front_is_dropped() {
        let mut list = closed_list();
        list.thin.get_mut().unwrap().begin(0, std::ptr::null());
        let recording = list.thin.get_mut().unwrap().recording.clone().unwrap();
        // Taken as scheduled, so no thread of ours runs it.
        super::held(&recording.inner).scheduled = true;
        let this: This = (&raw mut *list).cast_const().cast();
        let place = super::allocate_upload(this, 64, 16);
        assert!(!place.is_null());
        list.thin.get_mut().unwrap().hand_over();
        // Let go of before it was submitted: its calls are passed over, but
        // the blocks still go to the list of ours.
        drop(list);
        // Only this drain can take the upload.
        super::held(&recording.inner).scheduled = false;
        recording.run_guarded();
        assert_eq!(recording.translated.load(std::sync::atomic::Ordering::Acquire), 1);
        let back = recording.back();
        assert!(!back.is_null());
        // SAFETY: the recording keeps its list of ours.
        let blocks = unsafe { &(*back.cast::<List>()).uploads };
        assert!(blocks.lock().unwrap().iter().any(|block| {
            let range = block.as_ptr_range();
            range.contains(&place.cast_const()) && range.end as usize - place as usize >= 64
        }));
    }
}
