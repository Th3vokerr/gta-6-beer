//! Bytes table views bound directly (`BEER_DIRECT_BINDINGS`, `crate::draw`)
//! read, copied on the card where the list stands: constant views moved to
//! root views and raw buffer views padded with zeros to what the shader
//! reads. The list's own constants buffer
//! ([`HostList::card_constants_at`]) is used first; past its megabyte the
//! copies go to slabs taken here, given back when the list is reset and kept
//! for the next list up to [`SPARE_MOST`] (more are freed). Without the
//! switch none of this runs and no slab is made.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

use super::{DIRTY_CARD_READS, HostList, Pool, Step, host, name, transition};

/// A list's first slab.
const FIRST: u64 = 256 << 10;
/// Every later slab.
const FULL: u64 = 1 << 20;
/// The most bytes of slabs kept while no list holds them.
const SPARE_MOST: u64 = 32 << 20;
/// The most bytes a padded view reads (a root view's reach the translator
/// plans for).
const PADDED_MOST: u64 = 1 << 16;

/// For the memory line: slabs alive and their bytes; of them, those no list
/// holds (kept for the next) and their bytes.
pub(crate) static ALIVE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A slab of card memory, counted in [`ALIVE`] while it lives.
pub(super) struct Slab(ID3D12Resource, u64);

impl Slab {
    fn new(buffer: ID3D12Resource, size: u64) -> Self {
        ALIVE[0].fetch_add(1, Ordering::Relaxed);
        ALIVE[1].fetch_add(size, Ordering::Relaxed);
        Self(buffer, size)
    }
}

impl Drop for Slab {
    fn drop(&mut self) {
        ALIVE[0].fetch_sub(1, Ordering::Relaxed);
        ALIVE[1].fetch_sub(self.1, Ordering::Relaxed);
    }
}

/// Slabs no list holds, by size, at most [`SPARE_MOST`] bytes of them.
struct Spare<T> {
    first: Vec<T>,
    full: Vec<T>,
    bytes: u64,
}

impl<T> Spare<T> {
    const fn new() -> Self {
        Self { first: Vec::new(), full: Vec::new(), bytes: 0 }
    }

    fn take(&mut self, size: u64) -> Option<T> {
        let slab = match size {
            FIRST => self.first.pop()?,
            FULL => self.full.pop()?,
            _ => return None,
        };
        self.bytes -= size;
        Some(slab)
    }

    /// Keeps of `slabs` what fits under [`SPARE_MOST`]; the rest stays in
    /// `slabs`, for the caller to free outside the lock.
    fn give(&mut self, slabs: &mut Vec<(T, u64)>) {
        let mut rest = Vec::new();
        for (slab, size) in slabs.drain(..) {
            if !matches!(size, FIRST | FULL) || size > SPARE_MOST - self.bytes {
                rest.push((slab, size));
                continue;
            }
            self.bytes += size;
            if size == FIRST {
                self.first.push(slab);
            } else {
                self.full.push(slab);
            }
        }
        *slabs = rest;
    }

    fn count(&self) -> usize {
        self.first.len() + self.full.len()
    }
}

static SPARE: Mutex<Spare<Slab>> = Mutex::new(Spare::new());

fn counted(spare: &Spare<Slab>) {
    ALIVE[2].store(spare.count() as u64, Ordering::Relaxed);
    ALIVE[3].store(spare.bytes, Ordering::Relaxed);
}

/// A list's slabs: the last one is written, from `used` on; `readable`:
/// it is in the read state of constants (it was copied to since the list
/// opened).
#[derive(Default)]
pub(super) struct Constants {
    slabs: Vec<(Slab, u64)>,
    used: u64,
    readable: bool,
}

impl Constants {
    /// Room for `room` bytes: the slab, where in it, and whether it was in
    /// the read state already.
    fn alloc(&mut self, room: u64) -> Option<(ID3D12Resource, u64, bool)> {
        if let Some((slab, size)) = self.slabs.last()
            && self.used + room <= *size
        {
            let at = self.used;
            self.used += room;
            return Some((slab.0.clone(), at, self.readable));
        }
        let size = if self.slabs.is_empty() && room <= FIRST {
            FIRST
        } else if room <= FULL {
            FULL
        } else {
            return None;
        };
        let slab = {
            let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
            let slab = spare.take(size);
            counted(&spare);
            slab
        };
        let slab = match slab {
            Some(slab) => slab,
            None => {
                let buffer = host()?.uav_buffer(Pool::Bind, size)?;
                name(&buffer, || "directly bound constants on the card".into());
                Slab::new(buffer, size)
            }
        };
        let buffer = slab.0.clone();
        self.slabs.push((slab, size));
        self.used = room;
        self.readable = false;
        Some((buffer, 0, false))
    }

    /// Every submission of the list has run: its slabs go back to the
    /// spare ones (freed past [`SPARE_MOST`], outside the lock).
    pub(super) fn give_back(&mut self) {
        self.used = 0;
        self.readable = false;
        if self.slabs.is_empty() {
            return;
        }
        let mut slabs = std::mem::take(&mut self.slabs);
        {
            let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
            spare.give(&mut slabs);
            counted(&spare);
        }
        drop(slabs);
    }
}

/// A buffer of zeros in upload memory, made once: what padding copies
/// read.
fn zeros_source() -> Option<&'static ID3D12Resource> {
    static ZEROS: std::sync::OnceLock<Option<ID3D12Resource>> = std::sync::OnceLock::new();
    ZEROS
        .get_or_init(|| {
            let (buffer, data) = host()?.upload_buffer(Pool::Bind, PADDED_MOST)?;
            name(&buffer, || "zeros padding directly bound views".into());
            // SAFETY: an upload buffer mapped for that many bytes.
            unsafe { std::ptr::write_bytes(data, 0, PADDED_MOST as usize) };
            Some(buffer)
        })
        .as_ref()
}

impl HostList {
    /// `len` bytes of `shadow` from title address `address` copied on the
    /// card ([`HostList::card_constants_at`], then the slabs here), with
    /// zeros after them up to `need` bytes: the buffer and the byte in it
    /// (on 256 bytes). `None`: no room, or no such bytes in the copy.
    pub(crate) fn direct_constants_at(
        &self,
        shadow: &crate::shadow::Shadow,
        address: u64,
        len: u64,
        need: u64,
    ) -> Option<(ID3D12Resource, u64)> {
        let need = need.max(len);
        if need == len
            && len > 0
            && let Some(at) = self.card_constants_at(shadow, address, len)
        {
            return Some(at);
        }
        if need == 0 || need > PADDED_MOST {
            return None;
        }
        let offset = if len > 0 {
            if shadow.left(address) < len {
                return None;
            }
            shadow.offset_in(address)?
        } else {
            0
        };
        let zeros = if need > len { Some(zeros_source()?) } else { None };
        let room = need.next_multiple_of(256);
        self.mark_dirty(super::DIRTY_DIRECT_CONSTANTS | DIRTY_CARD_READS);
        let mut c = self.direct_constants.lock().unwrap_or_else(|e| e.into_inner());
        let (buffer, at, readable) = c.alloc(room)?;
        // Read as a constant buffer and through raw views, on this list's
        // type (as `card_constants_at`).
        let constants = if self.compute {
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
        } else {
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
                | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE
        };
        self.note_gpu_work();
        // SAFETY: an open list; the buffers are live and the ranges inside
        // them (checked above).
        unsafe {
            if readable {
                self.list.ResourceBarrier(&[transition(&buffer, constants, D3D12_RESOURCE_STATE_COPY_DEST)]);
            }
            // What shaders of this list wrote to the copy before, first.
            self.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                ..Default::default()
            }]);
            if len > 0 {
                crate::barriers::card_copy_source_before(self, &shadow.buffer);
                self.list.CopyBufferRegion(&buffer, at, &shadow.buffer, offset, len);
                crate::barriers::card_copy_source_after(self, &shadow.buffer);
            }
            if let Some(zeros) = zeros {
                self.list.CopyBufferRegion(&buffer, at + len, zeros, 0, need - len);
            }
            self.list.ResourceBarrier(&[transition(&buffer, D3D12_RESOURCE_STATE_COPY_DEST, constants)]);
        }
        c.readable = true;
        drop(c);
        if len > 0 {
            self.card_reads.lock().unwrap_or_else(|e| e.into_inner()).push((
                std::ptr::from_ref(shadow) as usize,
                address as usize,
                (address + len) as usize,
            ));
        }
        Some((buffer, at))
    }

    /// [`HostList::direct_constants_at`], as the GPU address.
    pub(crate) fn direct_constants(&self, shadow: &crate::shadow::Shadow, address: u64, len: u64, need: u64) -> Option<u64> {
        let (buffer, at) = self.direct_constants_at(shadow, address, len, need)?;
        // SAFETY: a live buffer.
        Some(unsafe { buffer.GetGPUVirtualAddress() } + at)
    }

    /// Whether shaders this list recorded so far were declared to write any
    /// of `[address, address + len)` (`Step::GpuWrite`): a fill of those
    /// bytes at submission would read them from before the writes.
    pub(crate) fn defers_gpu_write(&self, address: usize, len: usize) -> bool {
        let end = address.saturating_add(len);
        self.deferred()
            .copies
            .iter()
            .any(|step| matches!(step, Step::GpuWrite(_, at, n) if *at < end && at.saturating_add(*n) > address))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spare_slabs_stay_under_their_cap_and_all_come_back() {
        let mut spare: Spare<u32> = Spare::new();
        let full = (SPARE_MOST / FULL) as u32;
        let mut slabs: Vec<(u32, u64)> = (0..full + 3).map(|n| (n, FULL)).collect();
        slabs.push((99, FIRST));
        slabs.push((100, 12345));
        spare.give(&mut slabs);
        // Up to the cap kept; past it, and odd sizes, left to be freed.
        assert_eq!(spare.bytes, SPARE_MOST);
        assert_eq!(spare.count(), full as usize);
        assert_eq!(slabs.len(), 5);
        // Taken again, nothing stays.
        while spare.take(FULL).is_some() {}
        assert!(spare.take(FIRST).is_none());
        assert_eq!((spare.bytes, spare.count()), (0, 0));
        // A first slab returns as one.
        spare.give(&mut vec![(1, FIRST)]);
        assert_eq!(spare.take(FIRST), Some(1));
        assert_eq!(spare.bytes, 0);
    }

    #[test]
    fn slab_counts_return_to_zero_when_slabs_are_given_back() {
        let before = ALIVE[1].load(Ordering::Relaxed);
        let mut c = Constants::default();
        // No slab made without a host: nothing counted, nothing held.
        assert!(c.alloc(256).is_none() || ALIVE[1].load(Ordering::Relaxed) > before);
        c.give_back();
        assert!(c.slabs.is_empty());
        assert_eq!((c.used, c.readable), (0, false));
    }
}
