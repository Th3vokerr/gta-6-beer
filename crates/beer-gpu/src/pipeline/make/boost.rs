//! `BEER_PIPELINE_WAIT_BOOST=1` (off by default): a pipeline worker (below
//! normal priority in play) making a pipeline a title thread waits for runs
//! at normal priority until it has made it, then goes back to the priority
//! it had. A list thread was seen waiting seconds in the driver's pipeline
//! creation while the worker making that pipeline ran below the title's
//! threads.
//!
//! Workers say what they make ([`making`]) and title threads what they wait
//! for ([`waits`]), under one lock: whichever comes second raises the
//! worker, and the worker puts its own priority back when the make ends.
//! Both maps hold an entry only while its guard lives: a make or a wait
//! under way, so they drain to empty ([`held`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, GetThreadPriority, OpenThread, SetThreadPriority, THREAD_PRIORITY_NORMAL,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_INFORMATION,
};

use super::Pending;

/// `BEER_PIPELINE_WAIT_BOOST=1`, read once.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::opted_in("BEER_PIPELINE_WAIT_BOOST");
        if on {
            tracing::info!(
                "pipelines: a worker making a pipeline a title thread waits for runs at normal priority until it is \
                 made (BEER_PIPELINE_WAIT_BOOST=1)"
            );
        }
        on
    })
}

/// Raises, their milliseconds summed and the longest; title waits that
/// found a worker making their pipeline, and those that did not.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const RAISED: usize = 0;
const RAISED_MS: usize = 1;
const LONGEST_MS: usize = 2;
const WAITS_ON_WORKER: usize = 3;
const WAITS_ELSE: usize = 4;

/// The counts: raises, their milliseconds, the longest, waits that found a
/// worker, waits that did not.
fn counts() -> [u64; 5] {
    std::array::from_fn(|i| COUNTS[i].load(Relaxed))
}

/// With the switch on, the counts in a line (when the workers run out of
/// work): what the boost did, and the makes and waits under way.
pub(super) fn say() {
    if !on() {
        return;
    }
    let [raised, raised_ms, longest_ms, on_worker, elsewhere] = counts();
    let (making, waited) = held();
    tracing::info!(
        raised,
        raised_ms,
        longest_ms,
        waits_on_a_worker = on_worker,
        waits_otherwise = elsewhere,
        making_now = making,
        waited_now = waited,
        "pipelines: workers raised for a title thread's wait (BEER_PIPELINE_WAIT_BOOST)"
    );
}

/// A worker making a pipeline: its thread's handle (as an address), its
/// priority before a raise, and when it was raised.
struct Maker {
    thread: usize,
    raised: Option<(i32, Instant)>,
}

#[derive(Default)]
struct Boost {
    /// By pipeline: the worker making it.
    making: HashMap<usize, Maker>,
    /// By pipeline: title threads waiting for it.
    waited: HashMap<usize, u32>,
}

static BOOST: Mutex<Option<Boost>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Boost) -> R) -> R {
    f(BOOST.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Boost::default))
}

/// Makes and waits under way now (each map's entries).
fn held() -> (usize, usize) {
    with(|b| (b.making.len(), b.waited.len()))
}

fn key(p: &Pending) -> usize {
    std::ptr::from_ref(p) as usize
}

/// This thread's handle with the rights to read and set its priority,
/// opened once per thread (workers live as long as the process).
fn this_thread() -> Option<usize> {
    thread_local! {
        static OWN: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    let own = OWN.get();
    if own != 0 {
        return Some(own);
    }
    // SAFETY: a plain call for this thread's own id.
    let handle =
        unsafe { OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION, 0, GetCurrentThreadId()) }
            as usize;
    (handle != 0).then(|| {
        OWN.set(handle);
        handle
    })
}

/// Raises `m`'s thread to normal priority if it is below it.
fn raise(m: &mut Maker) {
    if m.raised.is_some() {
        return;
    }
    // SAFETY: a handle of a worker thread that lives as long as the process.
    let before = unsafe { GetThreadPriority(m.thread as _) };
    if before >= THREAD_PRIORITY_NORMAL {
        return;
    }
    // SAFETY: as above.
    if unsafe { SetThreadPriority(m.thread as _, THREAD_PRIORITY_NORMAL) } != 0 {
        m.raised = Some((before, Instant::now()));
        COUNTS[RAISED].fetch_add(1, Relaxed);
    }
}

/// A worker makes `p` while this lives (`None` with the switch off).
pub(super) fn making(p: &Pending) -> Option<Making> {
    if !on() {
        return None;
    }
    let thread = this_thread()?;
    let key = key(p);
    with(|b| {
        let mut m = Maker { thread, raised: None };
        if b.waited.get(&key).is_some_and(|&n| n > 0) {
            raise(&mut m);
        }
        b.making.insert(key, m);
    });
    Some(Making(key))
}

/// [`making`]'s guard: the make ended; a raised worker goes back.
pub(super) struct Making(usize);

impl Drop for Making {
    fn drop(&mut self) {
        let raised = with(|b| b.making.remove(&self.0)).and_then(|m| m.raised);
        if let Some((before, at)) = raised {
            // SAFETY: a plain call on this thread.
            unsafe { SetThreadPriority(GetCurrentThread(), before) };
            let ms = u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX);
            COUNTS[RAISED_MS].fetch_add(ms, Relaxed);
            COUNTS[LONGEST_MS].fetch_max(ms, Relaxed);
        }
    }
}

/// A title thread waits for `p` while this lives (`None` with the switch
/// off): a worker making it is raised.
pub(super) fn waits(p: &Pending) -> Option<Waiting> {
    if !on() {
        return None;
    }
    let key = key(p);
    let found = with(|b| {
        *b.waited.entry(key).or_insert(0) += 1;
        let Some(m) = b.making.get_mut(&key) else { return false };
        raise(m);
        true
    });
    COUNTS[if found { WAITS_ON_WORKER } else { WAITS_ELSE }].fetch_add(1, Relaxed);
    Some(Waiting(key))
}

/// [`waits`]' guard.
pub(super) struct Waiting(usize);

impl Drop for Waiting {
    fn drop(&mut self) {
        with(|b| {
            if let Some(n) = b.waited.get_mut(&self.0) {
                *n -= 1;
                if *n == 0 {
                    b.waited.remove(&self.0);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{Maker, raise, this_thread};
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
    };

    /// A thread below normal is raised to normal once, and what it had is
    /// kept for putting back.
    #[test]
    fn a_worker_below_normal_is_raised_once() {
        std::thread::spawn(|| {
            // SAFETY: plain calls on this thread.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            let mut m = Maker { thread: this_thread().expect("a handle"), raised: None };
            raise(&mut m);
            assert_eq!(m.raised.map(|r| r.0), Some(THREAD_PRIORITY_BELOW_NORMAL));
            // SAFETY: as above.
            assert_eq!(unsafe { GetThreadPriority(GetCurrentThread()) }, THREAD_PRIORITY_NORMAL);
            let at = m.raised;
            raise(&mut m);
            assert_eq!(m.raised, at);
            // SAFETY: as above.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        })
        .join()
        .unwrap();
    }

    /// Both maps hold an entry only while its guard lives.
    #[test]
    fn makes_and_waits_leave_nothing_behind() {
        use super::{Making, Waiting, with};
        let (k1, k2) = (0x1000usize, 0x2000usize);
        with(|b| {
            b.making.insert(k1, Maker { thread: 0, raised: None });
            *b.waited.entry(k2).or_insert(0) += 2;
        });
        let making = Making(k1);
        let (w1, w2) = (Waiting(k2), Waiting(k2));
        assert!(with(|b| b.making.contains_key(&k1) && b.waited.get(&k2) == Some(&2)));
        drop(making);
        drop(w1);
        assert!(with(|b| !b.making.contains_key(&k1) && b.waited.get(&k2) == Some(&1)));
        drop(w2);
        assert!(with(|b| !b.making.contains_key(&k1) && !b.waited.contains_key(&k2)));
    }

    /// One at normal or above is left as it is.
    #[test]
    fn a_worker_at_normal_is_left() {
        std::thread::spawn(|| {
            let mut m = Maker { thread: this_thread().expect("a handle"), raised: None };
            raise(&mut m);
            assert!(m.raised.is_none());
        })
        .join()
        .unwrap();
    }
}
