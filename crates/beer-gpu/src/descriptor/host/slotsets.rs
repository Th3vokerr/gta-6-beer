//! A view heap's title slots that hold buffer views, and those of them
//! written (or gone) since the heap pass last took them.
//!
//! By default two locked sets, as before. With `BEER_HEAP_BITSETS=1` (off;
//! A/B) they are atomic bitsets over the heap's title slots: a descriptor
//! write of the title's then sets or clears one bit instead of taking two
//! locks, so the recording threads no longer queue on each other there.
//! The changed set has a second level, one bit per 64 slots, so taking the
//! changes reads only the words that hold any.

use std::collections::{BTreeSet, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// `BEER_HEAP_BITSETS=1`, read once.
fn bitsets_asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("BEER_HEAP_BITSETS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("descriptors: buffer view slots in atomic bitsets (BEER_HEAP_BITSETS=1)");
        }
        on
    })
}

pub(super) struct BufferSlots(Sets);

enum Sets {
    Locked {
        buffers: Mutex<BTreeSet<u32>>,
        changed: Mutex<HashSet<u32>>,
    },
    Atomic {
        buffers: AtomicSlotSet,
        changed: AtomicChangeSet,
    },
}

impl BufferSlots {
    /// The sets of a heap with `count` title slots (none for a sampler heap).
    pub(super) fn new(count: u32) -> Self {
        Self::with(count, bitsets_asked())
    }

    fn with(count: u32, atomic: bool) -> Self {
        Self(if atomic {
            Sets::Atomic {
                buffers: AtomicSlotSet::new(count),
                changed: AtomicChangeSet::new(count),
            }
        } else {
            Sets::Locked {
                buffers: Mutex::default(),
                changed: Mutex::default(),
            }
        })
    }

    /// Title slot `index` now holds a buffer view (`is_buffer`) or not;
    /// `also` runs with the change (the mirror's note of it). A slot that
    /// holds one, or held one, is among the changes. The caller holds the
    /// slot's own lock, so the two sets never disagree about one slot.
    pub(super) fn set(&self, index: u32, is_buffer: bool, also: impl FnOnce()) {
        match &self.0 {
            Sets::Locked { buffers, changed } => {
                let mut buffers = buffers.lock().unwrap_or_else(|e| e.into_inner());
                let was = if is_buffer {
                    buffers.insert(index);
                    true
                } else {
                    buffers.remove(&index)
                };
                also();
                if was {
                    changed.lock().unwrap_or_else(|e| e.into_inner()).insert(index);
                }
            }
            Sets::Atomic { buffers, changed } => {
                let was = if is_buffer {
                    buffers.insert(index);
                    true
                } else {
                    buffers.remove(index)
                };
                also();
                if was {
                    changed.insert(index);
                }
            }
        }
    }

    /// Title slot `index` was given back: among the changes if it holds a
    /// buffer view; true if it does.
    pub(super) fn freed(&self, index: u32) -> bool {
        match &self.0 {
            Sets::Locked { buffers, changed } => {
                let held = buffers.lock().unwrap_or_else(|e| e.into_inner()).contains(&index);
                if held {
                    changed.lock().unwrap_or_else(|e| e.into_inner()).insert(index);
                }
                held
            }
            Sets::Atomic { buffers, changed } => {
                let held = buffers.contains(index);
                if held {
                    changed.insert(index);
                }
                held
            }
        }
    }

    #[cfg(any(feature = "diagnostics", test))]
    pub(super) fn contains(&self, index: u32) -> bool {
        match &self.0 {
            Sets::Locked { buffers, .. } => buffers.lock().unwrap_or_else(|e| e.into_inner()).contains(&index),
            Sets::Atomic { buffers, .. } => buffers.contains(index),
        }
    }

    /// Every slot holding a buffer view, in order.
    pub(super) fn all(&self) -> Vec<u32> {
        match &self.0 {
            Sets::Locked { buffers, .. } => {
                buffers.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().collect()
            }
            Sets::Atomic { buffers, .. } => buffers.collect_all(),
        }
    }

    /// Up to `most` of them from slot `from` up, in order.
    #[cfg(any(feature = "diagnostics", test))]
    pub(super) fn from(&self, from: u32, most: usize) -> Vec<u32> {
        match &self.0 {
            Sets::Locked { buffers, .. } => {
                buffers.lock().unwrap_or_else(|e| e.into_inner()).range(from..).take(most).copied().collect()
            }
            Sets::Atomic { buffers, .. } => buffers.collect_from(from, most),
        }
    }

    #[cfg(any(feature = "diagnostics", test))]
    pub(super) fn len(&self) -> usize {
        match &self.0 {
            Sets::Locked { buffers, .. } => buffers.lock().unwrap_or_else(|e| e.into_inner()).len(),
            Sets::Atomic { buffers, .. } => buffers.count(),
        }
    }

    /// The changes since the last call, taken.
    pub(super) fn take_changes(&self) -> Vec<u32> {
        match &self.0 {
            Sets::Locked { changed, .. } => {
                std::mem::take(&mut *changed.lock().unwrap_or_else(|e| e.into_inner())).into_iter().collect()
            }
            Sets::Atomic { changed, .. } => changed.drain(),
        }
    }

    /// How many changes the next [`BufferSlots::take_changes`] would give.
    pub(super) fn changes_len(&self) -> usize {
        match &self.0 {
            Sets::Locked { changed, .. } => changed.lock().unwrap_or_else(|e| e.into_inner()).len(),
            Sets::Atomic { changed, .. } => changed.count(),
        }
    }

    #[cfg(any(feature = "diagnostics", test))]
    pub(super) fn changed(&self, index: u32) -> bool {
        match &self.0 {
            Sets::Locked { changed, .. } => changed.lock().unwrap_or_else(|e| e.into_inner()).contains(&index),
            Sets::Atomic { changed, .. } => changed.contains(index),
        }
    }
}

/// One bit per title slot. A slot past the end is never in it (the heap's
/// title slots are all below `len`).
struct AtomicSlotSet {
    bits: Box<[AtomicU64]>,
    len: u32,
}

impl AtomicSlotSet {
    fn new(len: u32) -> Self {
        Self {
            bits: (0..(len as usize).div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            len,
        }
    }

    fn insert(&self, index: u32) -> bool {
        if index >= self.len {
            return false;
        }
        let mask = 1u64 << (index & 63);
        self.bits[(index >> 6) as usize].fetch_or(mask, Ordering::AcqRel) & mask == 0
    }

    fn remove(&self, index: u32) -> bool {
        if index >= self.len {
            return false;
        }
        let mask = 1u64 << (index & 63);
        self.bits[(index >> 6) as usize].fetch_and(!mask, Ordering::AcqRel) & mask != 0
    }

    fn contains(&self, index: u32) -> bool {
        index < self.len && self.bits[(index >> 6) as usize].load(Ordering::Acquire) & (1u64 << (index & 63)) != 0
    }

    fn collect_all(&self) -> Vec<u32> {
        let mut out = Vec::new();
        for (w, word) in self.bits.iter().enumerate() {
            push_bits(&mut out, (w as u32) << 6, word.load(Ordering::Acquire), usize::MAX);
        }
        out
    }

    #[cfg(any(feature = "diagnostics", test))]
    fn collect_from(&self, from: u32, most: usize) -> Vec<u32> {
        let mut out = Vec::new();
        if from >= self.len || most == 0 {
            return out;
        }
        let first = (from >> 6) as usize;
        for (w, word) in self.bits.iter().enumerate().skip(first) {
            let mut bits = word.load(Ordering::Acquire);
            if w == first {
                bits &= !0u64 << (from & 63);
            }
            if push_bits(&mut out, (w as u32) << 6, bits, most) {
                break;
            }
        }
        out
    }

    #[cfg(any(feature = "diagnostics", test))]
    fn count(&self) -> usize {
        self.bits.iter().map(|w| w.load(Ordering::Relaxed).count_ones() as usize).sum()
    }
}

/// Pushes the slots of `bits` (a word whose first slot is `base`) onto
/// `out` until it holds `most`; true once it does.
fn push_bits(out: &mut Vec<u32>, base: u32, mut bits: u64, most: usize) -> bool {
    while bits != 0 {
        if out.len() >= most {
            return true;
        }
        out.push(base + bits.trailing_zeros());
        bits &= bits - 1;
    }
    out.len() >= most
}

/// The changed slots: a bit per slot, and a summary bit per word of them.
/// A writer sets the slot's bit, then the summary's; the drain clears a
/// summary word, then swaps the words it flagged. All four in one total
/// order (`SeqCst`): a slot set after the drain swapped its word either
/// finds the summary bit cleared and sets it again, or a later writer's
/// set, so no change is lost.
struct AtomicChangeSet {
    bits: Box<[AtomicU64]>,
    summary: Box<[AtomicU64]>,
    len: u32,
}

impl AtomicChangeSet {
    fn new(len: u32) -> Self {
        let words = (len as usize).div_ceil(64);
        Self {
            bits: (0..words).map(|_| AtomicU64::new(0)).collect(),
            summary: (0..words.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
            len,
        }
    }

    fn insert(&self, index: u32) {
        if index >= self.len {
            return;
        }
        let word = (index >> 6) as usize;
        self.bits[word].fetch_or(1u64 << (index & 63), Ordering::SeqCst);
        let summary = &self.summary[word >> 6];
        let mask = 1u64 << (word & 63);
        if summary.load(Ordering::SeqCst) & mask == 0 {
            summary.fetch_or(mask, Ordering::SeqCst);
        }
    }

    #[cfg(any(feature = "diagnostics", test))]
    fn contains(&self, index: u32) -> bool {
        index < self.len && self.bits[(index >> 6) as usize].load(Ordering::Acquire) & (1u64 << (index & 63)) != 0
    }

    /// The words the summary flags, each `(index, its bits)`.
    fn flagged(&self, mut take: impl FnMut(usize) -> u64, clear: bool, mut each: impl FnMut(usize, u64)) {
        for (s, summary) in self.summary.iter().enumerate() {
            if summary.load(Ordering::Acquire) == 0 {
                continue;
            }
            let mut flags = if clear { summary.swap(0, Ordering::SeqCst) } else { summary.load(Ordering::Acquire) };
            while flags != 0 {
                let word = (s << 6) + flags.trailing_zeros() as usize;
                flags &= flags - 1;
                each(word, take(word));
            }
        }
    }

    fn drain(&self) -> Vec<u32> {
        let mut out = Vec::new();
        self.flagged(
            |word| self.bits[word].swap(0, Ordering::SeqCst),
            true,
            |word, bits| {
                push_bits(&mut out, (word as u32) << 6, bits, usize::MAX);
            },
        );
        out
    }

    fn count(&self) -> usize {
        let mut n = 0;
        self.flagged(
            |word| self.bits[word].load(Ordering::Relaxed),
            false,
            |_, bits| n += bits.count_ones() as usize,
        );
        n
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.bits.iter().all(|w| w.load(Ordering::Acquire) == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_kinds_agree_on_a_run_of_writes() {
        for atomic in [false, true] {
            let sets = BufferSlots::with(10_000, atomic);
            let mut noted = 0;
            for (slot, buffer) in [(7, true), (8, true), (4096, true), (7, false), (9, false), (9999, true)] {
                sets.set(slot, buffer, || noted += 1);
            }
            assert_eq!(noted, 6);
            assert_eq!(sets.all(), [8, 4096, 9999], "{atomic}");
            assert_eq!(sets.from(100, 1), [4096]);
            assert_eq!(sets.len(), 3);
            assert!(sets.contains(8) && !sets.contains(7) && !sets.contains(9));
            // Slot 9 never held one: not a change.
            assert_eq!(sets.changes_len(), 4);
            assert!(sets.changed(7) && !sets.changed(9));
            let mut changes = sets.take_changes();
            changes.sort_unstable();
            assert_eq!(changes, [7, 8, 4096, 9999]);
            assert_eq!(sets.changes_len(), 0);
            assert!(sets.freed(8) && !sets.freed(7));
            assert_eq!(sets.take_changes(), [8]);
            assert!(sets.take_changes().is_empty());
        }
    }

    #[test]
    fn change_bits_drain_in_order_and_clear_their_summary() {
        let changed = AtomicChangeSet::new(10_000);
        for i in [0u32, 31, 63, 64, 4095, 4096, 9999] {
            changed.insert(i);
            assert!(changed.contains(i));
        }
        assert!(!changed.contains(1) && !changed.contains(10_000));
        changed.insert(10_000);
        assert_eq!(changed.count(), 7);
        assert_eq!(changed.drain(), [0, 31, 63, 64, 4095, 4096, 9999]);
        assert!(changed.is_empty());
        assert_eq!(changed.count(), 0);
        assert!(changed.summary.iter().all(|w| w.load(Ordering::Relaxed) == 0));
        assert!(changed.drain().is_empty());
    }

    #[test]
    fn atomic_sets_lose_no_change_under_concurrent_writers() {
        use std::sync::atomic::AtomicBool;

        const SLOTS: u32 = 10_000;
        const THREADS: u32 = 8;
        const PER_THREAD: u32 = 1_024;
        let sets = BufferSlots::with(SLOTS, true);
        let done = AtomicBool::new(false);
        let start = std::sync::Barrier::new(THREADS as usize);
        let seen = std::thread::scope(|scope| {
            let drainer = scope.spawn(|| {
                let mut seen = vec![false; SLOTS as usize];
                while !done.load(Ordering::Acquire) {
                    for slot in sets.take_changes() {
                        seen[slot as usize] = true;
                    }
                    std::thread::yield_now();
                }
                for slot in sets.take_changes() {
                    seen[slot as usize] = true;
                }
                seen
            });
            let writers: Vec<_> = (0..THREADS)
                .map(|thread| {
                    let (sets, start) = (&sets, &start);
                    scope.spawn(move || {
                        start.wait();
                        for k in 0..PER_THREAD {
                            // Threads interleave within words and across summary words.
                            let slot = (k * THREADS + thread) % SLOTS;
                            sets.set(slot, true, || {});
                            if k % 4 == 0 {
                                sets.set(slot, false, || {});
                            }
                        }
                    })
                })
                .collect();
            for writer in writers {
                writer.join().unwrap();
            }
            done.store(true, Ordering::Release);
            drainer.join().unwrap()
        });
        let mut live = Vec::new();
        for thread in 0..THREADS {
            for k in 0..PER_THREAD {
                let slot = (k * THREADS + thread) % SLOTS;
                assert!(seen[slot as usize], "lost the change of slot {slot}");
                if k % 4 != 0 {
                    live.push(slot);
                }
            }
        }
        live.sort_unstable();
        live.dedup();
        assert_eq!(sets.all(), live);
        assert_eq!(sets.len(), live.len());
        assert_eq!(sets.from(4096, 16), live.iter().copied().filter(|&s| s >= 4096).take(16).collect::<Vec<_>>());
        assert_eq!(sets.changes_len(), 0);
    }
}
