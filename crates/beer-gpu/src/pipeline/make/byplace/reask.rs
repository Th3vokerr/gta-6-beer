//! `BEER_PIPELINE_BY_PLACE_REASK=1` (off unless set, with
//! `BEER_PIPELINE_BY_PLACE=1`): a pipeline released out of range
//! ([`super::release_pass`]) and asked for again before it was made ahead is
//! waited for (within the frame's budget for such waits), and is not made
//! general for it; the general list is pruned.
//!
//! Without it, such a pipeline's ask waits within the frame's budget as any
//! first draw does, and the pipeline joins the general pipelines for good
//! ("late after release"): one long drive can hold a thousand more that way.
//!
//! With it on:
//!
//! - **The re-ask waits.** The out-of-range release marks what it releases
//!   (as the release under memory pressure does, [`super::pressure`]); its
//!   next ask waits for it (`super::super::ready`): its blob is on disk, so
//!   a load of fractions of a millisecond to a few, and the wait is held to
//!   the frame's budget for such waits (`wait_back` there: a driver that
//!   compiles one again can take seconds; one re-ask in a city drive held a
//!   frame 3.8 s when it waited in full). One line a
//!   minute, when there were any: how many waited, total and longest wait,
//!   how many over [`LONG_MS`], how many were still not made.
//! - **No promotion.** A late re-ask does not join the general pipelines
//!   ([`back_kind`]). Its place is learned as any use after an idle gap is,
//!   and it is held for [`HOLD_SECS`] after the re-ask: the out-of-range
//!   release passes it over meanwhile ([`held`]; at most [`HELD_CAP`] keys).
//! - **The general list is pruned** ([`prune`]): an entry not asked for in
//!   [`STALE_SESSIONS`] runs in a row *and* not for [`STALE_DAYS`] days is
//!   dropped at the start of a run, and the list is held to
//!   [`super::general::CAP`] entries (the stalest first). Its lines carry two
//!   more words then, `key why day misses` (`day` the last day it was asked
//!   for, days since 1970; `misses` the runs since), which a run without the
//!   switch reads as before (it takes the first word of a line).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::Key;

/// A re-asked pipeline is held this long after its late re-ask.
const HOLD_SECS: u64 = 600;
/// Most keys held at once ([`late`]): the oldest go first past it.
const HELD_CAP: usize = 4096;
/// A wait this long or longer is counted as long (a frame and more at 60 fps).
const LONG_MS: u64 = 50;
/// An entry of the general list goes after this many runs in a row without an ask...
pub(super) const STALE_SESSIONS: u32 = 20;
/// ...and this many days without one (both).
pub(super) const STALE_DAYS: u32 = 30;

/// Whether `BEER_PIPELINE_BY_PLACE_REASK` is on (read once; one line when on).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::opted_in("BEER_PIPELINE_BY_PLACE_REASK");
        if on {
            tracing::info!(
                hold_s = HOLD_SECS,
                stale_sessions = STALE_SESSIONS,
                stale_days = STALE_DAYS,
                general_cap = super::general::CAP,
                "pipelines by place: a pipeline released out of range and asked for again is waited for, and not \
                 made general; the general list is pruned (BEER_PIPELINE_BY_PLACE_REASK=1)"
            );
        }
        on
    })
}

/// What the first ask after a release is, and whether its key joins the
/// general pipelines: `made` again by then (ahead), `waits` released under
/// memory pressure (waited for), `reasked` released out of range with the
/// switch on (waited for), `reask_on` the switch.
pub(super) fn back_kind(made: bool, waits: bool, reasked: bool, reask_on: bool) -> (&'static str, bool) {
    if made {
        ("back_ready", false)
    } else if waits {
        ("back_wait", !reask_on)
    } else if reasked {
        ("back_reask_wait", false)
    } else {
        ("back_late", !reask_on)
    }
}

/// Late re-asks (not made by the ask) and when: held from the out-of-range release.
static HELD: Mutex<Option<HashMap<Key, Instant>>> = Mutex::new(None);
static LATE: AtomicU64 = AtomicU64::new(0);

/// A re-ask after a release found its pipeline not made.
pub(super) fn late(key: Key) {
    LATE.fetch_add(1, Relaxed);
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let held = held.get_or_insert_with(HashMap::new);
    hold(held, key, Instant::now(), Duration::from_secs(HOLD_SECS), HELD_CAP);
}

/// Holds `key` from `now` in `held`: what is past `hold_for` is forgotten
/// first, and the oldest past `cap`.
fn hold(held: &mut HashMap<Key, Instant>, key: Key, now: Instant, hold_for: Duration, cap: usize) {
    held.retain(|_, at| now.saturating_duration_since(*at) < hold_for);
    if held.len() >= cap && !held.contains_key(&key) {
        if let Some(oldest) = held.iter().min_by_key(|(_, at)| **at).map(|(k, _)| *k) {
            held.remove(&oldest);
        }
    }
    held.insert(key, now);
}

/// The keys held now (re-asked late within [`HOLD_SECS`]); the others forgotten.
pub(super) fn held() -> HashSet<Key> {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let Some(held) = held.as_mut() else { return HashSet::new() };
    held.retain(|_, at| at.elapsed() < Duration::from_secs(HOLD_SECS));
    held.keys().copied().collect()
}

/// How many keys are held now (for the report).
pub(super) fn held_count() -> usize {
    HELD.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, HashMap::len)
}

/// The waits: all, still not made after one, over [`LONG_MS`]; total and longest µs.
static WAITS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static WAITED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// This minute's: waits, total µs, longest µs ([`minute`]).
static MINUTE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// An ask waited `waited` for a pipeline released out of range; `made` by its end.
pub(super) fn waited(waited: Duration, made: bool) {
    let us = waited.as_micros() as u64;
    WAITS[0].fetch_add(1, Relaxed);
    if !made {
        WAITS[1].fetch_add(1, Relaxed);
    }
    if us >= LONG_MS * 1000 {
        WAITS[2].fetch_add(1, Relaxed);
    }
    WAITED[0].fetch_add(us, Relaxed);
    WAITED[1].fetch_max(us, Relaxed);
    MINUTE[0].fetch_add(1, Relaxed);
    MINUTE[1].fetch_add(us, Relaxed);
    MINUTE[2].fetch_max(us, Relaxed);
}

/// The minute's line (the by-place thread, every tick): one line a minute, when an ask waited.
pub(super) fn minute() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    if !on() {
        return;
    }
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let last = last.get_or_insert_with(Instant::now);
        if last.elapsed() < Duration::from_secs(60) {
            return;
        }
        *last = Instant::now();
    }
    let n = MINUTE[0].swap(0, Relaxed);
    let us = MINUTE[1].swap(0, Relaxed);
    let longest = MINUTE[2].swap(0, Relaxed);
    if n == 0 {
        return;
    }
    let ms = |us: u64| us as f64 / 1e3;
    tracing::info!(
        waits = n,
        waited_ms = format_args!("{:.1}", ms(us)),
        longest_ms = format_args!("{:.1}", ms(longest)),
        waits_total = WAITS[0].load(Relaxed),
        waited_ms_total = format_args!("{:.0}", ms(WAITED[0].load(Relaxed))),
        longest_ms_total = format_args!("{:.1}", ms(WAITED[1].load(Relaxed))),
        over_50ms_total = WAITS[2].load(Relaxed),
        not_made_total = WAITS[1].load(Relaxed),
        late_total = LATE.load(Relaxed),
        held = held_count(),
        "pipelines by place: asked again after an out-of-range release, waited for (the last minute)"
    );
}

/// One entry of the general list: why it joined, the last day it was asked
/// for (days since 1970), runs since without an ask.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Entry {
    pub(super) why: String,
    pub(super) day: u32,
    pub(super) misses: u32,
}

/// Days since 1970, today.
pub(super) fn today() -> u32 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| (d.as_secs() / 86_400) as u32)
}

/// The general list's lines (`key why [day misses]`): a line without the day
/// counts from `today`, one key twice keeps its latest day and fewest
/// misses; lines whose key is not one are passed over.
pub(super) fn parse(text: &str, today: u32) -> HashMap<Key, Entry> {
    let mut out: HashMap<Key, Entry> = HashMap::new();
    for line in text.lines() {
        let mut it = line.split_ascii_whitespace();
        let Some(key) = it.next().and_then(super::parse_key) else { continue };
        let why = it.next().unwrap_or("-").to_owned();
        let day = it.next().and_then(|v| v.parse().ok()).unwrap_or(today);
        let misses = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        out.entry(key)
            .and_modify(|e| {
                e.day = e.day.max(day);
                e.misses = e.misses.min(misses);
            })
            .or_insert(Entry { why, day, misses });
    }
    out
}

/// Whether an entry is stale: no ask in [`STALE_SESSIONS`] runs and [`STALE_DAYS`] days.
pub(super) fn stale(e: &Entry, today: u32) -> bool {
    e.misses >= STALE_SESSIONS && today.saturating_sub(e.day) >= STALE_DAYS
}

/// Drops the stale entries, then the stalest (oldest day, then most misses,
/// then by key) past `cap`: how many of each.
pub(super) fn prune(entries: &mut HashMap<Key, Entry>, today: u32, cap: usize) -> (usize, usize) {
    let before = entries.len();
    entries.retain(|_, e| !stale(e, today));
    let stale_n = before - entries.len();
    let over = entries.len().saturating_sub(cap);
    if over > 0 {
        let mut order: Vec<(u32, u32, Key)> = entries.iter().map(|(k, e)| (e.day, e.misses, *k)).collect();
        order.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
        for (_, _, key) in order.into_iter().take(over) {
            entries.remove(&key);
        }
    }
    (stale_n, over)
}

/// The general list's text as this run writes it: an entry asked for in
/// this run (`used`) has today's day and no misses, the others one miss more
/// than they were read with; sorted by key.
pub(super) fn lines(entries: &HashMap<Key, Entry>, used: &HashSet<Key>, today: u32) -> String {
    let mut keys: Vec<&Key> = entries.keys().collect();
    keys.sort();
    let mut text = String::new();
    for key in keys {
        let e = &entries[key];
        let (day, misses) = if used.contains(key) { (today, 0) } else { (e.day, e.misses.saturating_add(1)) };
        text.push_str(&format!("{} {} {day} {misses}\n", super::key_text(*key), e.why));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(n: u128) -> Key {
        n
    }

    fn t(n: u128) -> String {
        super::super::key_text(n)
    }

    #[test]
    fn a_late_reask_is_promoted_only_without_the_switch() {
        // Made again ahead by the ask: never promoted.
        assert_eq!(back_kind(true, false, false, false), ("back_ready", false));
        assert_eq!(back_kind(true, true, true, true), ("back_ready", false));
        // The old rules (switch off): late or waited after a release, general for good.
        assert_eq!(back_kind(false, false, false, false), ("back_late", true));
        assert_eq!(back_kind(false, true, false, false), ("back_wait", true));
        // Switch on: waited for, kept with its place, not general.
        assert_eq!(back_kind(false, false, true, true), ("back_reask_wait", false));
        assert_eq!(back_kind(false, true, false, true), ("back_wait", false));
        assert_eq!(back_kind(false, true, true, true), ("back_wait", false), "under pressure first");
        assert_eq!(back_kind(false, false, false, true), ("back_late", false));
    }

    #[test]
    fn the_general_list_reads_old_and_new_lines() {
        let text = format!(
            "{} entry\n{} spread 20000 3\n\n{} share 19990 x\n{} late_after_release 19000 1\nnotakey share\n",
            t(0xaa),
            t(0xbb),
            t(0xcc),
            t(0xbb)
        );
        let e = parse(&text, 20100);
        assert_eq!(e.len(), 3);
        assert_eq!(e[&k(0xaa)], Entry { why: "entry".into(), day: 20100, misses: 0 }, "an old line counts from today");
        assert_eq!(e[&k(0xbb)], Entry { why: "spread".into(), day: 20000, misses: 1 }, "latest day, fewest misses");
        assert_eq!(e[&k(0xcc)].misses, 0);
    }

    #[test]
    fn an_entry_goes_only_after_20_runs_and_30_days_without_an_ask() {
        let today = 20_100;
        let e = |day, misses| Entry { why: "entry".into(), day, misses };
        assert!(stale(&e(today - 30, 20), today));
        assert!(!stale(&e(today - 29, 20), today), "20 runs within a month: kept");
        assert!(!stale(&e(today - 365, 19), today), "a year, 19 runs: kept");
        assert!(!stale(&e(today + 2, 99), today), "a clock set back: kept");
        let mut all: HashMap<Key, Entry> =
            [(1, e(today - 40, 25)), (2, e(today - 1, 25)), (3, e(today - 100, 3))].into_iter().collect();
        assert_eq!(prune(&mut all, today, super::super::general::CAP), (1, 0));
        assert!(!all.contains_key(&1) && all.contains_key(&2) && all.contains_key(&3));
    }

    #[test]
    fn the_cap_drops_the_stalest_first() {
        let e = |day, misses| Entry { why: "share".into(), day, misses };
        let mut all: HashMap<Key, Entry> =
            [(0xa, e(100, 0)), (0xb, e(90, 1)), (0xc, e(90, 5)), (0xd, e(110, 9))].into_iter().collect();
        assert_eq!(prune(&mut all, 120, 2), (0, 2));
        let mut kept: Vec<Key> = all.keys().copied().collect();
        kept.sort_unstable();
        assert_eq!(kept, [0xa, 0xd], "oldest day first, then most misses");
    }

    #[test]
    fn a_run_writes_its_asks_as_today_and_one_miss_more_for_the_rest() {
        let all = parse(&format!("{} spread 20000 3\n{} entry 19000 7\n", t(0xbb), t(0xaa)), 20100);
        let used: HashSet<Key> = [k(0xaa)].into();
        let text = lines(&all, &used, 20100);
        assert_eq!(text, format!("{} entry 20100 0\n{} spread 20000 4\n", t(0xaa), t(0xbb)));
        // Read again, the same.
        assert_eq!(parse(&text, 20200)[&k(0xbb)].misses, 4);
        // A run without the switch takes the first word.
        assert_eq!(super::super::general::parse_keys(&text).len(), 2);
    }

    #[test]
    fn held_keys_are_forgotten_after_the_hold_and_capped() {
        let mut held = HashMap::new();
        let t0 = Instant::now();
        let hold_for = Duration::from_secs(600);
        for key in 0..10u128 {
            hold(&mut held, key, t0 + Duration::from_secs(key as u64), hold_for, 4);
        }
        assert_eq!(held.len(), 4, "capped, the oldest out first");
        assert!(held.contains_key(&9) && !held.contains_key(&5));
        // Past the hold, all are forgotten at the next one.
        hold(&mut held, 100, t0 + Duration::from_secs(10_000), hold_for, 4);
        assert_eq!(held.len(), 1);
    }
}
