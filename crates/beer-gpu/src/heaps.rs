//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), and a list's indirect arguments. Host copies of
//! title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`).
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too. Those two never move and lie in small card
//! heaps of their own ([`Kind::CardTilesFixed`], [`FIXED_TILE_HEAP`]).
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. A heap
//! with every piece free is released, but for one spare of each kind kept
//! empty for the next buffers (uploads keep a bounded burst reserve): made and let go every frame, they would
//! otherwise make and release a heap at the boundary. When memory use
//! reaches the target on a tight-budget card, the sweep can release a card
//! spare that has stayed empty for several seconds. A heap's number stays
//! its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! **Locks.** Each kind in `POOLS` protects its own heaps and free pieces:
//! the upload heaps' takes and returns no longer wait behind the card's.
//! The driver call that makes a heap is made outside the pool lock; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`]).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A heap's size, and the largest buffer cut from one (larger ones are
/// committed, as before).
const HEAP: u64 = 128 << 20;
const MOST: u64 = 32 << 20;
/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;
/// Let buffers made every frame keep reusing the spare under pressure.
const SPARE_IDLE_MS: u64 = 5_000;
/// Past the budget: one sweep interval.
const OVER_BUDGET_IDLE_MS: u64 = 1_000;

/// A heap's size for [`Kind::CardTilesFixed`]. Port of the standalone
/// fixed-heap sizing of upstream (commit `15e0c686`), without the
/// PR's chunk moves. Its chunks are the ray tracing structures' single
/// tiles (`crate::rt` `BLOCK_CHUNK`, 64 KiB) and the positions' pool's
/// 1 MiB (`crate::rt` `POOL_CHUNK`), let go in no order and never moved, so
/// a heap goes back only once its last chunk does. Among the frame's
/// buffers in the card's [`HEAP`]s they kept those from emptying; in heaps
/// of 16 MiB of their own a 6 GB card still kept 13 of them with 125-145 MB
/// free after the world loaded. In 4 MiB heaps: 39 heaps holding 15-38 MB
/// free, about 90 MB back to the texture streamer, fps unchanged (#5692).
const FIXED_TILE_HEAP: u64 = 4 << 20;

/// A heap's size for [`Kind::CardGeometryTiles`]: four chunks on a card under
/// [`SMALL_CARD`], else eight.
fn geometry_heap_size(chunk: u64, small_card: bool) -> u64 {
    chunk * if small_card { 4 } else { 8 }
}

/// `BEER_GEOMETRY_TILE_HEAPS` (on): streamed geometry's chunks in heaps of
/// their own; `0` keeps them among the frame's buffers in the card's heaps.
fn geometry_heaps() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool(&ON, "BEER_GEOMETRY_TILE_HEAPS", "streamed geometry in heaps of its own")
}

/// Where a buffer's memory is and how it is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
    /// The card's memory for [`Tiles`] of chunks that never move: ray
    /// tracing's structures and positions' pool (`crate::sparse`), in heaps
    /// of [`FIXED_TILE_HEAP`] apart from the buffers a frame makes. Chosen by [`tiles`] only; callers ask for [`Kind::Card`].
    CardTilesFixed = 4,
    /// The card's memory for [`Tiles`] of streamed geometry's chunks (`crate::pieces`), in
    /// heaps of [`geometry_heap_size`] of their own: a chunk lives as long as its geometry,
    /// and among the frame's buffers it kept a whole card heap from going back. Chosen by
    /// [`tiles`] only.
    CardGeometryTiles = 5,
}

/// How many [`Kind`]s there are.
const KINDS: usize = 6;

/// A heap's size on a card with under [`SMALL_CARD`] of its own memory. A
/// heap goes back only when every piece of it is free, and the buffers a
/// frame makes come and go a few megabytes at a time: half the size lets a
/// heap empty sooner, and the spare kept empty is half as large.
const SMALL_CARD_HEAP: u64 = 64 << 20;
const SMALL_CARD: u64 = 10 << 30;

/// The heap size for a card of `dedicated` bytes of its own memory (0:
/// unknown).
fn heap_size_for(dedicated: u64) -> u64 {
    if dedicated != 0 && dedicated < SMALL_CARD { SMALL_CARD_HEAP } else { HEAP }
}

/// The card's heaps on a card under [`TINY_CARD`] (6 and 8 GB cards; 0.12, was 6 GB only), and the PC
/// heaps (upload, read-back, shared) on a small card or a PC with at most
/// [`SMALL_PC`] of memory: a heap goes back only when it is empty, so
/// smaller ones go back sooner, and their spare holds less.
const TINY_CARD_HEAP: u64 = 32 << 20;
const TINY_CARD: u64 = SMALL_CARD;
const SMALL_PC_HEAP: u64 = 64 << 20;
const SMALL_PC: u64 = 16 << 30;

/// The size of a new heap of `kind` on a card of `dedicated` bytes and a
/// PC of `ram` bytes (0: unknown), with the smaller sizes `small` asks for.
fn heap_size_by(kind: Kind, dedicated: u64, ram: u64, small: bool) -> u64 {
    let base = heap_size_for(dedicated);
    if !small {
        return base;
    }
    match kind {
        Kind::Card if dedicated != 0 && dedicated < TINY_CARD => TINY_CARD_HEAP,
        Kind::Upload | Kind::ReadBack | Kind::Shared if ram != 0 && ram <= SMALL_PC => base.min(SMALL_PC_HEAP),
        _ => base,
    }
}

/// The card's and the PC's memory for the run, at the first heap.
fn machine() -> Option<(u64, u64)> {
    static MACHINE: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    if let Some(&m) = MACHINE.get() {
        return Some(m);
    }
    // Before the host is made the default, not kept: each heap keeps its own size.
    let host = crate::host::host()?;
    Some(*MACHINE.get_or_init(|| (host.adapter_memory(), crate::host::total_physical_ram().unwrap_or(0))))
}

/// `BEER_SMALL_HEAPS=0`: the heaps of 0.10 (64 MiB on cards under 10 GB,
/// else 128 MiB, whatever the PC).
fn small_heaps() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !matches!(std::env::var("BEER_SMALL_HEAPS").ok().as_deref().map(str::trim), Some("0" | "off")))
}

/// The heaps' size for the run, by the adapter's memory at the first heap.
#[cfg(test)]
fn heap_size() -> u64 {
    machine().map_or(HEAP, |(dedicated, _)| heap_size_for(dedicated))
}

/// The size of a new heap of `kind`: [`FIXED_TILE_HEAP`] for tiles that
/// never move, else [`heap_size_by`] (smaller on small cards and PCs).
fn heap_size_of(kind: Kind) -> u64 {
    match kind {
        Kind::CardTilesFixed => FIXED_TILE_HEAP,
        Kind::CardGeometryTiles => {
            geometry_heap_size(
                crate::pieces::chunk(),
                machine().is_some_and(|(dedicated, _)| dedicated != 0 && dedicated < SMALL_CARD),
            )
        }
        _ => machine().map_or(HEAP, |(dedicated, ram)| heap_size_by(kind, dedicated, ram, small_heaps())),
    }
}

/// The largest buffer cut from a heap of `kind`: [`MOST`], or half a heap
/// where heaps are smaller than two of it (so one buffer never takes a
/// whole heap).
fn most_of(kind: Kind) -> u64 {
    MOST.min(heap_size_of(kind) / 2)
}

impl Kind {
    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        if self.on_card() { crate::hostmem::Place::Card } else { crate::hostmem::Place::Pc }
    }

    /// Whether its heaps are in the card's own memory.
    fn on_card(self) -> bool {
        matches!(self, Kind::Card | Kind::CardTilesFixed | Kind::CardGeometryTiles)
    }
}

struct Heap {
    heap: ID3D12Heap,
    /// Its size ([`heap_size_of`] its kind).
    size: u64,
    /// Free pieces: offset to length, none touching another.
    free: BTreeMap<u64, u64>,
    /// Their bytes.
    free_bytes: u64,
    /// When a DEFAULT or upload heap became completely free, cleared on reuse.
    empty_since: Option<u64>,
}

impl Heap {
    fn empty(&self) -> bool {
        self.free_bytes == self.size
    }
}

#[derive(Default)]
struct Pool {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap>>,
    growth: Growth,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
enum Growth {
    #[default]
    Ready,
    RetryAfter(u64),
    Unsupported,
}

impl Growth {
    fn allowed(self, now: u64) -> bool {
        match self {
            Self::Ready => true,
            Self::RetryAfter(deadline) => now >= deadline,
            Self::Unsupported => false,
        }
    }

    fn failed(self, error: Option<HRESULT>, now: u64) -> Self {
        if self != Self::Unsupported && error == Some(HRESULT(crate::object::E_OUTOFMEMORY)) {
            Self::RetryAfter(now.saturating_add(1_000))
        } else {
            Self::Unsupported
        }
    }
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Pool {}

static POOLS: [Mutex<Pool>; KINDS] = [const { Mutex::new(Pool { heaps: Vec::new(), growth: Growth::Ready }) }; KINDS];

/// Buffers placed, buffers given back, pieces lost (a buffer that took no
/// private data), heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn pool_of(kind: Kind) -> std::sync::MutexGuard<'static, Pool> {
    POOLS[kind as usize].lock().unwrap_or_else(|e| e.into_inner())
}

// Adapted from iPixzl/beer's upload burst handling. Keep BEER's
// five independent heap kinds, variable sizes and card pressure policy.
static GROWTH: [Mutex<()>; KINDS] = [const { Mutex::new(()) }; KINDS];
const UPLOAD_LIMIT: usize = 8;
const UPLOAD_IDLE_MS: u64 = 10_000;
static PRESSURE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn needs_room(pool: &Pool) -> bool {
    pool.growth == Growth::Ready && !PRESSURE.load(Ordering::Relaxed)
        && pool.heaps.iter().flatten().flat_map(|h| h.free.values()).map(|n| n / MOST).sum::<u64>() < 2
}

fn request_growth(device: &ID3D12Device) {
    use std::sync::{OnceLock, mpsc};
    static WORKER: OnceLock<Option<mpsc::SyncSender<()>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        let device = device.clone();
        let work = move || {
            while rx.recv().is_ok() {
                let _growth = GROWTH[Kind::Upload as usize].lock().unwrap_or_else(|e| e.into_inner());
                let needed = needs_room(&pool_of(Kind::Upload));
                if needed {
                    let _ = grow(&device, Kind::Upload, 0);
                }
            }
        };
        std::thread::Builder::new().name("beer-upload-heaps".into()).spawn(work).ok().map(|_| tx)
    });
    if let Some(tx) = worker {
        let _ = tx.try_send(());
    }
}

fn trim_upload(empty: usize, since: Option<u64>, now: u64, pressure: bool) -> bool {
    pressure || (empty > 2 && since.is_some_and(|t| now.saturating_sub(t) >= UPLOAD_IDLE_MS))
}

/// Trim one cold spare per tick, or all empty uploads under memory pressure.
/// Freeing a heap can enter the driver, so release after unlocking the table.
pub(crate) fn second() {
    if !crate::perf_flags::upload_heap_retain() && !crate::perf_flags::heap_grow_one() {
        return;
    }
    let pressure = crate::host::host().and_then(|h| h.video_memory())
        .is_some_and(|[_, _, budget, used]| budget > 0 && used > budget / 4 * 3);
    PRESSURE.store(pressure, Ordering::Relaxed);
    if !crate::perf_flags::upload_heap_retain() {
        return;
    }
    let now = crate::host::now_ms();
    let mut retired = Vec::new();
    {
        let mut pool = pool_of(Kind::Upload);
        let empty = pool.heaps.iter().flatten().filter(|h| h.empty()).count();
        for slot in &mut pool.heaps {
            if slot.as_ref().is_some_and(|h| h.empty() && trim_upload(empty, h.empty_since, now, pressure)) {
                retired.extend(slot.take());
                if !pressure {
                    break;
                }
            }
        }
    }
    if !retired.is_empty() {
        retire_uploads(retired);
    }
}

/// Releasing a 128 MiB heap may block in the driver. Keep the sweep off the
/// presentation thread, with a bounded backlog and a synchronous fallback.
fn retire_uploads(heaps: Vec<Heap>) {
    use std::sync::{OnceLock, mpsc};
    static REAPER: OnceLock<Option<mpsc::SyncSender<Vec<Heap>>>> = OnceLock::new();
    let release_all = |batch: Vec<Heap>| {
        for heap in batch {
            release(Kind::Upload, Some(heap));
        }
    };
    let worker = REAPER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new().name("beer-upload-release".into())
            .spawn(move || rx.into_iter().for_each(release_all)).ok().map(|_| tx)
    });
    match worker {
        Some(tx) => match tx.try_send(heaps) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(batch) | mpsc::TrySendError::Disconnected(batch)) => release_all(batch),
        },
        None => release_all(heaps),
    }
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the table only: the heap is made outside the pool lock, so
/// that a creation (a driver call of 128 MiB) never holds up the buffers the
/// host gives back ([`put_back`]) or another take that finds room. The made
/// heap is then installed under the lock, in a free number looked for again
/// (one may have been released meanwhile), with its first piece cut from it.
/// A heap is in `POOLS` only once installed, so nothing cuts from it or
/// releases it before. Only misses serialize, and only within the same kind.
#[track_caller]
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let one = crate::perf_flags::heap_grow_one();
    let mut growth = None;
    loop {
        let mut pool = pool_of(kind);
        let fullest = pool
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (&at, &n) = h.free.iter().find(|&(_, &n)| n >= len)?;
                Some((h.free_bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = pool.heaps[i].as_mut()
        {
            h.free.remove(&at);
            if n > len {
                h.free.insert(at + len, n - len);
            }
            h.free_bytes -= len;
            h.empty_since = None;
            let result = (h.heap.clone(), i, at);
            let ahead = one && kind == Kind::Upload && len >= MOST / 2 && needs_room(&pool);
            drop(pool);
            if ahead {
                request_growth(device);
            }
            return Some(result);
        }
        if pool.growth != Growth::Ready && !pool.growth.allowed(crate::host::now_ms()) {
            return None;
        }
        if !one || growth.is_some() {
            break;
        }
        // Recheck after waiting. Another allocator may have installed a
        // heap or the GPU may have finished using a piece in the meantime.
        drop(pool);
        growth = Some(GROWTH[kind as usize].lock().unwrap_or_else(|e| e.into_inner()));
    }
    let made = grow(device, kind, len)?;
    drop(growth);
    if one && kind == Kind::Upload && len >= MOST / 2 && heap_size_of(kind) - len < 2 * MOST {
        request_growth(device);
    }
    Some(made)
}

// A zero reservation installs a whole spare. Failure to make a speculative
// heap must never blacklist normal allocations.
fn grow(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64)> {
    let size = heap_size_of(kind);
    // A piece larger than the heap must not underflow the free bytes.
    let free_bytes = size.checked_sub(len)?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: size,
        Properties: match kind {
            Kind::Card | Kind::CardTilesFixed | Kind::CardGeometryTiles => {
                D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
            }
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { device.CreateHeap(&desc, &mut heap) };
    let error = made.as_ref().err().map(|e| e.code());
    let Some(heap) = made.ok().and(heap) else {
        if len == 0 {
            return None;
        }
        let mut pool = pool_of(kind);
        let previous = pool.growth;
        pool.growth = previous.failed(error, crate::host::now_ms());
        let state = pool.growth;
        drop(pool);
        if previous == Growth::Ready || (previous != state && state == Growth::Unsupported) {
            tracing::warn!(kind = kind as usize, ?error, ?state, "heap growth failed, falling back to committed buffers");
        }
        return None;
    };
    crate::made::at("heap of placed buffers", size);
    crate::hostmem::heap_of_pieces(kind.place(), size);
    crate::host::name(&heap, || "a heap of placed buffers".into());
    if kind == Kind::Card {
        crate::poolheap::keep_on_card(device, &heap);
    }
    let mut free = BTreeMap::new();
    if free_bytes > 0 {
        free.insert(len, free_bytes);
    }
    let made = Heap { heap: heap.clone(), size, free, free_bytes, empty_since: (len == 0).then(crate::host::now_ms) };
    let mut pool = pool_of(kind);
    if len != 0 && matches!(pool.growth, Growth::RetryAfter(_)) {
        pool.growth = Growth::Ready;
    }
    let number = match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            pool.heaps[i] = Some(made);
            i
        }
        None => {
            pool.heaps.push(Some(made));
            pool.heaps.len() - 1
        }
    };
    Some((heap, number, 0))
}

/// Gives a placed buffer's piece back ([`put_back`]), counted.
fn give(kind: Kind, heap: usize, at: u64, len: u64) {
    put_back(kind, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's spare (module comment,
/// "Heaps go back").
fn put_back(kind: Kind, heap: usize, mut at: u64, mut len: u64) {
    let retain = kind == Kind::Upload && crate::perf_flags::upload_heap_retain();
    let released = {
        let mut pool = pool_of(kind);
        let Some(Some(h)) = pool.heaps.get_mut(heap) else { return };
        h.free_bytes += len;
        if let Some((&before, &n)) = h.free.range(..at).next_back()
            && before + n == at
        {
            h.free.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = h.free.get(&(at + len)) {
            h.free.remove(&(at + len));
            len += n;
        }
        h.free.insert(at, len);
        if !h.empty() {
            return;
        }
        if kind.on_card() || retain {
            h.empty_since = Some(crate::host::now_ms());
        }
        if retain && pool.heaps.iter().flatten().filter(|h| h.empty()).count() <= UPLOAD_LIMIT {
            return;
        }
        if pool.heaps.iter().enumerate().any(|(i, h)| i != heap && h.as_ref().is_some_and(Heap::empty)) {
            pool.heaps[heap].take()
        } else {
            None
        }
    };
    // Dropped outside the lock: the host's release of the heap.
    release(kind, released);
}

fn release(kind: Kind, released: Option<Heap>) {
    if let Some(h) = released {
        crate::hostmem::heap_of_pieces_gone(kind.place(), h.size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        drop(h);
    }
}

/// How long an empty card heap waits before it is let go: a second past the
/// budget on any card; [`SPARE_IDLE_MS`] at the target on a tight-budget
/// card; never otherwise.
fn card_spare_idle_ms(used: u64, target: u64, budget: u64, tight: bool) -> Option<u64> {
    if budget != 0 && used > budget {
        Some(OVER_BUDGET_IDLE_MS)
    } else if tight && budget != 0 && used >= target {
        Some(SPARE_IDLE_MS)
    } else {
        None
    }
}

fn spare_idle(empty_since: Option<u64>, now: u64, idle_ms: u64) -> bool {
    empty_since.is_some_and(|since| now.saturating_sub(since) >= idle_ms)
}

/// Releases cold, fully empty DEFAULT heaps under local memory pressure.
/// The pool lock covers the age check and removal, so a racing allocation
/// either gets the heap and clears its age or searches for another one.
pub(crate) fn trim_idle_card_spare() {
    let Some(f) = crate::cardmem::figures() else { return };
    let Some(idle_ms) = card_spare_idle_ms(f.used, f.target(), f.budget, crate::cardmem::tight_budget()) else {
        return;
    };
    let now = crate::host::now_ms();
    let mut remaining = f.used.saturating_sub(f.target());
    for kind in [Kind::Card, Kind::CardGeometryTiles, Kind::CardTilesFixed] {
        // Below the budget only the general-purpose pool trims its spare.
        if kind != Kind::Card && (f.used <= f.budget || remaining == 0) {
            break;
        }
        let released = {
            pool_of(kind)
                .heaps
                .iter_mut()
                .find(|slot| {
                    slot.as_ref().is_some_and(|heap| heap.empty() && spare_idle(heap.empty_since, now, idle_ms))
                })
                .and_then(Option::take)
        };
        if let Some(heap) = &released {
            remaining = remaining.saturating_sub(heap.size);
        }
        release(kind, released);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_locks_on_its_own() {
        let kinds = [Kind::Card, Kind::Upload, Kind::ReadBack, Kind::Shared, Kind::CardTilesFixed, Kind::CardGeometryTiles];
        assert_eq!(kinds.len(), KINDS);
        // Every kind's lock held at once (one lock for all would never
        // give the second).
        let guards: Vec<_> = kinds.iter().map(|&kind| pool_of(kind)).collect();
        assert_eq!(guards.len(), KINDS);
    }

    #[test]
    fn an_empty_card_heap_goes_sooner_past_the_budget_on_any_card() {
        let (budget, target) = (8_000, 7_750);
        // Under the target: kept on every card.
        assert_eq!(card_spare_idle_ms(7_000, target, budget, true), None);
        assert_eq!(card_spare_idle_ms(7_000, target, budget, false), None);
        // At the target: only a tight-budget card lets it go, after five seconds.
        assert_eq!(card_spare_idle_ms(7_800, target, budget, true), Some(SPARE_IDLE_MS));
        assert_eq!(card_spare_idle_ms(7_800, target, budget, false), None);
        // Past the budget: every card, after one second.
        assert_eq!(card_spare_idle_ms(8_100, target, budget, false), Some(OVER_BUDGET_IDLE_MS));
        // No budget known: kept.
        assert_eq!(card_spare_idle_ms(8_100, 0, 0, true), None);
        assert!(spare_idle(Some(100), 1_100, OVER_BUDGET_IDLE_MS));
        assert!(!spare_idle(Some(100), 1_099, OVER_BUDGET_IDLE_MS));
    }

    #[test]
    fn transient_memory_pressure_does_not_disable_a_pool_for_the_session() {
        let oom = Some(HRESULT(crate::object::E_OUTOFMEMORY));
        let cooling = Growth::Ready.failed(oom, 100);
        assert!(!cooling.allowed(1099));
        assert!(cooling.allowed(1100));
        let unsupported = cooling.failed(None, 1100);
        assert!(!unsupported.allowed(u64::MAX));
        assert_eq!(unsupported.failed(oom, 1200), Growth::Unsupported);
    }

    #[test]
    fn upload_bursts_hold_spares_only_while_useful() {
        assert!(!trim_upload(3, Some(20), UPLOAD_IDLE_MS + 19, false));
        assert!(trim_upload(3, Some(20), UPLOAD_IDLE_MS + 20, false));
        assert!(!trim_upload(2, Some(20), UPLOAD_IDLE_MS + 20, false));
        assert!(trim_upload(1, Some(20), 20, true));
    }

    #[test]
    fn trim_requires_a_continuously_empty_spare() {
        assert!(!spare_idle(None, 20_000, SPARE_IDLE_MS));
        assert!(!spare_idle(Some(1_000), 999, SPARE_IDLE_MS));
        assert!(!spare_idle(Some(1_000), 1_000 + SPARE_IDLE_MS - 1, SPARE_IDLE_MS));
        assert!(spare_idle(Some(1_000), 1_000 + SPARE_IDLE_MS, SPARE_IDLE_MS));
        assert!(!spare_idle(Some(6_001), 6_001, SPARE_IDLE_MS));
    }

    #[test]
    fn fixed_chunks_have_small_card_heaps_of_their_own() {
        assert!(Kind::CardTilesFixed.on_card() && Kind::Card.on_card());
        assert!(!Kind::Upload.on_card() && !Kind::ReadBack.on_card() && !Kind::Shared.on_card());
        assert!(matches!(Kind::CardTilesFixed.place(), crate::hostmem::Place::Card));
        assert_eq!(Kind::CardGeometryTiles as usize, KINDS - 1);
        assert_eq!(heap_size_of(Kind::CardTilesFixed), FIXED_TILE_HEAP);
        assert_eq!(heap_size_of(Kind::Card), heap_size());
        // (HEAP on a large card, SMALL_CARD_HEAP under 10 GiB.)
        assert!(heap_size() == HEAP || heap_size() == SMALL_CARD_HEAP);
        // The fixed chunks (a structure's 64 KiB tile, the positions' pool's 1 MiB) fit,
        // several of the largest to a heap.
        assert!(FIXED_TILE_HEAP < HEAP && FIXED_TILE_HEAP.is_multiple_of(STEP));
        assert!(FIXED_TILE_HEAP >= 4 * (1 << 20));
        assert_eq!(fixed_kind(Kind::Card, crate::hostmem::Pool::RayTracing, 1 << 20), Kind::CardTilesFixed);
        assert_eq!(fixed_kind(Kind::Card, crate::hostmem::Pool::RayTracing, 64 << 10), Kind::CardTilesFixed);
        // Anything larger than a fixed heap keeps the card's buffer heaps.
        assert_eq!(fixed_kind(Kind::Card, crate::hostmem::Pool::RayTracing, 8 << 20), Kind::Card);
        assert_eq!(fixed_kind(Kind::Upload, crate::hostmem::Pool::RayTracing, 1 << 20), Kind::Upload);
    }

    #[test]
    fn streamed_geometry_chunks_have_card_heaps_of_their_own() {
        use crate::hostmem::Pool::{Copies, Geometry};
        for chunk in [1 << 20, 2 << 20, 4 << 20] {
            let kind = fixed_kind_with(Kind::Card, Geometry, chunk, Some(chunk));
            assert_eq!(kind, Kind::CardGeometryTiles);
            assert!(kind.on_card() && matches!(kind.place(), crate::hostmem::Place::Card));
            assert_eq!(geometry_heap_size(chunk, true), 4 * chunk);
            assert_eq!(geometry_heap_size(chunk, false), 8 * chunk);
            assert!(chunk <= MOST.min(geometry_heap_size(chunk, true) / 2));
            assert_eq!(fixed_kind_with(Kind::Card, Geometry, chunk, None), Kind::Card);
            for len in [chunk - STEP, chunk + STEP] {
                assert_eq!(fixed_kind_with(Kind::Card, Geometry, len, Some(chunk)), Kind::Card);
            }
            assert_eq!(fixed_kind_with(Kind::Card, Copies, chunk, Some(chunk)), Kind::Card);
            assert_eq!(fixed_kind_with(Kind::Upload, Geometry, chunk, Some(chunk)), Kind::Upload);
        }
    }

    #[test]
    fn small_cards_get_smaller_buffer_heaps_that_still_hold_the_largest_buffer() {
        assert_eq!(heap_size_for(6 << 30), SMALL_CARD_HEAP);
        assert_eq!(heap_size_for(12 << 30), HEAP);
        assert_eq!(heap_size_for(0), HEAP);
        assert!(SMALL_CARD_HEAP >= 2 * MOST);
        assert_eq!(SMALL_CARD_HEAP % STEP, 0);
    }

    #[test]
    fn six_gb_cards_and_16_gb_pcs_get_smaller_heaps() {
        const GB: u64 = 1 << 30;
        // A 6 GB card: 32 MiB card heaps; its PC heaps stay at the small card's 64.
        assert_eq!(heap_size_by(Kind::Card, 6 * GB, 32 * GB, true), TINY_CARD_HEAP);
        assert_eq!(heap_size_by(Kind::Upload, 6 * GB, 32 * GB, true), SMALL_CARD_HEAP);
        // An 8 GB card too (0.12); its PC heaps stay at the small card's 64.
        assert_eq!(heap_size_by(Kind::Card, 8 * GB, 32 * GB, true), TINY_CARD_HEAP);
        assert_eq!(heap_size_by(Kind::Upload, 8 * GB, 32 * GB, true), SMALL_CARD_HEAP);
        // A 10 GB card and up: as before.
        assert_eq!(heap_size_by(Kind::Card, 10 * GB, 32 * GB, true), HEAP);
        // A 12 GB card on a 16 GB PC: PC heaps 64 MiB, card heaps 128.
        assert_eq!(heap_size_by(Kind::Upload, 12 * GB, 16 * GB, true), SMALL_PC_HEAP);
        assert_eq!(heap_size_by(Kind::ReadBack, 12 * GB, 16 * GB, true), SMALL_PC_HEAP);
        assert_eq!(heap_size_by(Kind::Card, 12 * GB, 16 * GB, true), HEAP);
        // 32 GB of PC memory, or the switch off: as before.
        assert_eq!(heap_size_by(Kind::Upload, 12 * GB, 32 * GB, true), HEAP);
        assert_eq!(heap_size_by(Kind::Card, 6 * GB, 16 * GB, false), SMALL_CARD_HEAP);
        assert_eq!(heap_size_by(Kind::Upload, 12 * GB, 16 * GB, false), HEAP);
        // Unknown figures: the default.
        assert_eq!(heap_size_by(Kind::Card, 0, 0, true), HEAP);
        assert_eq!(TINY_CARD_HEAP % STEP, 0);
    }
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            give(piece.kind, piece.heap, piece.at, piece.len);
        }
        left
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`; `None` where it is too large for one
/// or no heap can be made (the caller makes a committed one, as before).
/// Its bytes are not zeroed.
#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    let len = size.max(1).next_multiple_of(STEP);
    if len > most_of(kind) {
        return None;
    }
    let (heap, number, at) = take(device, kind, len)?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(kind, number, at, len);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        heap: number,
        at,
        len,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // SAFETY: a plain call on a live buffer; the host takes a reference of
    // its own, and releases it when it destroys the buffer.
    if unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_err() {
        // The piece is given back when `unknown` goes, right here: keep it
        // out of the heap instead, so that nothing else is placed in it
        // while this buffer lives.
        std::mem::forget(unknown);
        COUNT[2].fetch_add(1, Ordering::Relaxed);
    }
    // Counted while taken; a lost piece stays counted, as it stays taken.
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    Some(buffer)
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > MOST {
        return None;
    }
    let kind = fixed_kind(kind, pool, len);
    if len > most_of(kind) {
        return None;
    }
    let (heap, number, at) = take(device, kind, len)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, pool })
}

/// The kind a chunk of `len` bytes for `pool` asked of `kind` is taken from: the card's
/// chunks of ray tracing (the structures' and positions' pool's, `crate::sparse`, which never
/// move) go to heaps of their own of [`FIXED_TILE_HEAP`] (upstream, `15e0c686`); streamed
/// geometry's chunks to heaps of their own ([`Kind::CardGeometryTiles`]); the rest as asked.
fn fixed_kind(kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Kind {
    let geometry_chunk = (kind == Kind::Card && matches!(pool, crate::hostmem::Pool::Geometry) && geometry_heaps())
        .then(crate::pieces::chunk);
    fixed_kind_with(kind, pool, len, geometry_chunk)
}

fn fixed_kind_with(kind: Kind, pool: crate::hostmem::Pool, len: u64, geometry_chunk: Option<u64>) -> Kind {
    match kind {
        Kind::Card if matches!(pool, crate::hostmem::Pool::RayTracing) && len <= FIXED_TILE_HEAP => {
            Kind::CardTilesFixed
        }
        Kind::Card if matches!(pool, crate::hostmem::Pool::Geometry) && geometry_chunk == Some(len) => {
            Kind::CardGeometryTiles
        }
        kind => kind,
    }
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    let heaps = POOLS
        .iter()
        .map(|p| p.lock().unwrap_or_else(|e| e.into_inner()).heaps.iter().flatten().count() as u64)
        .sum();
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}
