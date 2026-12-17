//! Top levels published after their build's fence, `BEER_RT_PUBLISH_AFTER_FENCE=1` (off by
//! default; it turns the generations on, `super::generations`).
//!
//! Off, a top level is built where the title allocated it, in place: a list of another queue,
//! or one recorded earlier and run later, that traces it while the build runs reads a
//! structure half written.
//!
//! On, each top-level build (and copy into a top level) goes into a buffer of the top level's
//! rotation that no generation still owns: the title's own range at its address first, then up
//! to [`MOST_SLOTS`]` - 1` buffers of the layer's ([`TopSlot`]). A slot is free only when nothing
//! holds it: every generation built in it holds it ([`Structure::slot`]), and a generation is
//! held by every list that built, copied or bound it until that list is reset, by heap slots
//! that show it, and by the map until a newer one is submitted and the GPU is done with the
//! old. A list that binds the top level ([`bound`]) gets its own list's newest build if it
//! made one, else the newest build whose submission has landed ([`super::generations::Publish`]),
//! else (nothing landed yet, the first build) the newest. Heap slots show the newest landed
//! build: a slot whose card address moved is written again when it lands. An update reads the
//! generation its list is sure runs before it (its own list's, or one submitted) and writes a
//! free slot; with none, it is a full build. Where no slot is free and no buffer can be made
//! (the cap, [`EXTRA_MOST`]), the build is made in place as before, counted.
//!
//! So ray tracing in a list another list's build would race sees the top level of the last
//! build that has landed: with the title keeping two frames in flight, one frame old, two at
//! most when the GPU is behind.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::generations::{Generation, Versions, switch_on};
use super::*;

/// `BEER_RT_PUBLISH_AFTER_FENCE=1`: top levels double-buffered and published after their
/// build's fence (above).
pub(super) fn publish_after_fence() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = switch_on("BEER_RT_PUBLISH_AFTER_FENCE");
        if on {
            tracing::info!(
                most = MOST_SLOTS,
                extra_mib = EXTRA_MOST >> 20,
                "host ray tracing: top levels published after their build's fence (BEER_RT_PUBLISH_AFTER_FENCE); a \
                 build goes into a buffer no list reads, and lists see it once it has run"
            );
        }
        on
    })
}

/// Buffers a top level is built in at most: the title's range and three of the layer's.
pub(super) const MOST_SLOTS: usize = 4;

/// Bytes of the layer's top-level buffers alive at most, for every top level together.
pub(super) const EXTRA_MOST: u64 = 128 << 20;

/// Counts: builds and copies into a slot of the rotation, those made in place for want of a
/// free slot, slots made, times the cap refused one, binds of a list's own build, of the
/// newest landed one while a newer one stood, of the newest landed, of the newest with none
/// landed, updates made full builds for want of a source sure to run first, publications.
const T_ROTATED: usize = 0;
const T_IN_PLACE: usize = 1;
const T_MADE: usize = 2;
const T_CAPPED: usize = 3;
const T_BOUND_OWN: usize = 4;
const T_BOUND_STALE: usize = 5;
const T_BOUND_LANDED: usize = 6;
const T_BOUND_FIRST: usize = 7;
const T_FULL: usize = 8;
const T_PUBLISHED: usize = 9;
static T: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// The layer's top-level buffers alive and their bytes ([`TopSlot`]s with a lease).
static EXTRA: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The count of one buffer of the layer's in [`EXTRA`], from its making until it drops.
pub(super) struct Counted(u64);

impl Counted {
    fn new(bytes: u64) -> Counted {
        EXTRA[0].fetch_add(1, Ordering::Relaxed);
        EXTRA[1].fetch_add(bytes, Ordering::Relaxed);
        Counted(bytes)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        EXTRA[0].fetch_sub(1, Ordering::Relaxed);
        EXTRA[1].fetch_sub(self.0, Ordering::Relaxed);
    }
}

/// The layer's top-level buffers alive now: (buffers, bytes).
pub(super) fn extra() -> (u64, u64) {
    (EXTRA[0].load(Ordering::Relaxed), EXTRA[1].load(Ordering::Relaxed))
}

/// One buffer of a top level's rotation: the title's range at its address (`lease` none), or a
/// range of a slab of the layer's, with its own instance array.
pub(super) struct TopSlot {
    lease: Option<Arc<Lease>>,
    array: Mutex<Option<Arc<Range>>>,
    _counted: Option<Counted>,
}

/// The rotations, by the top level's name. Taken alone, or with the slabs' lock inside it
/// (a slot's lease is taken under it).
static ROTATIONS: Mutex<BTreeMap<u64, Vec<Arc<TopSlot>>>> = Mutex::new(BTreeMap::new());

fn rotations() -> std::sync::MutexGuard<'static, BTreeMap<u64, Vec<Arc<TopSlot>>>> {
    ROTATIONS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title gives `len` bytes at `at` back: the rotations of the top levels named there go
/// (their slots stay while a generation holds them).
pub(super) fn end(at: u64, len: u64) {
    let ended: Vec<Vec<Arc<TopSlot>>> = {
        let mut r = rotations();
        if r.is_empty() {
            return;
        }
        let names: Vec<u64> = r.range(at..at + len.max(1)).map(|(&n, _)| n).collect();
        names.into_iter().filter_map(|n| r.remove(&n)).collect()
    };
    drop(ended);
}

/// Where a build or copy writes ([`super::generations::record_jobs`]).
pub(super) struct Target {
    pub(super) resource: ID3D12Resource,
    pub(super) gpu: u64,
    pub(super) lease: Option<Arc<Lease>>,
    pub(super) span: Option<Arc<Span>>,
    /// The bytes it may write there.
    pub(super) room: u64,
    pub(super) slot: Option<Arc<TopSlot>>,
    pub(super) array: Option<Arc<Range>>,
}

/// Which slot of a rotation takes a build of `need` bytes: the first one nothing holds (`held`
/// says) whose room fits, else a new one while the rotation has fewer than [`MOST_SLOTS`] and
/// `make` gives one. `None`: none free and none made. Generic, for the tests.
pub(super) fn pick<S>(
    slots: &mut Vec<Arc<S>>,
    need: u64,
    room: impl Fn(&S) -> u64,
    make: impl FnOnce(usize) -> Option<S>,
) -> Option<Arc<S>> {
    if let Some(s) = slots.iter().find(|s| Arc::strong_count(s) == 1 && room(s) >= need) {
        return Some(s.clone());
    }
    if slots.len() >= MOST_SLOTS {
        return None;
    }
    let made = Arc::new(make(slots.len())?);
    slots.push(made.clone());
    Some(made)
}

/// The instance array's bytes for a top level at `dest` of `count` instances: for every count
/// the title can build there ([`TOP_ASKS`]), and no less than this build's.
fn array_len(dest: u64, len: u64) -> u64 {
    // (the title's arena entries take a lock of its own: with none of ours held)
    let given = range_at(dest).map_or(0, |r| r.1);
    let most = top_asks().range(..=given).map(|(_, &count)| count).max().unwrap_or(0);
    (u64::from(most) * 4).max(len)
}

/// A slot of `dest`'s rotation for `need` bytes and an instance array of `array` bytes: the
/// title's range (`block`, `span`, `room0`) as slot 0, the others the layer's.
fn slot_target(dest: u64, block: &ID3D12Resource, span: Option<Arc<Span>>, room0: u64, need: u64, array: u64) -> Option<Target> {
    let array_bytes = array_len(dest, array);
    let picked = {
        let mut r = rotations();
        let slots = r.entry(dest).or_insert_with(|| {
            vec![Arc::new(TopSlot { lease: None, array: Mutex::new(None), _counted: None })]
        });
        let room = |s: &TopSlot| s.lease.as_ref().map_or(room0, |l| l.len);
        pick(slots, need, room, |_| {
            let len = room0.max(need);
            if extra().1 + len > EXTRA_MOST {
                T[T_CAPPED].fetch_add(1, Ordering::Relaxed);
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::info!(
                        buffers = extra().0,
                        bytes = extra().1,
                        "host ray tracing: the top levels' buffers reached their cap; a build with no free buffer is \
                         made in place"
                    );
                });
                return None;
            }
            let lease = Arc::new(Lease::take(len)?);
            T[T_MADE].fetch_add(1, Ordering::Relaxed);
            let counted = Counted::new(lease.len);
            Some(TopSlot { lease: Some(lease), array: Mutex::new(None), _counted: Some(counted) })
        })
    }?;
    // The slot is free: nothing reads its array, which may be made again. (The title's range
    // too has one of its own: a top level made without a slot, a rehydrate's, has the shared
    // one of its name.)
    let array = {
        let mut a = picked.array.lock().unwrap_or_else(|e| e.into_inner());
        match a.as_ref().filter(|r| r.len >= array_bytes) {
            Some(r) => Some(r.clone()),
            None => {
                let made = allocate(array_bytes, 0, true);
                *a = made.clone();
                made
            }
        }
    }?;
    Some(match &picked.lease {
        None => Target {
            resource: block.clone(),
            gpu: dest,
            lease: None,
            span,
            room: room0,
            slot: Some(picked.clone()),
            array: Some(array),
        },
        Some(lease) => Target {
            resource: lease.resource.clone(),
            gpu: lease.gpu,
            lease: None,
            span: None,
            room: lease.len,
            slot: Some(picked.clone()),
            array: Some(array),
        },
    })
}

/// The build of the top level `job` (into its block `block`) as it is made where no list may
/// read it, and the structure its update reads (card address and size; `None`: a full build).
/// `latest` is the newest generation there, `basis` the one `job`'s list is sure runs before
/// it. With no free slot, in place where `latest` stands, as without publication after the
/// fence (counted).
pub(super) fn target(
    job: &Job,
    block: &ID3D12Resource,
    span: Option<Arc<Span>>,
    latest: Option<&Arc<Generation>>,
    basis: Option<&Arc<Generation>>,
    updating: bool,
) -> Option<(Target, Option<(u64, u64)>)> {
    let room0 = build_room(job.span.as_ref().map(|s| s.1), Some(job.range));
    let full = job.info.ResultDataMaxSizeInBytes;
    let source = basis.filter(|_| updating).map(|b| (b.gpu, b.size));
    if updating && source.is_none() {
        T[T_FULL].fetch_add(1, Ordering::Relaxed);
    }
    let need = source.map_or(full, |s| s.1);
    let array = u64::from(job.count) * 4;
    if let Some(t) = slot_target(job.dest, block, span.clone(), room0, need, array) {
        T[T_ROTATED].fetch_add(1, Ordering::Relaxed);
        return Some((t, source));
    }
    // In place, where the newest stands: an update reads and writes it there.
    T[T_IN_PLACE].fetch_add(1, Ordering::Relaxed);
    let at = latest.filter(|g| g.top);
    let source = at.filter(|_| updating).map(|g| (g.gpu, g.size));
    let target = match at.and_then(|g| g.slot.clone()).filter(|s| s.lease.is_some()) {
        Some(slot) => {
            let lease = slot.lease.clone()?;
            let array = slot.array.lock().unwrap_or_else(|e| e.into_inner()).clone().filter(|r| r.len >= array)?;
            Target {
                resource: lease.resource.clone(),
                gpu: lease.gpu,
                lease: None,
                span: None,
                room: lease.len,
                slot: Some(slot),
                array: Some(array),
            }
        }
        None => Target {
            resource: block.clone(),
            gpu: job.dest,
            lease: None,
            span,
            room: room0,
            slot: rotations().get(&job.dest).and_then(|r| r.first().cloned()),
            array: instance_array_for(job.dest, array),
        },
    };
    Some((target, source))
}

/// A copy of `size` bytes into the top level at `dest` (its block `block`, `span`, the title's
/// range `range`), its instance array of `array` bytes: into a free slot, else in place.
pub(super) fn copy_target(
    dest: u64,
    block: &ID3D12Resource,
    span: Option<Arc<Span>>,
    range: u64,
    size: u64,
    array: u64,
) -> Option<Target> {
    if let Some(t) = slot_target(dest, block, span.clone(), range, size, array) {
        T[T_ROTATED].fetch_add(1, Ordering::Relaxed);
        return Some(t);
    }
    T[T_IN_PLACE].fetch_add(1, Ordering::Relaxed);
    Some(Target {
        resource: block.clone(),
        gpu: dest,
        lease: None,
        span,
        room: range,
        slot: rotations().get(&dest).and_then(|r| r.first().cloned()),
        array: instance_array_for(dest, array),
    })
}

/// With publication after the fence, the generation of the top level `s` a dispatch recorded
/// on `list` now binds: its list's own newest build, else the newest that has landed
/// (`built`, what heap slots show), else (none landed yet) the one submitted, else none (the
/// caller binds the newest). `None` off.
pub(super) fn bound(s: &Versions, built: Option<&Arc<Generation>>, list: u64) -> Option<Arc<Generation>> {
    if !publish_after_fence() {
        return None;
    }
    let newest = s.latest()?;
    if let Some(own) = s.pending.iter().rev().find(|g| g.list == list) {
        T[T_BOUND_OWN].fetch_add(1, Ordering::Relaxed);
        return Some(own.clone());
    }
    match built.filter(|b| b.allocation == newest.allocation) {
        Some(b) => {
            T[if b.build == newest.build { T_BOUND_LANDED } else { T_BOUND_STALE }].fetch_add(1, Ordering::Relaxed);
            Some(b.clone())
        }
        None => {
            T[T_BOUND_FIRST].fetch_add(1, Ordering::Relaxed);
            s.submitted.clone()
        }
    }
}

/// A top level's build has landed and is shown ([`super::generations::Publish`]).
pub(super) fn published(_g: &Generation) {
    T[T_PUBLISHED].fetch_add(1, Ordering::Relaxed);
}

/// The report's line (diagnostics).
#[cfg(feature = "diagnostics")]
pub(super) fn report(frames: f64) {
    if !publish_after_fence() {
        return;
    }
    let t: Vec<u64> = T.iter().map(|v| v.swap(0, Ordering::Relaxed)).collect();
    let per = |i: usize| t[i] as f64 / frames;
    let (buffers, bytes) = extra();
    tracing::debug!(
        "  host ray tracing, top levels published after the fence, per frame: builds into a free buffer {:.2}, in \
         place {:.2} (cap reached {:.2}), buffers made {:.2}, published {:.2}; binds of the list's own build {:.2}, \
         of the last landed one {:.2}, of an older one while a newer was recorded {:.2}, of the newest with none \
         landed {:.2}; updates made full builds {:.2}; the layer's top-level buffers alive {buffers}, {:.1} MiB",
        per(T_ROTATED),
        per(T_IN_PLACE),
        per(T_CAPPED),
        per(T_MADE),
        per(T_PUBLISHED),
        per(T_BOUND_OWN),
        per(T_BOUND_LANDED),
        per(T_BOUND_STALE),
        per(T_BOUND_FIRST),
        per(T_FULL),
        bytes as f64 / f64::from(1u32 << 20),
    );
}

#[cfg(test)]
mod tests {
    use super::{Counted, MOST_SLOTS, extra, pick};
    use std::sync::Arc;

    /// A slot is taken only while nothing else holds it; a rotation grows to its most and
    /// then has none to give until one is let go of.
    #[test]
    fn a_slot_is_reused_only_when_nothing_holds_it() {
        let mut slots: Vec<Arc<u64>> = vec![Arc::new(4096)];
        let room = |s: &u64| *s;
        let a = pick(&mut slots, 1024, room, |_| Some(8192)).unwrap();
        assert_eq!(*a, 4096, "the title's range first");
        let b = pick(&mut slots, 1024, room, |_| Some(8192)).unwrap();
        assert!(!Arc::ptr_eq(&a, &b), "a held slot is not given again");
        let c = pick(&mut slots, 1024, room, |_| Some(8192)).unwrap();
        let d = pick(&mut slots, 1024, room, |_| Some(8192)).unwrap();
        assert_eq!(slots.len(), MOST_SLOTS);
        assert!(pick(&mut slots, 1024, room, |_| panic!("no more than the most")).is_none());
        drop(b);
        let again = pick(&mut slots, 1024, room, |_| panic!("one is free")).unwrap();
        assert_eq!(*again, 8192);
        drop((a, c, d, again));
        assert!(slots.iter().all(|s| Arc::strong_count(s) == 1));
    }

    /// A slot too small for a build is passed over, and one that cannot be made gives none.
    #[test]
    fn a_slot_must_fit_the_build() {
        let mut slots: Vec<Arc<u64>> = vec![Arc::new(1024)];
        let room = |s: &u64| *s;
        let big = pick(&mut slots, 4096, room, |_| Some(4096)).unwrap();
        assert_eq!(*big, 4096);
        assert!(pick(&mut slots, 8192, room, |_| None).is_none());
        assert_eq!(slots.len(), 2);
    }

    /// The count of the layer's top-level buffers goes back to where it was when they drop.
    #[test]
    fn extra_buffers_count_returns_to_zero() {
        let before = extra();
        let held: Vec<Counted> = (0..3).map(|i| Counted::new(4096 << i)).collect();
        let during = extra();
        assert!(during.0 >= before.0 + 3);
        drop(held);
        // (other tests of this module make none)
        assert_eq!(extra(), before);
        assert_eq!(extra(), (0, 0));
    }
}
