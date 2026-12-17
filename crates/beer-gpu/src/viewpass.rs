//! `BEER_VIEW_PASS_AHEAD=1` (off by default; needs submissions sent ahead,
//! `crate::host::late`): the once-a-frame pass over the view heap's buffer
//! views (`crate::draw::State::heap_pass`) made ahead of the frame by a
//! thread of ours, into a host list of its own.
//!
//! Why: the pass (some 750 slots looked at, 6,700 spans of memory asked to be
//! brought up to date, 8 to 11 ms in traces) runs inside the first list of a
//! frame that draws with a shader picking buffers by index, on a recording
//! thread of the title's, and the title's first submission with real work
//! waits for that list.
//!
//! At the title's present the pass for the next frame begins on the thread
//! here, into a host list that holds nothing but the pass's asks. The first
//! submission that holds a list which asked for the heap's table of strides
//! sends that list first, in the title's order, so the asks are done before
//! any list that reads the buffers runs. If the pass is not finished then,
//! the submitting thread stands for it (counted); a frame that asks nothing
//! drops the list unsent at the next present. A heap first seen, a compute
//! list (the pass's list is a direct one), or a frame the thread here did not
//! begin a pass for, takes the pass inside the list as before.
//!
//! What changes for the picture: the pass looks at the slots the title wrote
//! up to the present before the frame, not up to the moment its first such
//! draw was recorded. The memory itself is read when the pass's list is
//! submitted, as before.
//!
//! `BEER_VIEW_PASS_CATCHUP` (on; `=0` off, for an A/B): a buffer view the
//! title writes is left unmade until a pass looks at it
//! (`descriptor::host` `make_from`), so a slot written after the frame's
//! pass took its look was read by index with its old view (or none), and
//! its memory not brought up to date, for one frame: a character's new bone
//! or vertex buffer, a weapon switch (one-frame T-poses). With it the slots
//! written since the look, and only those, are made and their memory asked
//! (`crate::draw::State::heap_catch_up`) in each later list that asks for
//! the strides, as it is recorded. With the pass made ahead also in the
//! pass's own list at the submission that sends it (which waits for the
//! pass anyway; the list is closed there, not on the pass's thread), and a
//! pass still being made at a present is made again once it ends, for the
//! frame that begins, its list dropped unsent. A line every 5 s counts the
//! slots caught up (with it off: the most seen waiting at an ask, read
//! stale).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use crate::list::Detached;
use crate::object::This;

/// The key under which a host list notes that it asked for the heap's strides
/// (`crate::host::HostList::first_use`): no title resource is there.
pub(crate) const ASKED: usize = usize::MAX - 0x5e;

struct State {
    /// The title's view heap the passes are made for (held with a reference), 0: none yet.
    heap: usize,
    /// A pass is asked for and not begun.
    asked: bool,
    /// A pass is being made.
    running: bool,
    /// The frame under way has a pass of the thread here: asked, being made, ready or sent.
    covered: bool,
    /// The pass made and not sent: its host list, still open (closed by whoever takes it,
    /// [`close`]).
    ready: Option<Detached>,
    /// The frame's pass could not be made after it was counted on: the first submission that
    /// asked makes it itself ([`before_asked`]).
    failed: bool,
    /// A present came while a pass was being made (`BEER_VIEW_PASS_CATCHUP`): it is made again
    /// once that one ends ([`at_made`]).
    again: bool,
}

// SAFETY: D3D12 objects are free-threaded; the host list in `ready` is touched by the thread
// that takes it out, alone.
unsafe impl Send for State {}

static STATE: Mutex<State> =
    Mutex::new(State { heap: 0, asked: false, running: false, covered: false, ready: None, failed: false, again: false });
/// A pass is asked for.
static WORK: Condvar = Condvar::new();
/// A pass was made.
static MADE: Condvar = Condvar::new();

/// Since the last line: passes made, their microseconds, lists sent, lists dropped unsent,
/// times a submitting thread stood for a pass and their microseconds (and the longest), asks
/// served by a pass of ours, asks that took the pass inside their list.
static STATS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const PASSES: usize = 0;
const PASS_US: usize = 1;
const SENT: usize = 2;
const DROPPED: usize = 3;
const STOOD: usize = 4;
const STOOD_US: usize = 5;
const STOOD_MOST: usize = 6;
const SERVED: usize = 7;
const INSIDE: usize = 8;

/// `BEER_VIEW_PASS_CATCHUP`, for its own line every 5 s ([`catch_up_line`]): slots caught up
/// in the frame under way (with it off: the most seen waiting at an ask); since the last
/// line: those slots over the frames ended, frames with any, the most in one frame, catch-ups
/// in lists as recorded and at the pass's submission, record-time catch-ups left for later
/// because a pass held the picks, slots still waiting at a present (written after the frame's
/// last look; the next pass takes them), passes made again after a present came during one.
static CATCH: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const C_FRAME: usize = 0;
const C_SLOTS: usize = 1;
const C_FRAMES: usize = 2;
const C_MOST: usize = 3;
const C_AT_RECORD: usize = 4;
const C_AT_SUBMIT: usize = 5;
const C_BUSY: usize = 6;
const C_AT_PRESENT: usize = 7;
const C_AGAIN: usize = 8;

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// `BEER_VIEW_PASS_CATCHUP`: on unless `0`, `off` or `false`.
fn parse_catch_up(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), Some(v) if v == "0" || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("false"))
}

/// Whether slots written after the pass's look are caught up (`BEER_VIEW_PASS_CATCHUP`, on
/// unless `=0`, read once; `BEER_FLIP` can turn it to the other value inside a run,
/// `crate::flip`).
pub(crate) fn catch_up_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::flip::flipped(crate::flip::Switch::ViewPassCatchup) ^ *ON.get_or_init(|| {
        let on = parse_catch_up(std::env::var("BEER_VIEW_PASS_CATCHUP").ok().as_deref());
        if !on {
            tracing::info!(
                "BEER_VIEW_PASS_CATCHUP=0: buffer views the title writes after the frame's pass took its look are read \
                 with their old view for a frame"
            );
        }
        on
    })
}

/// Counts `n` slots for the frame under way: caught up (added), or with the catch-up off seen
/// waiting at an ask (the most).
fn count_frame(n: usize, caught: bool) {
    if n == 0 {
        return;
    }
    if caught {
        CATCH[C_FRAME].fetch_add(n as u64, Relaxed);
    } else {
        CATCH[C_FRAME].fetch_max(n as u64, Relaxed);
    }
}

/// The catch-up into `list` as it is recorded (`wait` false: if a pass or another catch-up
/// holds the picks now, the slots stay for later).
fn catch_up_into(
    heap: &crate::descriptor::Heap,
    host: &crate::descriptor::host::HostHeap,
    list: &crate::host::HostList,
) {
    let waiting = host.buffer_changes_len();
    if waiting == 0 {
        return;
    }
    if !catch_up_on() {
        count_frame(waiting, false);
        return;
    }
    match crate::draw::State::heap_catch_up(heap, host, list, false) {
        Some(n) => {
            count_frame(n, true);
            CATCH[C_AT_RECORD].fetch_add(1, Relaxed);
        }
        None => {
            CATCH[C_BUSY].fetch_add(1, Relaxed);
        }
    }
}

/// A list that asks for the strides of `heap` is recorded, served by a pass of the thread
/// here ([`serves`]): the slots written since the pass's look are caught up into `list`, if
/// no pass holds the picks now (else left for the pass's submission, [`before_asked`]).
pub(crate) fn catch_up_at_record(
    heap: &crate::descriptor::Heap,
    host: &crate::descriptor::host::HostHeap,
    list: &crate::host::HostList,
) {
    catch_up_into(heap, host, list);
}

/// A list that asks for the strides of `heap` is recorded after the frame's pass was made
/// inside an earlier list: the slots the title wrote since that pass took its look are caught
/// up into `list`. Without it they were read with their old view (or none) until the next
/// frame's pass.
pub(crate) fn catch_up_in_list(
    heap: &crate::descriptor::Heap,
    host: &crate::descriptor::host::HostHeap,
    list: &crate::host::HostList,
) {
    if !on() {
        // A new frame ends the last one's counts here, as [`kick`] ends them with the pass
        // made ahead.
        end_frame_counts();
    }
    catch_up_into(heap, host, list);
}

/// [`before_asked`]'s catch-up into the pass's list, open still, for `heap` (held by the
/// caller; 0: none).
fn catch_up_at_submit(heap: usize, list: &Detached) {
    if heap == 0 {
        return;
    }
    let heap = crate::descriptor::heap(heap as This);
    let Some(host) = heap.host() else { return };
    let waiting = host.buffer_changes_len();
    if waiting == 0 {
        return;
    }
    if !catch_up_on() {
        count_frame(waiting, false);
        return;
    }
    if let Some(n) = crate::draw::State::heap_catch_up(heap, host, list.host(), true) {
        count_frame(n, true);
        CATCH[C_AT_SUBMIT].fetch_add(1, Relaxed);
    }
}

/// Moves the frame's catch-up count into the line's counts once a new frame begins (without
/// the pass made ahead, whose present does it, [`kick`]).
fn end_frame_counts() {
    static FRAME: AtomicU64 = AtomicU64::new(0);
    let now = crate::frame::current();
    if FRAME.swap(now, Relaxed) != now {
        fold_frame();
    }
}

/// The ending frame's catch-up count into the line's counts.
fn fold_frame() {
    let frame = CATCH[C_FRAME].swap(0, Relaxed);
    if frame > 0 {
        CATCH[C_SLOTS].fetch_add(frame, Relaxed);
        CATCH[C_FRAMES].fetch_add(1, Relaxed);
        CATCH[C_MOST].fetch_max(frame, Relaxed);
    }
}

/// Closes a pass's list (made open, [`make`]) on the thread that took it.
fn close(list: &Detached) {
    list.host().close();
}

/// A pass's list that is not to be sent: closed and given back (counted).
fn drop_unsent(list: Detached) {
    close(&list);
    STATS[DROPPED].fetch_add(1, Relaxed);
    crate::list::recycle(vec![list], &[]);
}

/// The state at the title's present ([`kick`]): the pass for the frame that begins is asked
/// for; one still being made is made again once it ends (`again`, with `catch_up`), else that
/// one is the frame's. The list made for the frame that ends and never sent, to drop.
fn at_kick(st: &mut State, catch_up: bool) -> Option<Detached> {
    let unsent = st.ready.take();
    st.failed = false;
    if st.heap == 0 {
        st.covered = false;
        st.again = false;
    } else {
        if st.running {
            // (Without the catch-up: a pass longer than a frame is this frame's.)
            st.again |= catch_up;
        } else {
            st.asked = true;
        }
        st.covered = true;
    }
    unsent
}

/// The state once the pass's thread made a pass (`made`: its list, or none if it could not
/// be made). Asked again ([`at_kick`]): the pass is made anew for the frame that began, and
/// this one's list comes back to be dropped unsent. Otherwise it is the frame's.
fn at_made(st: &mut State, made: Option<Detached>) -> Option<Detached> {
    st.running = false;
    if std::mem::take(&mut st.again) {
        st.asked = true;
        return made;
    }
    st.ready = made;
    if st.ready.is_none() {
        // Lists that asked from here on make the pass themselves; those that asked
        // meanwhile have it made by their submission ([`before_asked`]).
        st.failed |= st.covered;
        st.covered = false;
    }
    None
}

/// `BEER_VIEW_PASS_AHEAD`: on only with `1`.
fn parse(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// Whether the pass is made ahead of the frame (`BEER_VIEW_PASS_AHEAD=1`, read once).
#[inline]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse(std::env::var("BEER_VIEW_PASS_AHEAD").ok().as_deref()) && started())
}

/// `BEER_VIEW_PASS_PRIORITY=above` (off; with `BEER_VIEW_PASS_AHEAD=1`): the `beer-view-pass`
/// thread runs above normal priority, so a pass begun at the present is done before the first
/// submission that waits for it even while the title's threads keep every processor busy.
fn raised() -> bool {
    let on = std::env::var("BEER_VIEW_PASS_PRIORITY").is_ok_and(|v| v.trim() == "above");
    if on {
        tracing::info!("BEER_VIEW_PASS_PRIORITY=above: the view pass thread runs above normal priority");
    }
    on
}

fn started() -> bool {
    if !crate::host::late() {
        tracing::warn!(
            "BEER_VIEW_PASS_AHEAD needs submissions sent ahead: the pass over the heap's buffer views stays inside a list"
        );
        return false;
    }
    let worker = || {
        crate::host::frame_thread();
        if raised() {
            // SAFETY: a plain call on our own thread.
            unsafe {
                use windows::Win32::System::Threading::*;
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
            }
        }
        if std::panic::catch_unwind(serve).is_err() {
            // A submitting thread would stand for the pass for good.
            crate::host::fail(format_args!(
                "the thread that makes the pass over the heap's buffer views ahead of the frame panicked"
            ));
        }
    };
    if let Err(e) = std::thread::Builder::new().name("beer-view-pass".into()).spawn(worker) {
        tracing::warn!(error = %e, "BEER_VIEW_PASS_AHEAD: no thread for the pass: it stays inside a list");
        return false;
    }
    tracing::info!(
        "BEER_VIEW_PASS_AHEAD=1: the pass over the heap's buffer views is made ahead of the frame by a thread of ours, \
         into a list of its own sent before the first list that reads them"
    );
    true
}

/// The pass's thread.
fn serve() {
    loop {
        let heap = {
            let mut st = state();
            while !st.asked {
                st = WORK.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            st.asked = false;
            st.running = true;
            hold(&st)
        };
        let began = Instant::now();
        let made = make(heap as This);
        let_go(heap);
        STATS[PASSES].fetch_add(1, Relaxed);
        STATS[PASS_US].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        let stale = at_made(&mut state(), made);
        MADE.notify_all();
        if let Some(list) = stale {
            CATCH[C_AGAIN].fetch_add(1, Relaxed);
            drop_unsent(list);
        }
    }
}

/// One pass for `heap`, into a host list of its own: the list, open still (the thread that
/// takes it may catch up into it, then closes it, [`close`]).
fn make(heap: This) -> Option<Detached> {
    if heap.is_null() {
        return None;
    }
    // (Alive: the caller holds a reference, [`hold`].)
    let heap = crate::descriptor::heap(heap);
    let host = heap.host()?;
    // A direct list: only direct lists ask for it ([`asks`]), and a queue runs lists of its
    // own type.
    let list = crate::list::spare_list(false)?;
    list.reset();
    list.first_use(ASKED);
    if let Some(buffer) = host.strides_buffer() {
        list.keep(buffer);
    }
    crate::draw::State::heap_pass(heap, host, &list);
    Some(Detached::own(list))
}

/// A list asked for the strides of `heap` (the title's heap object): whether a pass of the
/// thread here covers the frame, so that the list makes none itself.
pub(crate) fn serves(heap: usize) -> bool {
    if !on() {
        return false;
    }
    let mut st = state();
    if st.heap != heap {
        // Another heap than the passes were made for (or the first): held from here on; this
        // frame's pass is made inside the list.
        crate::object::add_ref(heap as This);
        let before = std::mem::replace(&mut st.heap, heap);
        st.covered = false;
        drop(st);
        let_go(before);
        STATS[INSIDE].fetch_add(1, Relaxed);
        return false;
    }
    let covered = st.covered;
    drop(st);
    STATS[if covered { SERVED } else { INSIDE }].fetch_add(1, Relaxed);
    covered
}

/// `st.heap` with a reference of the caller's (0: none): alive while the caller walks it, even if
/// a [`serves`] moves on to another heap and lets go of the reference it held.
fn hold(st: &State) -> usize {
    if st.heap != 0 {
        crate::object::add_ref(st.heap as This);
    }
    st.heap
}

/// Lets go of a reference taken on `heap` ([`hold`], [`serves`]); 0: none.
fn let_go(heap: usize) {
    if heap == 0 {
        return;
    }
    // SAFETY: an object of the layer's a reference was taken on: its function table begins as
    // IUnknown's, Release third (the heap's own, which frees it at the last reference).
    unsafe {
        let table = *(heap as *const *const [usize; 3]);
        let release: extern "system" fn(This) -> u32 = std::mem::transmute((*table)[2]);
        release(heap as This);
    }
}

/// The title's present begins: the pass for the frame after it begins. One made for the frame
/// that ends and never asked for is dropped.
pub(crate) fn kick() {
    if !on() {
        return;
    }
    // The ending frame's catch-up counts, and the slots written after its last look.
    fold_frame();
    let catch_up = catch_up_on();
    let (unsent, heap) = {
        let mut st = state();
        let heap = hold(&st);
        // (Read under the lock, before the pass this present asks for can take them.)
        if heap != 0
            && let Some(host) = crate::descriptor::heap(heap as This).host()
        {
            CATCH[C_AT_PRESENT].fetch_add(host.buffer_changes_len() as u64, Relaxed);
        }
        (at_kick(&mut st, catch_up), heap)
    };
    WORK.notify_one();
    let_go(heap);
    if let Some(list) = unsent {
        drop_unsent(list);
    }
}

/// On the thread that submits the title's `lists` (translated, closed), before they are
/// taken: if one of them asked for the heap's strides and the frame's pass is not sent yet,
/// its list, to be sent first (the thread stands for a pass still being made).
pub(crate) fn before(lists: &[This]) -> Option<Detached> {
    if !asks(lists) {
        return None;
    }
    before_asked()
}

/// Whether the pass is wanted ahead of `lists`, read before they are taken: one of their
/// direct host lists asked for the heap's strides and the frame's pass is not sent yet
/// ([`before`]). A compute list made its pass itself.
pub(crate) fn asks(lists: &[This]) -> bool {
    if !on() || !wanted() {
        return false;
    }
    lists.iter().flat_map(|&l| crate::list::host_lists_of(l)).any(|h| !h.compute && h.used(ASKED))
}

/// Whether the frame's pass is still to be sent (or made again after it failed).
fn wanted() -> bool {
    let st = state();
    st.failed || (st.covered && (st.ready.is_some() || st.running || st.asked))
}

/// [`before`] for lists that asked ([`asks`]): the pass's list, once made, if it is still
/// to be sent (`BEER_SUBMIT_AHEAD` asks this on its thread, in the order of the title's calls).
pub(crate) fn before_asked() -> Option<Detached> {
    if !wanted() {
        return None;
    }
    let mut st = state();
    if st.running || st.asked {
        let began = Instant::now();
        while st.running || st.asked {
            st = MADE.wait_timeout(st, Duration::from_millis(20)).unwrap_or_else(|e| e.into_inner()).0;
        }
        let us = began.elapsed().as_micros() as u64;
        STATS[STOOD].fetch_add(1, Relaxed);
        STATS[STOOD_US].fetch_add(us, Relaxed);
        STATS[STOOD_MOST].fetch_max(us, Relaxed);
    }
    let list = st.ready.take();
    let failed = list.is_none() && std::mem::take(&mut st.failed);
    let heap = hold(&st);
    drop(st);
    let list = match list {
        Some(list) => {
            // `BEER_VIEW_PASS_CATCHUP`: what the title wrote since the pass's look.
            catch_up_at_submit(heap, &list);
            Some(list)
        }
        // The pass failed after lists counted on it: made here, sent before them.
        None if failed => make(heap as This),
        None => None,
    };
    let_go(heap);
    if let Some(list) = &list {
        close(list);
        STATS[SENT].fetch_add(1, Relaxed);
    }
    list
}

/// Every 5 s with the frame lines, over `frames` frames since the last: the pass made ahead
/// (with `BEER_VIEW_PASS_AHEAD=1`), and the slots the title wrote after the frame's pass took
/// its look (`BEER_VIEW_PASS_CATCHUP`), when there were any.
pub(crate) fn line(frames: f64) {
    if frames <= 0.0 {
        return;
    }
    if on() {
        let v: Vec<f64> = STATS.iter().map(|a| a.swap(0, Relaxed) as f64).collect();
        tracing::info!(
            "view pass ahead (BEER_VIEW_PASS_AHEAD), a frame: {:.2} passes made into a list of their own, {:.2} ms each; \
             {:.2} of their lists sent ahead of the first list that asked, {:.2} dropped unsent; submitting threads stood \
             for a pass {:.2} times, {:.2} ms (longest {:.1}); lists that asked: {:.1} served by a pass made ahead, {:.1} \
             made the pass themselves",
            v[PASSES] / frames,
            if v[PASSES] > 0.0 { v[PASS_US] / 1000.0 / v[PASSES] } else { 0.0 },
            v[SENT] / frames,
            v[DROPPED] / frames,
            v[STOOD] / frames,
            v[STOOD_US] / 1000.0 / frames,
            v[STOOD_MOST] / 1000.0,
            v[SERVED] / frames,
            v[INSIDE] / frames,
        );
    }
    let c: [u64; 9] = std::array::from_fn(|i| if i == C_FRAME { 0 } else { CATCH[i].swap(0, Relaxed) });
    if c.iter().all(|&n| n == 0) {
        return;
    }
    let caught = catch_up_on();
    tracing::debug!(
        catch_up = caught,
        "view pass: slots written after the frame's pass took its look, {} {} over {frames:.0} frames (frames with any {}, \
         most in a frame {}); catch-ups in lists as recorded {}, at the pass's submission {}, left for later as a pass held \
         the picks {}; slots still waiting at a present (the next pass takes them) {}; passes made again after a present \
         came during one {}",
        if caught { "caught up" } else { "read stale (BEER_VIEW_PASS_CATCHUP=0; the most waiting at an ask, per frame)" },
        c[C_SLOTS],
        c[C_FRAMES],
        c[C_MOST],
        c[C_AT_RECORD],
        c[C_AT_SUBMIT],
        c[C_BUSY],
        c[C_AT_PRESENT],
        c[C_AGAIN],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{Object, Table};

    #[test]
    fn the_pass_ahead_is_off_unless_asked_for() {
        assert!(!parse(None));
        assert!(!parse(Some("")));
        assert!(!parse(Some("0")));
        assert!(parse(Some("1")));
        assert!(parse(Some(" 1 ")));
    }

    static TABLE: Table<3> =
        Table([std::ptr::null(), crate::object::add_ref as *const (), crate::object::release as *const ()]);
    static HEAP: Object = Object::new(&TABLE);

    fn refs() -> u32 {
        let this = &raw const HEAP;
        crate::object::add_ref(this);
        crate::object::release(this)
    }

    #[test]
    fn the_catch_up_is_on_unless_turned_off() {
        assert!(parse_catch_up(None));
        assert!(parse_catch_up(Some("")));
        assert!(parse_catch_up(Some("1")));
        assert!(!parse_catch_up(Some("0")));
        assert!(!parse_catch_up(Some(" 0 ")));
        assert!(!parse_catch_up(Some("off")));
        assert!(!parse_catch_up(Some("FALSE")));
    }

    fn idle(heap: usize) -> State {
        State { heap, asked: false, running: false, covered: false, ready: None, failed: false, again: false }
    }

    #[test]
    fn a_present_asks_for_the_next_frames_pass() {
        let mut st = State { failed: true, ..idle(1) };
        assert!(at_kick(&mut st, true).is_none());
        assert!(st.asked && st.covered && !st.again && !st.failed);
        // No heap yet: nothing to make, nothing covered.
        let mut none = State { covered: true, ..idle(0) };
        at_kick(&mut none, true);
        assert!(!none.asked && !none.covered && !none.again);
    }

    #[test]
    fn a_pass_still_made_at_a_present_is_made_again_after_it() {
        let mut st = State { running: true, ..idle(1) };
        at_kick(&mut st, true);
        assert!(st.again && !st.asked && st.covered, "asked once the running pass ends, not now");
        // The running pass ends: its list (none here) goes back to be dropped, the frame's is asked.
        assert!(at_made(&mut st, None).is_none());
        assert!(st.asked && !st.again && !st.running && st.covered && !st.failed, "a stale pass is no failure");
        // The pass made again ends: it is the frame's.
        st.asked = false;
        st.running = true;
        at_made(&mut st, None);
        assert!(!st.asked && !st.covered && st.failed, "no list: the lists that asked make it themselves");
    }

    #[test]
    fn without_the_catch_up_a_long_pass_stays_the_frames() {
        let mut st = State { running: true, ..idle(1) };
        at_kick(&mut st, false);
        assert!(!st.again && !st.asked && st.covered);
        at_made(&mut st, None);
        assert!(!st.asked && st.failed);
    }

    #[test]
    fn the_pass_holds_its_heap_while_it_walks_it() {
        let st = idle(&raw const HEAP as usize);
        let before = refs();
        let heap = hold(&st);
        assert_eq!(heap, st.heap);
        assert_eq!(refs(), before + 1, "a reference of the pass's own, whatever serves lets go of");
        let_go(heap);
        assert_eq!(refs(), before);
        let none = State { heap: 0, ..st };
        assert_eq!(hold(&none), 0);
        let_go(0);
    }

    #[test]
    fn a_frames_catch_up_count_folds_into_the_line() {
        CATCH.iter().for_each(|a| a.store(0, Relaxed));
        count_frame(3, true);
        count_frame(2, true);
        fold_frame();
        assert_eq!(CATCH[C_FRAME].load(Relaxed), 0);
        assert_eq!(CATCH[C_SLOTS].load(Relaxed), 5);
        assert_eq!(CATCH[C_FRAMES].load(Relaxed), 1);
        assert_eq!(CATCH[C_MOST].load(Relaxed), 5);
        // Off: the most seen waiting, not a sum.
        count_frame(4, false);
        count_frame(2, false);
        assert_eq!(CATCH[C_FRAME].load(Relaxed), 4);
        CATCH.iter().for_each(|a| a.store(0, Relaxed));
    }
}
