//! The general pipelines (with `BEER_PIPELINE_BY_PLACE=1`; on unless
//! `BEER_PIPELINE_BY_PLACE_GENERAL=0`): pipelines wanted wherever the player
//! is, which the release by place never gives back, and which are made
//! ahead as the world is entered, before any ring around the player.
//!
//! A key joins them ([`Why`]) when it was first asked for within the first
//! 30 s in the world (the player's own model, the interface, the sky), when
//! the cells it was asked for in lie 100 m or more apart (in every street),
//! when a draw asked for it in half the frames or more since its first ask
//! (from 600 frames on), or when it was asked for again after its release
//! before it was made ahead (without `BEER_PIPELINE_BY_PLACE_REASK`,
//! [`super::reask`]).
//!
//! They are kept in `place-general.txt` in the pipeline cache folder, a
//! line `key why` each (with the re-ask rules `key why day misses`, the file
//! written whole then). At most [`CAP`] keys are read and held: past it no
//! more join.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use super::{Key, reask};

pub(super) const FILE: &str = "place-general.txt";
/// Most general keys read and held.
pub(super) const CAP: usize = 20_000;

/// `BEER_PIPELINE_BY_PLACE_GENERAL`: on unless `0` (read once).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let off = std::env::var("BEER_PIPELINE_BY_PLACE_GENERAL").is_ok_and(|v| v.trim() == "0");
        if off {
            tracing::info!("pipelines by place: no general pipelines are learned or kept (BEER_PIPELINE_BY_PLACE_GENERAL=0)");
        }
        !off
    })
}

/// Why a key joined the general pipelines.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Why {
    Entry,
    Spread,
    Share,
    LateAfterRelease,
}

impl Why {
    fn text(self) -> &'static str {
        match self {
            Why::Entry => "entry",
            Why::Spread => "spread",
            Why::Share => "share",
            Why::LateAfterRelease => "late_after_release",
        }
    }
}

/// The general pipelines, with the ones not on disk yet.
struct General {
    keys: HashSet<Key>,
    fresh: Vec<(Key, Why)>,
    /// With [`reask`] on: the list's entries as read (and added), the keys
    /// asked for this run, whether the file is to be written again.
    pruned: Option<Pruned>,
}

struct Pruned {
    entries: HashMap<Key, reask::Entry>,
    used: HashSet<Key>,
    today: u32,
    dirty: bool,
}

/// Read by the by-place thread ([`load`]) before anything else uses it;
/// `None` until then (and with the switch off).
static GENERAL: Mutex<Option<General>> = Mutex::new(None);
/// General keys added this run, by why.
static NEW: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The general list's keys (the first word of each line), [`CAP`] at most.
pub(super) fn parse_keys(text: &str) -> HashSet<Key> {
    text.lines()
        .filter_map(|line| line.split_ascii_whitespace().next().and_then(super::parse_key))
        .take(CAP)
        .collect()
}

/// Reads the list (on the by-place thread, once, with the switch on).
pub(super) fn load() {
    if !on() {
        return;
    }
    let mut g = GENERAL.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_some() {
        return;
    }
    let text = crate::pipeline::blobs::dir().and_then(|dir| std::fs::read_to_string(dir.join(FILE)).ok());
    *g = Some(if reask::on() {
        pruned(text.as_deref())
    } else {
        let keys = text.map_or_else(HashSet::new, |text| parse_keys(&text));
        tracing::info!(keys = keys.len(), cap = CAP, "pipelines by place: general pipelines read");
        General { keys, fresh: Vec::new(), pruned: None }
    });
}

/// The list read with [`reask`] on: its stale entries and those past the cap
/// left out ([`reask::prune`]), written again at the next save.
fn pruned(text: Option<&str>) -> General {
    let today = reask::today();
    let mut entries = text.map_or_else(HashMap::new, |t| reask::parse(t, today));
    let read = entries.len();
    let (stale, capped) = reask::prune(&mut entries, today, CAP);
    tracing::info!(
        keys = entries.len(),
        read,
        pruned_stale = stale,
        pruned_over_cap = capped,
        "pipelines by place: general pipelines read (pruned: no ask in {} runs and {} days, at most {CAP}; \
         BEER_PIPELINE_BY_PLACE_REASK)",
        reask::STALE_SESSIONS,
        reask::STALE_DAYS,
    );
    General {
        keys: entries.keys().copied().collect(),
        fresh: Vec::new(),
        pruned: Some(Pruned { entries, used: HashSet::new(), today, dirty: true }),
    }
}

fn with<R>(f: impl FnOnce(&mut General) -> R) -> Option<R> {
    GENERAL.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(f)
}

/// The general keys now.
pub(super) fn keys() -> HashSet<Key> {
    with(|g| g.keys.clone()).unwrap_or_default()
}

/// How many keys are general now.
pub(super) fn count() -> usize {
    with(|g| g.keys.len()).unwrap_or(0)
}

/// Keys added this run: entry, spread, share, late after release.
pub(super) fn added() -> [u64; 4] {
    std::array::from_fn(|i| NEW[i].load(Relaxed))
}

/// Adds `key` to the general pipelines, unless the list is full.
pub(super) fn add(key: Key, why: Why) {
    let added = with(|g| {
        if g.keys.len() >= CAP || !g.keys.insert(key) {
            return false;
        }
        g.fresh.push((key, why));
        if let Some(p) = g.pruned.as_mut() {
            p.entries.insert(key, reask::Entry { why: why.text().to_owned(), day: p.today, misses: 0 });
            p.used.insert(key);
            p.dirty = true;
        }
        true
    })
    .unwrap_or(false);
    if added {
        NEW[why as usize].fetch_add(1, Relaxed);
    }
}

/// A general key was asked for in this run ([`reask`] on): kept in the list.
pub(super) fn used(key: Key) {
    with(|g| {
        if let Some(p) = g.pruned.as_mut()
            && p.entries.contains_key(&key)
            && p.used.insert(key)
        {
            p.dirty = true;
        }
    });
}

/// Writes the keys not on disk yet (`key why` a line, appended); with
/// [`reask`] on, the list whole when it changed, through a file beside it
/// (a run ended by force leaves the old or the new one).
pub(super) fn save(dir: &std::path::Path) {
    if reask::on() {
        let text = with(|g| {
            g.fresh.clear();
            let p = g.pruned.as_mut()?;
            if !p.dirty {
                return None;
            }
            p.dirty = false;
            Some(reask::lines(&p.entries, &p.used, p.today))
        })
        .flatten();
        let Some(text) = text else { return };
        let tmp = dir.join(format!("{FILE}.new"));
        let written = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, dir.join(FILE)));
        if let Err(e) = written {
            tracing::warn!(error = %e, "pipelines by place: general pipelines not saved");
            with(|g| {
                if let Some(p) = g.pruned.as_mut() {
                    p.dirty = true;
                }
            });
        }
        return;
    }
    let fresh = with(|g| std::mem::take(&mut g.fresh)).unwrap_or_default();
    if fresh.is_empty() {
        return;
    }
    let text = lines(&fresh);
    let written =
        std::fs::OpenOptions::new().create(true).append(true).open(dir.join(FILE)).and_then(|mut f| f.write_all(text.as_bytes()));
    if let Err(e) = written {
        tracing::warn!(error = %e, "pipelines by place: general pipelines not saved");
    }
}

/// The appended lines for `fresh`.
fn lines(fresh: &[(Key, Why)]) -> String {
    fresh.iter().map(|(key, why)| format!("{} {}\n", super::key_text(*key), why.text())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn general_lines_read_back_and_stop_at_the_cap() {
        let text = lines(&[(1, Why::Entry), (2, Why::Spread), (3, Why::LateAfterRelease)]);
        assert_eq!(text.lines().next(), Some(format!("{} entry", super::super::key_text(1)).as_str()));
        let keys = parse_keys(&format!("{text}junk line\n\n"));
        assert_eq!(keys, [1, 2, 3].into());
        let many: Vec<(Key, Why)> = (0..CAP as u128 + 50).map(|k| (k, Why::Share)).collect();
        assert_eq!(parse_keys(&lines(&many)).len(), CAP);
    }
}
