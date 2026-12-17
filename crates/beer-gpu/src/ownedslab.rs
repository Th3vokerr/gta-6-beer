//! Host copies of memory the GPU owns outside the title's alias pool
//! (`crate::shadow`'s owned copies), placed in heaps shared by many.
//!
//! Each such copy was a committed buffer of its own. Making one is a call
//! into the kernel, 1 to 3 ms on an RTX 5060, on the title's render thread
//! that binds the view asking for it. A frame reset made about 210 of them
//! in one frame (190 to 370 ms of the reset's stall), and the world's entry
//! 2,320 (640 ms). Placing a buffer in a heap made already takes
//! microseconds.
//!
//! A copy is placed at the next free offset of the heap made last, and a
//! range is never placed twice: a heap is zeroed when it is made, so a copy
//! starts with zeroed bytes, as a committed buffer did. When a copy does not
//! fit, a new heap is made and the last one is let go here: each placed copy
//! holds its heap (`crate::poolheap::hold`), so a heap goes with the last
//! copy in it, after the card is done with that copy. A copy larger than
//! [`LARGEST`] is committed as before, and so is one whose heap or placement
//! the host refuses.
//!
//! **What heaps keep.** A copy that lives on keeps its whole heap, with the
//! ranges of copies gone before it. So the bytes of the copies alive
//! (`Counts::live`) and of the heaps they keep (`Counts::kept`) are
//! counted, and a heap is made only while the heaps kept, with it, stay
//! within twice the copies alive and [`SLACK`] ([`may_grow`]). Past that a
//! copy is committed on its own until copies are let go. So the heaps
//! kept never pass twice the most bytes of copies alive at once, the slack
//! and the heap being filled; a committed buffer each kept the bytes alive.
//!
//! **Ranges used again** (`BEER_COPY_SLAB_REUSE`, on). The copies in the
//! card's memory (the GPU's own, and uploaded buffer objects) go instead in
//! small heaps of their own kind ([`ReuseSlabs`]: 8 MiB, 4 MiB on a card
//! under 10 GB), whose freed ranges are placed again. A copy's range goes
//! back when the buffer's last reference is let go (a tag of ours on the
//! buffer, [`SlotTag`]) and every submission running then has finished
//! (`crate::host::retire`). A range placed again is cleared on the card
//! before anything reads or uploads into it: its buffer waits in
//! [`PENDING_ZEROS`] for the next submission, whose preparation copies
//! zeros over it on the copy queue ahead of everything else
//! (`Host::flush_slab_zeros`), with every host queue put behind that copy.
//! An empty heap goes when another of its kind is empty, and from host
//! maintenance once idle while the card's memory is past its target (or
//! long idle on a small card). Shared copies keep the heaps above.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::{AcqRel, Acquire, Relaxed, Release}};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, ID3D12Heap, ID3D12Resource,
};
use windows::core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface};

/// The bytes of a heap.
const HEAP: u64 = 16 << 20;
/// The largest copy placed: one heap holds 16 of them at least.
const LARGEST: u64 = 1 << 20;
/// A buffer's placement alignment.
const ALIGN: u64 = 1 << 16;
/// What the heaps kept may hold past twice the copies alive.
const SLACK: u64 = 64 << 20;

/// The bytes of copies placed and alive, and of the heaps that hold them
/// (with the one placed in now).
#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
    /// Heaps of [`ReuseSlabs`] made or being made (with those not yet
    /// published while the host makes them).
    reserved: AtomicU64,
}

static COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    reserved: AtomicU64::new(0),
};

/// A heap's share of `Counts::kept`, given back when the last copy in it
/// and the heap's turn as the one placed in are over.
struct Book {
    counts: &'static Counts,
}

impl Drop for Book {
    fn drop(&mut self) {
        self.counts.kept.fetch_sub(HEAP, Relaxed);
    }
}

/// A copy's place: kept with the copy, it counts the copy's bytes as alive
/// and its heap as kept until the copy is let go.
/// A copy whose range is used again has none (its tag counts it).
pub(crate) struct Placed {
    book: Option<Arc<Book>>,
    bytes: u64,
}

impl Drop for Placed {
    fn drop(&mut self) {
        if let Some(book) = &self.book {
            book.counts.live.fetch_sub(self.bytes, Relaxed);
        }
    }
}

/// Where in a heap whose next free offset is `next` a buffer of `size`
/// bytes goes (the offset, and the next free one after it); `None` if it
/// does not fit.
fn fit(next: u64, size: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(ALIGN)?;
    let end = at.checked_add(size.checked_next_multiple_of(ALIGN)?)?;
    (end <= HEAP).then_some((at, end))
}

/// Whether one more heap of `capacity` bytes may be made for a copy of
/// `size` bytes, with `live` bytes of copies alive and `kept` bytes of heaps
/// kept.
fn may_grow(live: u64, kept: u64, size: u64, capacity: u64) -> bool {
    kept.saturating_add(capacity)
        <= live
            .saturating_add(size)
            .saturating_mul(2)
            .saturating_add(SLACK)
}

/// The heap placed in now, and its next free offset.
struct Now<H> {
    heap: H,
    next: u64,
    book: Arc<Book>,
}

/// The heaps copies are placed in, of `H` (a host heap; a stand-in in the
/// tests).
struct Slabs<H> {
    counts: &'static Counts,
    now: Option<Now<H>>,
}

impl<H: Clone> Slabs<H> {
    /// A heap and an offset in it, never placed before, for a buffer of
    /// `size` bytes, made by `make` if the last does not hold it; `None`
    /// for a copy to commit on its own.
    fn place(&mut self, size: u64, make: impl FnOnce() -> Option<H>) -> Option<(H, u64, Placed)> {
        if size == 0 || size > LARGEST {
            return None;
        }
        let bytes = size.next_multiple_of(ALIGN);
        let counts = self.counts;
        if let Some(n) = self.now.as_mut()
            && let Some((at, end)) = fit(n.next, bytes)
        {
            n.next = end;
            counts.live.fetch_add(bytes, Relaxed);
            let placed = Placed {
                book: Some(n.book.clone()),
                bytes,
            };
            return Some((n.heap.clone(), at, placed));
        }
        // The last heap is let go here: the copies in it hold it.
        self.now = None;
        if !may_grow(counts.live.load(Relaxed), counts.kept.load(Relaxed), bytes, HEAP) {
            return None;
        }
        let heap = make()?;
        counts.kept.fetch_add(HEAP, Relaxed);
        let book = Arc::new(Book { counts });
        let (at, end) = fit(0, bytes)?;
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed {
            book: Some(book.clone()),
            bytes,
        };
        self.now = Some(Now {
            heap: heap.clone(),
            next: end,
            book,
        });
        Some((heap, at, placed))
    }
}

// The two heap types have different budgets and mapping requirements.
// Do not let system memory occupancy prevent a VRAM allocation or vice
// versa. A slab never reuses a range, so a partial copy still starts zeroed.
static SHARED_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    reserved: AtomicU64::new(0),
};
/// The heaps whose ranges are used again ([`ReuseSlabs`]).
static REUSE_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    reserved: AtomicU64::new(0),
};
static SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs { counts: &COUNTS, now: None });
static SHARED: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs { counts: &SHARED_COUNTS, now: None });

/// A fresh range for an owned copy, or None to commit on its own.
fn place(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    SLABS.lock().unwrap_or_else(|e| e.into_inner()).place(size, || make(false, HEAP))
}

/// A buffer for a copy of memory the GPU owns, placed with other copies:
/// in a range used again (cleared first) where that is on, else in a fresh
/// range; `None` to commit it on its own.
pub(crate) fn owned_buffer(size: u64) -> Option<(ID3D12Resource, Placed)> {
    if size == 0 || size > LARGEST {
        return None;
    }
    if reuse_enabled() {
        return reuse_buffer(size, PoolKind::Owned);
    }
    let (heap, offset, placed) = place(size)?;
    let buffer = crate::host::host()?.owned_title_buffer(size, Some((&heap, offset)))?;
    crate::poolheap::hold(&buffer, &heap).then_some((buffer, placed))
}

/// Adapted from upstream. Retain the heap on the resource
/// itself before publishing it, including when it is a staging buffer
/// whose lifetime can extend past the shadow's.
pub(crate) fn shadow_buffer(size: u64, shared: bool) -> Option<(windows::Win32::Graphics::Direct3D12::ID3D12Resource, Placed)> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if size == 0 || size > LARGEST || !crate::perf_flags::env_bool(&ON, "BEER_SHADOW_SLABS", "pool small shadow buffers") {
        return None;
    }
    if !shared && reuse_enabled() {
        return reuse_buffer(size, PoolKind::Uploaded);
    }
    let (heap, offset, placed) = if shared {
        SHARED.lock().unwrap_or_else(|e| e.into_inner()).place(size, || make(true, HEAP))?
    } else {
        place(size)?
    };
    let buffer = crate::host::host()?.uav_buffer_from(&heap, offset, size)?;
    if !crate::poolheap::hold(&buffer, &heap) {
        return None;
    }
    crate::host::note_buffer(if shared { "shared" } else { "unordered access" }, &buffer, size);
    Some((buffer, placed))
}

// ---------------------------------------------------------------------------
// Ranges used again (`BEER_COPY_SLAB_REUSE`)
// ---------------------------------------------------------------------------

/// `BEER_COPY_SLAB_REUSE` (on): copies in the card's memory go in heaps
/// whose freed ranges are placed again; `0` keeps every range fresh.
fn reuse_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "BEER_COPY_SLAB_REUSE", "freed copy ranges placed again")
}

/// The bytes of a heap whose ranges are used again: 4 MiB on a card under
/// 10 GB, else 8 MiB.
fn reuse_capacity(tight: bool) -> u64 {
    if tight { 4 << 20 } else { 8 << 20 }
}

/// The two kinds of copies never share a heap: the GPU's own copies, and
/// uploaded buffer objects.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PoolKind {
    Owned,
    Uploaded,
}

/// A reuse heap's share of [`Counts::kept`] and [`Counts::reserved`],
/// published once the heap is made and placed in.
struct ReuseBook {
    counts: &'static Counts,
    capacity: u64,
    published: bool,
}

impl Drop for ReuseBook {
    fn drop(&mut self) {
        if self.published {
            self.counts.kept.fetch_sub(self.capacity, Relaxed);
        }
        self.counts.reserved.fetch_sub(self.capacity, Relaxed);
    }
}

/// A heap whose freed ranges are placed again. Below `zeroed` every byte
/// was placed at least once (a range there is cleared before use); from
/// it up the heap is as made, zeroed.
struct ReuseHeap<H> {
    id: u64,
    heap: H,
    size: u64,
    zeroed: u64,
    /// Freed ranges below `zeroed`, by offset, joined with their neighbours.
    free: BTreeMap<u64, u64>,
    live_bytes: u64,
    free_bytes: u64,
    empty_since: Option<u64>,
    _book: ReuseBook,
}

impl<H> ReuseHeap<H> {
    /// Where a range of `bytes` goes: never placed (no clear needed) first,
    /// else a freed one (only where a clear can be made).
    fn candidate(&self, bytes: u64, can_zero: bool) -> Option<u64> {
        if self.size - self.zeroed >= bytes {
            return Some(self.zeroed);
        }
        if !can_zero {
            return None;
        }
        self.free.iter().find_map(|(&at, &len)| (len >= bytes).then_some(at))
    }

    /// Takes `bytes` at `offset`; whether the range must be cleared first.
    fn take(&mut self, offset: u64, bytes: u64) -> bool {
        let needs_zero = offset < self.zeroed;
        if needs_zero {
            let len = self.free.remove(&offset).expect("a freed range");
            if len > bytes {
                self.free.insert(offset + bytes, len - bytes);
            }
        } else {
            self.zeroed += bytes;
        }
        self.empty_since = None;
        self.live_bytes += bytes;
        self.free_bytes -= bytes;
        needs_zero
    }

    fn give(&mut self, mut offset: u64, bytes: u64) {
        let mut len = bytes;
        if let Some((&at, &before)) = self.free.range(..offset).next_back()
            && at + before == offset
        {
            self.free.remove(&at);
            offset = at;
            len += before;
        }
        if let Some(after) = self.free.remove(&(offset + len)) {
            len += after;
        }
        self.free.insert(offset, len);
        self.live_bytes -= bytes;
        self.free_bytes += bytes;
        if self.live_bytes == 0 {
            self.empty_since = Some(crate::host::moment());
        }
    }
}

/// The heaps of each [`PoolKind`] whose ranges are used again.
struct ReuseSlabs<H> {
    pools: Mutex<[Vec<ReuseHeap<H>>; 2]>,
    counts: &'static Counts,
    /// Whether the card is small and its memory past its budget: the last
    /// empty heap of a kind goes too.
    over_budget: fn() -> bool,
}

static REUSE_SLABS: ReuseSlabs<ID3D12Heap> = ReuseSlabs::new(&REUSE_COUNTS, tight_over_budget);

fn tight_over_budget() -> bool {
    crate::cardmem::tight_budget() && crate::cardmem::figures().is_some_and(|f| f.budget != 0 && f.used > f.budget)
}

impl<H> ReuseSlabs<H> {
    const fn new(counts: &'static Counts, over_budget: fn() -> bool) -> Self {
        Self { pools: Mutex::new([Vec::new(), Vec::new()]), counts, over_budget }
    }

    /// Lets go of the empty heaps `idle` names (by when they became empty);
    /// skipped while another thread places.
    fn sweep(&self, idle: impl Fn(u64) -> bool) {
        let Ok(mut pools) = self.pools.try_lock() else { return };
        let mut gone = Vec::new();
        for pool in pools.iter_mut() {
            gone.extend(pool.extract_if(.., |h| h.empty_since.is_some_and(&idle)));
        }
        drop(pools);
        drop(gone);
    }
}

impl<H: Clone> ReuseSlabs<H> {
    /// A range of `size` bytes in a heap of `pool`'s: in the fullest heap
    /// with room, else in a new heap of `capacity` bytes made by `make`
    /// (outside the lock) while [`may_grow`] allows; `None` to commit the
    /// copy on its own. A freed range is taken only if `can_zero`.
    fn allocate(
        &'static self,
        pool: PoolKind,
        size: u64,
        capacity: u64,
        can_zero: bool,
        make: impl FnOnce(u64) -> Option<H>,
    ) -> Option<Slot<H>> {
        if size == 0 || size > LARGEST || size > capacity {
            return None;
        }
        let bytes = size.next_multiple_of(ALIGN);
        let counts = self.counts;
        let place = |heaps: &mut Vec<ReuseHeap<H>>| {
            let (h, offset) = heaps
                .iter_mut()
                .filter(|h| h.free_bytes >= bytes)
                .filter_map(|h| h.candidate(bytes, can_zero).map(|at| (h, at)))
                .min_by_key(|(h, _)| h.free_bytes)?;
            let needs_zero = h.take(offset, bytes);
            counts.live.fetch_add(bytes, Relaxed);
            Some(Slot { slabs: self, pool, heap: h.heap.clone(), heap_id: h.id, offset, bytes, needs_zero })
        };
        let mut pools = self.pools.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = place(&mut pools[pool as usize]) {
            return Some(hit);
        }
        if !may_grow(counts.live.load(Relaxed), counts.reserved.load(Relaxed), bytes, capacity) {
            return None;
        }
        counts.reserved.fetch_add(capacity, Relaxed);
        let mut book = ReuseBook { counts, capacity, published: false };
        drop(pools);
        let heap = make(capacity)?;
        let mut pools = self.pools.lock().unwrap_or_else(|e| e.into_inner());
        let heaps = &mut pools[pool as usize];
        // Another thread made one meanwhile: this one goes, off the lock.
        if let Some(hit) = place(heaps) {
            drop(pools);
            drop(heap);
            return Some(hit);
        }
        counts.kept.fetch_add(capacity, Relaxed);
        book.published = true;
        heaps.push(ReuseHeap {
            id: crate::host::fresh_id(),
            heap,
            size: capacity,
            zeroed: 0,
            free: BTreeMap::new(),
            live_bytes: 0,
            free_bytes: capacity,
            empty_since: None,
            _book: book,
        });
        place(heaps)
    }
}

/// A range taken in a reuse heap, with a reference to the heap. Given back
/// when dropped (once the buffer in it is let go and the card is done with
/// it, [`SlotTag`]).
struct Slot<H: 'static> {
    slabs: &'static ReuseSlabs<H>,
    pool: PoolKind,
    heap: H,
    heap_id: u64,
    offset: u64,
    bytes: u64,
    needs_zero: bool,
}

impl<H> Drop for Slot<H> {
    fn drop(&mut self) {
        let mut pools = self.slabs.pools.lock().unwrap_or_else(|e| e.into_inner());
        let heaps = &mut pools[self.pool as usize];
        let Some(index) = heaps.iter().position(|h| h.id == self.heap_id) else { return };
        heaps[index].give(self.offset, self.bytes);
        self.slabs.counts.live.fetch_sub(self.bytes, Relaxed);
        if heaps[index].live_bytes != 0 {
            return;
        }
        // Empty: it goes if another of its kind is empty too (off the lock).
        let other = heaps.iter().any(|h| h.id != self.heap_id && h.live_bytes == 0);
        let gone = other.then(|| heaps.swap_remove(index));
        drop(pools);
        drop(gone);
        if !(self.slabs.over_budget)() {
            return;
        }
        // A small card past its budget keeps no empty heap of the kind. The
        // budget is read outside the pool lock.
        let mut pools = self.slabs.pools.lock().unwrap_or_else(|e| e.into_inner());
        let heaps = &mut pools[self.pool as usize];
        let spare = heaps.iter().position(|h| h.live_bytes == 0).map(|i| heaps.swap_remove(i));
        drop(pools);
        drop(spare);
    }
}

/// The private data name a buffer's [`SlotTag`] is kept under.
const SLOT_TAG: GUID = GUID::from_u128(0x3c7e_51a4_8d02_4b6f_9e15_2a64_b0c9_d713);

/// A COM object of ours kept on a buffer as private data: the buffer's last
/// release (whoever holds it: views, lists, the shadow) releases it, and it
/// gives its range back once every submission running then has finished.
#[repr(C)]
struct SlotTag<H: 'static> {
    methods: &'static IUnknown_Vtbl,
    refs: AtomicU32,
    slot: Slot<H>,
}

impl<H: Send + Sync> SlotTag<H> {
    const METHODS: IUnknown_Vtbl = IUnknown_Vtbl { QueryInterface: Self::query, AddRef: Self::add_ref, Release: Self::release };

    fn unknown(slot: Slot<H>) -> IUnknown {
        let tag = Box::new(Self { methods: &Self::METHODS, refs: AtomicU32::new(1), slot });
        // SAFETY: repr(C) with the IUnknown table first; one owned reference.
        unsafe { IUnknown::from_raw(Box::into_raw(tag).cast()) }
    }

    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, S_OK};
        if out.is_null() {
            return E_POINTER;
        }
        // SAFETY: the caller passes a live tag and valid pointers.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Self::add_ref(this);
                *out = this;
                return S_OK;
            }
            *out = std::ptr::null_mut();
        }
        E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live tag of this table's type.
        unsafe { &*this.cast::<Self>() }.refs.fetch_add(1, Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: this call gives up one owned reference.
        let left = unsafe { &*this.cast::<Self>() }.refs.fetch_sub(1, AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference to the box `unknown` made.
            let tag = unsafe { Box::from_raw(this.cast::<Self>()) };
            // The range may be placed again, and cleared by the copy queue,
            // only once nothing sent so far can still use its bytes.
            crate::host::retire(tag.slot);
        }
        left
    }
}

/// A zeroed buffer of [`LARGEST`] bytes the clears copy from (never written);
/// `None` if it could not be made, and then no freed range is taken.
static ZERO_SOURCE: OnceLock<Option<ID3D12Resource>> = OnceLock::new();
/// Buffers in ranges placed again, and their sizes, to clear before the
/// next submission ([`take_pending_zeros`]).
static PENDING_ZEROS: Mutex<Vec<(ID3D12Resource, u64)>> = Mutex::new(Vec::new());
static ZEROS_WAITING: AtomicBool = AtomicBool::new(false);

pub(crate) fn zero_source() -> Option<&'static ID3D12Resource> {
    ZERO_SOURCE
        .get_or_init(|| crate::host::host()?.uav_buffer(crate::hostmem::Pool::Copies, LARGEST))
        .as_ref()
}

fn queue_zero<T: Clone>(pending: &Mutex<Vec<(T, u64)>>, waiting: &AtomicBool, needs_zero: bool, buffer: &T, size: u64) {
    if needs_zero {
        pending.lock().unwrap_or_else(|e| e.into_inner()).push((buffer.clone(), size));
        waiting.store(true, Release);
    }
}

/// Whether buffers wait for their clear ([`take_pending_zeros`]).
pub(crate) fn zeros_waiting() -> bool {
    ZEROS_WAITING.load(Acquire)
}

/// The buffers waiting for their clear, and their sizes; none wait after.
pub(crate) fn take_pending_zeros() -> Vec<(ID3D12Resource, u64)> {
    let mut queue = PENDING_ZEROS.lock().unwrap_or_else(|e| e.into_inner());
    ZEROS_WAITING.store(false, Release);
    std::mem::take(&mut *queue)
}

fn reuse_buffer(size: u64, pool: PoolKind) -> Option<(ID3D12Resource, Placed)> {
    let host = crate::host::host()?;
    let can_zero = !matches!(ZERO_SOURCE.get(), Some(None));
    let slot = REUSE_SLABS.allocate(pool, size, reuse_capacity(crate::cardmem::tight_budget()), can_zero, |cap| make(false, cap))?;
    let needs_zero = slot.needs_zero;
    if needs_zero {
        zero_source()?;
    }
    let buffer = match pool {
        PoolKind::Owned => host.owned_title_buffer(size, Some((&slot.heap, slot.offset)))?,
        PoolKind::Uploaded => host.uav_buffer_from(&slot.heap, slot.offset, size)?,
    };
    let unknown = SlotTag::unknown(slot);
    // SAFETY: the buffer keeps the tag until its own last release.
    if let Err(error) = unsafe { buffer.SetPrivateDataInterface(&SLOT_TAG, &unknown) } {
        // Its range and heap are kept for good rather than given back while
        // the buffer may still use them.
        std::mem::forget(unknown);
        tracing::warn!(%error, "host copies: a buffer refused its range's tag; the range is kept");
        return None;
    }
    // The buffer's own width: the rest of its range is never read.
    queue_zero(&PENDING_ZEROS, &ZEROS_WAITING, needs_zero, &buffer, size);
    crate::host::note_buffer(if pool == PoolKind::Owned { "GPU copy" } else { "unordered access" }, &buffer, size);
    Some((buffer, Placed { book: None, bytes: 0 }))
}

/// From host maintenance, about once a second: the reuse heaps empty a
/// while (2 s and 60 frames past the card's target, 10 s and 300 frames on
/// a small card, at once past its budget) are let go.
pub(crate) fn sweep() {
    if !reuse_enabled() {
        return;
    }
    let Some(f) = crate::cardmem::figures().filter(|f| f.budget != 0) else { return };
    let over_budget = f.used > f.budget;
    let (ms, frames) = if f.used > f.target() {
        (2_000, 60)
    } else if crate::cardmem::tight_budget() {
        (10_000, 300)
    } else {
        return;
    };
    REUSE_SLABS.sweep(|since| over_budget || crate::host::long_ago(since, ms, frames));
}

fn properties(shared: bool) -> D3D12_HEAP_PROPERTIES {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0,
    };
    if shared {
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        }
    } else {
        D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
    }
}

fn make(shared: bool, capacity: u64) -> Option<ID3D12Heap> {
    let host = crate::host::host()?;
    let counts = if shared { &SHARED_COUNTS } else { &COUNTS };
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: capacity,
        Properties: properties(shared),
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
        SAID[usize::from(shared)].call_once(|| {
            tracing::warn!(error = ?made.err(), shared, "host copies: no heap to place them in: each is made on its own (said once)")
        });
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::host::name(&heap, || if shared { "shared buffer copies".to_owned() } else { "GPU buffer copies".to_owned() });
    tracing::debug!(
        shared,
        live_mb = counts.live.load(Relaxed) >> 20,
        kept_mb = (counts.kept.load(Relaxed) + capacity) >> 20,
        "host copies: a heap made for buffer copies"
    );
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    fn reusable<H>(over: fn() -> bool) -> &'static ReuseSlabs<H> {
        Box::leak(Box::new(ReuseSlabs::new(counts(), over)))
    }

    fn slot(slabs: &'static ReuseSlabs<u64>, pool: PoolKind, bytes: u64) -> Slot<u64> {
        slabs.allocate(pool, bytes, 4 * ALIGN, true, |_| Some(crate::host::fresh_id())).unwrap()
    }

    #[test]
    fn a_range_placed_again_is_cleared_and_a_fresh_one_is_not() {
        let slabs = reusable(|| false);
        let pending = Mutex::new(Vec::new());
        let waiting = AtomicBool::new(false);
        let first = slot(slabs, PoolKind::Owned, 2 * ALIGN);
        let id = first.heap_id;
        drop(first);
        // Never placed: taken first, no clear.
        let tail = slot(slabs, PoolKind::Owned, 2 * ALIGN);
        assert_eq!((tail.heap_id, tail.offset), (id, 2 * ALIGN));
        queue_zero(&pending, &waiting, tail.needs_zero, &tail.offset, tail.bytes);
        assert!(!waiting.load(Acquire));
        // Nothing to clear from: no freed range is taken; a new heap would
        // be asked for (here none is made, and its charge goes back).
        assert!(slabs.allocate(PoolKind::Owned, ALIGN, 4 * ALIGN, false, |_| None).is_none());
        assert_eq!(slabs.counts.reserved.load(Relaxed), 4 * ALIGN);
        let reused = slot(slabs, PoolKind::Owned, ALIGN);
        assert_eq!((reused.heap_id, reused.offset), (id, 0));
        queue_zero(&pending, &waiting, reused.needs_zero, &reused.offset, reused.bytes);
        assert!(waiting.load(Acquire));
        assert_eq!(*pending.lock().unwrap(), [(0, ALIGN)]);
        let split = slot(slabs, PoolKind::Owned, ALIGN);
        assert_eq!((split.heap_id, split.offset, split.needs_zero), (id, ALIGN, true));
    }

    #[test]
    fn a_range_goes_back_with_the_last_reference_and_joins_its_neighbours() {
        let slabs = reusable(|| false);
        let a = slot(slabs, PoolKind::Owned, ALIGN);
        let b = slot(slabs, PoolKind::Owned, ALIGN);
        let id = b.heap_id;
        let c = slot(slabs, PoolKind::Owned, 2 * ALIGN);
        let resource = SlotTag::unknown(b);
        let held = resource.clone();
        drop((a, c, resource));
        assert_eq!(slabs.counts.live.load(Relaxed), ALIGN);
        // The middle range is still held: three free ranges do not join.
        assert!(slabs.allocate(PoolKind::Owned, 3 * ALIGN, 4 * ALIGN, true, |_| None).is_none());
        drop(held);
        assert_eq!(slabs.counts.live.load(Relaxed), 0);
        let all = slot(slabs, PoolKind::Owned, 4 * ALIGN);
        assert_eq!((all.heap_id, all.offset, all.needs_zero), (id, 0, true));
        slabs.sweep(|_| true);
        assert_eq!(slabs.counts.kept.load(Relaxed), 4 * ALIGN);
        drop(all);
        slabs.sweep(|_| false);
        assert_eq!(slabs.counts.kept.load(Relaxed), 4 * ALIGN);
        slabs.sweep(|_| true);
        assert_eq!((slabs.counts.kept.load(Relaxed), slabs.counts.reserved.load(Relaxed)), (0, 0));
    }

    struct Probe(&'static ReuseSlabs<Arc<Probe>>, Arc<AtomicU64>);

    impl Drop for Probe {
        fn drop(&mut self) {
            assert!(self.0.pools.try_lock().is_ok(), "a heap let go under the pool lock");
            self.1.fetch_add(1, Relaxed);
        }
    }

    #[test]
    fn the_fullest_heap_is_placed_in_and_a_second_empty_one_goes() {
        let slabs = reusable(|| false);
        let gone = Arc::new(AtomicU64::new(0));
        let take = |n| {
            slabs
                .allocate(PoolKind::Uploaded, n * ALIGN, 4 * ALIGN, true, |_| Some(Arc::new(Probe(slabs, gone.clone()))))
                .unwrap()
        };
        let sparse = take(1);
        let freed = take(3);
        let full = take(3);
        drop(freed);
        let fill = take(1);
        assert_eq!(fill.heap_id, full.heap_id);
        assert_ne!(fill.heap_id, sparse.heap_id);
        drop(sparse);
        assert_eq!(gone.load(Relaxed), 0);
        drop((full, fill));
        assert_eq!(gone.load(Relaxed), 1);
        assert_eq!(slabs.counts.kept.load(Relaxed), 4 * ALIGN);
        slabs.sweep(|_| true);
        assert_eq!(gone.load(Relaxed), 2);
        assert_eq!(slabs.counts.reserved.load(Relaxed), 0);
    }

    #[test]
    fn a_heap_made_twice_at_once_is_kept_once_and_a_failed_one_is_given_back() {
        let slabs = reusable(|| false);
        let c = slabs.counts;
        let gone = Arc::new(AtomicU64::new(0));
        let make = || Some(Arc::new(Probe(slabs, gone.clone())));
        let cap = 4 * ALIGN;
        assert!(slabs.allocate(PoolKind::Owned, ALIGN, cap, true, |_| None).is_none());
        assert_eq!(c.reserved.load(Relaxed), 0);
        let mut peer = None;
        let hit = slabs
            .allocate(PoolKind::Owned, ALIGN, cap, true, |_| {
                assert!(slabs.pools.try_lock().is_ok());
                assert_eq!(c.reserved.load(Relaxed), cap);
                peer = slabs.allocate(PoolKind::Owned, ALIGN, cap, true, |_| make());
                assert_eq!((c.reserved.load(Relaxed), c.kept.load(Relaxed)), (2 * cap, cap));
                make()
            })
            .unwrap();
        assert_eq!((c.reserved.load(Relaxed), c.kept.load(Relaxed)), (cap, cap));
        assert_eq!(gone.load(Relaxed), 1);
        let peer = peer.unwrap();
        assert_eq!(hit.heap_id, peer.heap_id);
        assert_ne!(hit.offset, peer.offset);
        drop((hit, peer));
        slabs.sweep(|_| true);
        assert_eq!(gone.load(Relaxed), 2);
    }

    #[test]
    fn the_gpus_copies_and_uploaded_objects_never_share_a_heap() {
        let slabs = reusable(|| false);
        let owned = slot(slabs, PoolKind::Owned, ALIGN);
        let uploaded = slot(slabs, PoolKind::Uploaded, ALIGN);
        assert_ne!(owned.heap, uploaded.heap);
        assert_ne!(owned.heap_id, uploaded.heap_id);
        drop((owned, uploaded));
        assert_eq!(slabs.counts.kept.load(Relaxed), 8 * ALIGN);
    }

    #[test]
    fn past_the_budget_a_small_card_keeps_no_empty_heap() {
        let slabs = reusable(|| true);
        let one = slot(slabs, PoolKind::Owned, ALIGN);
        drop(one);
        assert_eq!((slabs.counts.kept.load(Relaxed), slabs.counts.reserved.load(Relaxed)), (0, 0));
        assert_eq!(reuse_capacity(true), 4 << 20);
        assert_eq!(reuse_capacity(false), 8 << 20);
    }

    #[test]
    fn a_copy_larger_than_the_heap_is_committed_on_its_own() {
        let slabs = reusable::<u64>(|| false);
        assert!(slabs.allocate(PoolKind::Owned, 5 * ALIGN, 4 * ALIGN, true, |_| unreachable!()).is_none());
        assert!(slabs.allocate(PoolKind::Owned, 0, 4 * ALIGN, true, |_| unreachable!()).is_none());
    }

    #[test]
    fn shared_placements_match_the_committed_buffer_mapping_and_have_their_own_budget() {
        use windows::Win32::Graphics::Direct3D12::*;
        let shared = properties(true);
        assert_eq!(shared.Type, D3D12_HEAP_TYPE_CUSTOM);
        assert_eq!(shared.CPUPageProperty, D3D12_CPU_PAGE_PROPERTY_WRITE_BACK);
        assert_eq!(shared.MemoryPoolPreference, D3D12_MEMORY_POOL_L0);
        assert_eq!(properties(false).Type, D3D12_HEAP_TYPE_DEFAULT);
        assert!(!std::ptr::eq(&COUNTS, &SHARED_COUNTS));
        assert!(shadow_buffer(0, true).is_none());
        assert!(shadow_buffer(LARGEST + 1, false).is_none());
    }

    #[test]
    fn copies_are_placed_one_after_another_on_64_kib() {
        assert_eq!(fit(0, 1), Some((0, ALIGN)));
        assert_eq!(fit(ALIGN, 3 * ALIGN), Some((ALIGN, 4 * ALIGN)));
        assert_eq!(fit(ALIGN + 1, ALIGN), Some((2 * ALIGN, 3 * ALIGN)));
    }

    #[test]
    fn a_copy_that_does_not_fit_asks_for_a_new_heap() {
        assert_eq!(fit(HEAP - ALIGN, ALIGN), Some((HEAP - ALIGN, HEAP)));
        assert_eq!(fit(HEAP - ALIGN, ALIGN + 1), None);
        assert_eq!(fit(HEAP, 1), None);
        assert_eq!(fit(u64::MAX - 1, ALIGN), None);
    }

    #[test]
    fn the_largest_copy_fits_a_fresh_heap_many_times() {
        const { assert!(LARGEST <= HEAP / 16) };
        assert_eq!(fit(0, LARGEST), Some((0, LARGEST)));
    }

    #[test]
    fn copies_and_heaps_are_counted_until_let_go() {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let a = slabs.place(1, || Some(1)).unwrap();
        let b = slabs.place(ALIGN + 1, || unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert_eq!(
            (c.live.load(Relaxed), c.kept.load(Relaxed)),
            (3 * ALIGN, HEAP)
        );
        assert!(slabs.place(LARGEST + 1, || unreachable!()).is_none());
        drop((a, b));
        assert_eq!(c.live.load(Relaxed), 0);
        // The heap placed in now is still kept.
        assert_eq!(c.kept.load(Relaxed), HEAP);
        slabs.now = None;
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// Places 200,000 copies of 64 KiB, the `n`th let go `life(n)` copies
    /// later (never for `None`), and checks after each that the heaps kept
    /// stay within twice the most copies alive so far, the slack and the
    /// heap being filled. Returns the copies placed, those left to commit,
    /// and the bytes of copies alive and of heaps kept at the end.
    fn churn(life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let mut alive: std::collections::BTreeMap<u32, Vec<Placed>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            match slabs.place(ALIGN, || Some(n)) {
                Some((_, _, p)) => {
                    placed += 1;
                    match life(n) {
                        Some(l) => alive.entry(n + l.max(1)).or_default().push(p),
                        None => forever.push(p),
                    }
                }
                None => committed += 1,
            }
            let (live, kept) = (c.live.load(Relaxed), c.kept.load(Relaxed));
            most = most.max(live);
            assert!(
                kept <= 2 * most + SLACK + HEAP,
                "kept {kept} most alive {most} at {n}"
            );
        }
        (
            placed,
            committed,
            c.live.load(Relaxed),
            c.kept.load(Relaxed),
        )
    }

    /// Copies let go after a few hundred others, as a frame's are: all are
    /// placed.
    #[test]
    fn short_lived_copies_are_all_placed() {
        let (placed, committed, _, kept) = churn(|n| Some(200 + n % 300));
        assert_eq!((placed, committed), (200_000, 0));
        // The copies of about two heaps alive at the end.
        assert!(kept <= 3 * HEAP, "kept {kept}");
    }

    /// Lifetimes from one copy to about 100,000, spread: the heaps kept stay
    /// within the bound, and every copy is placed or committed.
    #[test]
    fn staggered_lifetimes_stay_within_the_bound() {
        let (placed, committed, _, _) = churn(|n| Some(n.wrapping_mul(2_654_435_761) % 100_000));
        assert_eq!(placed + committed, 200_000);
    }

    /// One copy in seven kept for good pins every heap: past the bound the
    /// rest are committed on their own, and the heaps kept stay within it.
    #[test]
    fn copies_kept_for_good_fall_back_to_their_own_buffers() {
        let (placed, committed, _, _) = churn(|n| (n % 7 != 0).then_some(300));
        assert!(
            placed > 0 && committed > 0,
            "placed {placed} committed {committed}"
        );
    }
}
