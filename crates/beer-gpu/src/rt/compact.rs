//! Static compaction of the prebuilt structures, `BEER_RT_COMPACT=1` (off by default; it turns
//! the generations on, `super::generations`).
//!
//! A prebuilt bottom level (a rehydrate's, in a slab) that takes no updates is built with
//! `ALLOW_COMPACTION` and its compacted size asked for. Once the submission that built it has
//! landed (the size is written then) it waits in a queue ([`landed`]); a later list that
//! records host builds copies it, compacted, into a range of its size ([`run`]) as a new
//! generation, and the full one goes once the GPU is done with it. For as long as both exist
//! the bytes are held twice: the source bytes held so at once are capped ([`HELD_MOST`]) and
//! counted ([`held`]). A structure is compacted only where that saves at least 1 KiB and a
//! tenth of it ([`classify`]).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::generations::{COPY_ACCESS, Generation, ListAccess, Recordings, switch_on};
use super::*;

/// `BEER_RT_COMPACT=1`: the prebuilt structures compacted (above).
pub(super) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = switch_on("BEER_RT_COMPACT");
        if on {
            tracing::info!(
                held_mib = HELD_MOST >> 20,
                per_pass = PASS_MOST,
                "host ray tracing: prebuilt structures compacted once built (BEER_RT_COMPACT)"
            );
        }
        on
    })
}

/// Source bytes of compactions not yet done with (held twice) at most.
pub(super) const HELD_MOST: u64 = 16 << 20;

/// Compactions one pass records at most.
pub(super) const PASS_MOST: usize = 64;

/// Structures waiting for a pass at most; past it the oldest wait is let go of (counted).
const QUEUED_MOST: usize = 8192;

/// Whether a structure built with `flags` by a rehydrate (`top`: a top level) is built for
/// compaction: a bottom level that takes no updates.
pub(super) fn static_compactable(top: bool, updatable: bool, wanted: bool) -> bool {
    wanted && !top && !updatable
}

/// The flags a rehydrate of a structure builds with: `flags`, with `ALLOW_COMPACTION` where it
/// is compacted afterwards.
pub(super) fn rehydrate_flags(top: bool, flags: u32) -> u32 {
    if static_compactable(top, flags & 0x1 != 0, wanted()) { flags | ALLOW_COMPACTION } else { flags }
}

/// Whether `g`, just submitted, waits for a compaction once it has landed.
pub(super) fn candidate(g: &Generation) -> bool {
    wanted() && g.lease.is_some() && !g.top && !g.updatable && g.compactable && g.compacted.is_some() && g.updated.is_none()
}

/// What a waiting structure is now.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Eligibility {
    /// Compacted to this many bytes.
    Ready(u64),
    /// Not to be compacted: replaced, gone, or not worth it.
    Discard,
}

/// A structure of `source` bytes whose generation is `generation` while the one standing is
/// `current`: compacted to `read()` bytes (the card's answer, read only for the one standing)
/// when that, on 256 bytes, saves at least 1 KiB and a tenth.
pub(super) fn classify(generation: u64, current: u64, source: u64, read: impl FnOnce() -> u64) -> Eligibility {
    if generation != current {
        return Eligibility::Discard;
    }
    let n = read();
    let Some(aligned) = n.checked_add(255).map(|n| n & !255) else { return Eligibility::Discard };
    if n == 0 || aligned >= source {
        return Eligibility::Discard;
    }
    let saved = source - aligned;
    if saved >= 1024 && saved.saturating_mul(10) >= source { Eligibility::Ready(n) } else { Eligibility::Discard }
}

/// The structures waiting, by name, with their generation.
static QUEUE: Mutex<VecDeque<(u64, Weak<Generation>)>> = Mutex::new(VecDeque::new());

/// Counts: queued, let go of past the queue's most, compacted, their bytes before and after,
/// let go of as replaced or not worth it, passes that stopped at the cap.
const K_QUEUED: usize = 0;
const K_DROPPED: usize = 1;
const K_COMPACTED: usize = 2;
const K_FROM: usize = 3;
const K_TO: usize = 4;
const K_DISCARDED: usize = 5;
const K_CAPPED: usize = 6;
static K: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// Compactions recorded and not yet done with, and their source bytes.
static HELD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// One compaction's source bytes counted in [`HELD`], from its recording until the source
/// generation goes (or the list is reset without running).
pub(super) struct Held(u64);

impl Held {
    pub(super) fn new(bytes: u64) -> Held {
        HELD[0].fetch_add(1, Ordering::Relaxed);
        HELD[1].fetch_add(bytes, Ordering::Relaxed);
        Held(bytes)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        HELD[0].fetch_sub(1, Ordering::Relaxed);
        HELD[1].fetch_sub(self.0, Ordering::Relaxed);
    }
}

/// Compactions held now: (count, source bytes).
pub(super) fn held() -> (u64, u64) {
    (HELD[0].load(Ordering::Relaxed), HELD[1].load(Ordering::Relaxed))
}

/// The submission that built `built` (name, generation) has landed: they wait for a pass.
pub(super) fn landed(built: Vec<(u64, Weak<Generation>)>) {
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    K[K_QUEUED].fetch_add(built.len() as u64, Ordering::Relaxed);
    q.extend(built);
    let over = q.len().saturating_sub(QUEUED_MOST);
    if over > 0 {
        K[K_DROPPED].fetch_add(over as u64, Ordering::Relaxed);
        q.drain(..over);
    }
}

/// Takes from `pending` the entries ready now, front first, while their source bytes fit
/// `room` and they are fewer than [`PASS_MOST`]; the ones to let go of are taken out too (to
/// be dropped by the caller), the others stay. `size` is an entry's source bytes, `check` its
/// [`Eligibility`] (`None`: its generation is gone).
pub(super) fn partition<T>(
    pending: &mut VecDeque<(u64, Weak<T>)>,
    room: u64,
    size: impl Fn(&T) -> u64,
    mut check: impl FnMut(u64, &Arc<T>) -> Eligibility,
) -> (Vec<(u64, Arc<T>, u64)>, Vec<Weak<T>>) {
    let mut ready = Vec::new();
    let mut dropped = Vec::new();
    let mut used = 0u64;
    while ready.len() < PASS_MOST {
        let Some((at, weak)) = pending.front() else { break };
        let Some(g) = weak.upgrade() else {
            dropped.extend(pending.pop_front().map(|e| e.1));
            continue;
        };
        // One over the most held at once never fits a pass: let go of
        // (uncompacted) rather than keep every structure behind it waiting.
        if size(&g) > HELD_MOST {
            dropped.extend(pending.pop_front().map(|e| e.1));
            continue;
        }
        match check(*at, &g) {
            Eligibility::Discard => {
                dropped.extend(pending.pop_front().map(|e| e.1));
            }
            Eligibility::Ready(n) => {
                let source = size(&g);
                if used + source > room {
                    break;
                }
                used += source;
                let (at, _) = pending.pop_front().unwrap();
                ready.push((at, g, n));
            }
        }
    }
    (ready, dropped)
}

/// On `l`, recording host builds now: compactions of the structures waiting, while the bytes
/// held twice stay under [`HELD_MOST`]. Each is a copy into a new slab range of its compacted
/// size, published as a new generation of the structure ([`Recordings`]); its source goes once
/// the GPU is done with it.
pub(super) fn run(l: &HostList) {
    if !wanted() {
        return;
    }
    let Ok(l4) = l.list.cast::<ID3D12GraphicsCommandList4>() else { return };
    let room = HELD_MOST.saturating_sub(held().1);
    let (ready, dropped) = {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if q.is_empty() {
            return;
        }
        let m = map_read();
        let Some(m) = m.as_ref() else { return };
        let (ready, dropped) = partition(&mut q, room, |g: &Generation| g.size, |at, g| {
            let current = m
                .get(&at)
                .filter(|v| v.pending.is_empty())
                .and_then(|v| v.submitted.as_ref())
                .map_or(0, |s| s.build);
            classify(g.build, current, g.size, || g.compacted_size().unwrap_or(0))
        });
        if !q.is_empty() && ready.len() < PASS_MOST && room < HELD_MOST {
            K[K_CAPPED].fetch_add(1, Ordering::Relaxed);
        }
        (ready, dropped)
    };
    K[K_DISCARDED].fetch_add(dropped.len() as u64, Ordering::Relaxed);
    drop(dropped);
    if ready.is_empty() {
        return;
    }
    let mut access = ListAccess::new(l.id());
    let mut recording = Recordings::default();
    let mut copies: Vec<(u64, u64)> = Vec::new();
    let mut resources: Vec<ID3D12Resource> = Vec::new();
    for (at, g, n) in ready {
        let Some(lease) = Lease::take(n).map(Arc::new) else { continue };
        // Only while no other list records a write or a copy of it: the copy reads the
        // structure's buffer, which a write in place would change under it.
        {
            let mut claims = COPY_ACCESS.lock().unwrap_or_else(|e| e.into_inner());
            if claims.get(&at).is_some_and(|a| !a.writers.is_empty() || a.readers != 0) || !access.write(&mut claims, at) {
                continue;
            }
        }
        let mut guard = map();
        let Some(m) = guard.as_mut() else { break };
        // Still the generation sized, with no writer pending.
        if m.get(&at).is_none_or(|v| !v.pending.is_empty() || v.submitted.as_ref().is_none_or(|s| s.build != g.build)) {
            drop(guard);
            access.release(at);
            continue;
        }
        recording.prior.push(g.clone());
        recording.with_replaced.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(Held::new(g.size)));
        copies.push((lease.gpu, g.gpu));
        collect_build_resource(&mut resources, &g.resource);
        collect_build_resource(&mut resources, &lease.resource);
        recording.put(
            m,
            at,
            l.id(),
            Structure {
                resource: lease.resource.clone(),
                gpu: lease.gpu,
                size: n,
                lease: Some(lease),
                span: None,
                top: false,
                updatable: false,
                build_flags: g.build_flags,
                geom_sig: g.geom_sig,
                holds: None,
                range: g.range.clone(),
                ranges: None,
                compactable: false,
                compacted: None,
                updated: None,
                slot: None,
            },
        );
        drop(guard);
        K[K_COMPACTED].fetch_add(1, Ordering::Relaxed);
        K[K_FROM].fetch_add(g.size, Ordering::Relaxed);
        K[K_TO].fetch_add(n, Ordering::Relaxed);
    }
    if copies.is_empty() {
        return;
    }
    l.hold(Box::new(access));
    l.note_rt_write();
    let barriers = || if scoped_uav() { uav_barriers_or_global(resources.iter()) } else { vec![uav_barrier()] };
    // SAFETY: an open list; the sources and destinations live while the list holds the
    // recording (its generations, given to the list below).
    unsafe {
        l4.ResourceBarrier(&barriers());
        for &(dest, source) in &copies {
            l4.CopyRaytracingAccelerationStructure(dest, source, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT);
        }
        l4.ResourceBarrier(&barriers());
    }
    recording.attach(l);
    let done = K[K_COMPACTED].load(Ordering::Relaxed);
    let before = done - copies.len() as u64;
    if before == 0 || done / 1024 != before / 1024 {
        let (count, bytes) = held();
        tracing::info!(
            compacted = done,
            saved_mib = (K[K_FROM].load(Ordering::Relaxed) - K[K_TO].load(Ordering::Relaxed)) >> 20,
            held = count,
            held_kib = bytes >> 10,
            "host ray tracing: prebuilt structures compacted"
        );
    }
}

/// The report's line (diagnostics).
#[cfg(feature = "diagnostics")]
pub(super) fn report(frames: f64) {
    if !wanted() {
        return;
    }
    let k: Vec<u64> = K.iter().map(|v| v.load(Ordering::Relaxed)).collect();
    let queued = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).len();
    let (count, bytes) = held();
    tracing::debug!(
        "  host ray tracing, static compaction: {} compacted ({:.1} MiB to {:.1} MiB), {} waiting, {} queued in all, \
         {} let go of past the queue's most, {} replaced or not worth it, passes at the cap {}; held twice now {count} \
         ({:.1} MiB); per frame {:.2}",
        k[K_COMPACTED],
        k[K_FROM] as f64 / f64::from(1u32 << 20),
        k[K_TO] as f64 / f64::from(1u32 << 20),
        queued,
        k[K_QUEUED],
        k[K_DROPPED],
        k[K_DISCARDED],
        k[K_CAPPED],
        bytes as f64 / f64::from(1u32 << 20),
        k[K_COMPACTED] as f64 / frames.max(1.0),
    );
}

#[cfg(test)]
mod tests {
    use super::{Eligibility, HELD_MOST, Held, PASS_MOST, classify, held, partition, static_compactable};
    use std::collections::VecDeque;
    use std::sync::Arc;

    #[test]
    fn compaction_threshold_uses_the_aligned_result_and_skips_updateable_blas() {
        let at = |source, raw| classify(8, 8, source, || raw);
        assert_eq!(at(4096, 3072), Eligibility::Ready(3072));
        assert_eq!(at(4096, 3073), Eligibility::Discard);
        assert_eq!(at(20 * 1024, 18 * 1024), Eligibility::Ready(18 * 1024));
        assert_eq!(at(20 * 1024, 18 * 1024 + 1), Eligibility::Discard);
        assert_eq!(at(4096, u64::MAX), Eligibility::Discard);
        assert_eq!(at(4096, 0), Eligibility::Discard);
        assert!(static_compactable(false, false, true));
        assert!(!static_compactable(false, true, true), "ALLOW_UPDATE keeps its original placement");
        assert!(!static_compactable(true, false, true));
        assert!(!static_compactable(false, false, false), "off unless asked");
    }

    /// The size is read only for the generation standing: one replaced is let go of unread.
    #[test]
    fn compaction_reads_the_size_only_for_the_standing_generation() {
        let reads = std::cell::Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            1024
        };
        assert_eq!(classify(8, 9, 4096, read), Eligibility::Discard);
        assert_eq!(classify(8, 0, 4096, read), Eligibility::Discard);
        assert_eq!(reads.get(), 0);
        assert_eq!(classify(8, 8, 4096, read), Eligibility::Ready(1024));
        assert_eq!(reads.get(), 1);
    }

    #[test]
    fn static_compaction_pass_caps_source_bytes_and_count() {
        for (size, expected) in [(1u64 << 20, 16), (4096, PASS_MOST)] {
            let leases: Vec<_> = (0..80).map(|_| Arc::new(size)).collect();
            let mut pending: VecDeque<_> = leases.iter().enumerate().map(|(i, l)| (i as u64, Arc::downgrade(l))).collect();
            let (ready, dropped) = partition(&mut pending, HELD_MOST, |s| *s, |_, _| Eligibility::Ready(2048));
            assert_eq!(ready.len(), expected);
            assert!(dropped.is_empty());
            assert_eq!(pending.len(), leases.len() - expected);
        }
    }

    /// Entries whose generation is gone or not worth compacting leave the queue; the others
    /// wait in order behind the cap.
    #[test]
    fn a_pass_lets_go_of_the_gone_and_keeps_the_rest_in_order() {
        let alive: Vec<_> = (0..4).map(|i| Arc::new(4096u64 + i)).collect();
        let gone = Arc::new(1u64);
        let mut pending: VecDeque<_> = VecDeque::new();
        pending.push_back((0, Arc::downgrade(&gone)));
        for (i, a) in alive.iter().enumerate() {
            pending.push_back((i as u64 + 1, Arc::downgrade(a)));
        }
        drop(gone);
        let (ready, dropped) = partition(&mut pending, 2 * 4097, |s| *s, |at, _| {
            if at == 2 { Eligibility::Discard } else { Eligibility::Ready(1024) }
        });
        assert_eq!(ready.iter().map(|r| r.0).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(dropped.len(), 2);
        assert_eq!(pending.iter().map(|p| p.0).collect::<Vec<_>>(), [4]);
    }

    /// A structure larger than the most held at once is let go of, never kept at the front
    /// of the queue holding up the rest.
    #[test]
    fn a_structure_over_the_most_held_does_not_stall_the_queue() {
        let huge = Arc::new(HELD_MOST + 1);
        let small: Vec<_> = (0..3).map(|_| Arc::new(4096u64)).collect();
        let mut pending: VecDeque<_> = VecDeque::new();
        pending.push_back((0, Arc::downgrade(&huge)));
        for (i, s) in small.iter().enumerate() {
            pending.push_back((i as u64 + 1, Arc::downgrade(s)));
        }
        let (ready, dropped) = partition(&mut pending, HELD_MOST, |s| *s, |_, _| Eligibility::Ready(1024));
        assert_eq!(ready.iter().map(|r| r.0).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(dropped.len(), 1);
        assert!(pending.is_empty());
    }

    /// The count of bytes held twice goes back to zero once every compaction is done with.
    #[test]
    fn held_count_returns_to_zero() {
        assert_eq!(held(), (0, 0));
        let a = Held::new(4096);
        let b = Held::new(1 << 20);
        assert_eq!(held(), (2, 4096 + (1 << 20)));
        drop(a);
        assert_eq!(held(), (1, 1 << 20));
        drop(b);
        assert_eq!(held(), (0, 0));
    }
}
