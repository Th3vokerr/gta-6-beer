//! Views of the title's tables a shader binds directly
//! (`BEER_DIRECT_BINDINGS`; `beer_shader::emit::Promoted`): constant views
//! as root constant views, raw buffer views as root views, other views
//! each with a one-view table of their own or several behind one table,
//! sampler tables in the bound sampler heap. The stage's lists
//! (`Stage::promoted_cbvs` and the rest, `crate::pipeline::host`) say what
//! each root parameter takes; a bind with the switch off never comes here
//! (`Stage::promoted` is false for every stage).
//!
//! What is made for one list is kept for that list only, in [`Promoted`]:
//! copies of constants while nothing could have changed them, the slots
//! views were made at while the records and the copies they view stand.
//! It is emptied when the list's slots are given back, and each of its maps
//! is emptied whenever it reaches [`CACHE_MOST`] entries.

use super::*;

/// The most entries each of [`Promoted`]'s maps keeps.
const CACHE_MOST: usize = 4096;
/// The slots a bundle's run is cut from, taken this many at once.
const RUN_AT_ONCE: u32 = 64;
/// The most bytes a root view is padded to.
const ROOT_READ_MOST: u32 = 1 << 16;

/// Upload memory a bind needs could not be had: the draw is dropped.
#[derive(Debug)]
pub(super) struct UploadUnavailable;

/// A look-up's answer: something, nothing (the view reads zeros), or no
/// upload memory.
type Lookup<T> = Result<Option<T>, UploadUnavailable>;

/// How a view's memory was made readable for a list, and when that was.
#[derive(Clone, Copy)]
struct Ready {
    steady: Option<Steady>,
    refresh: u64,
    textures: u64,
    opened: u64,
}

/// A table view's entry, read at a bind.
enum Entry {
    /// A view of a staged record: its index and generation.
    View(u32, u32, View),
    /// A raw buffer view of the fed heap's bytes.
    Fed(u64, u32),
    /// A constant view's bytes, read as a raw buffer.
    Constant(u64, u32),
    /// Nothing the shader can read as its shape: a null view.
    Null,
}

/// What [`State`] keeps for direct bindings while a list records.
#[derive(Default)]
pub(super) struct Promoted {
    /// The raw view shifts of the stage being bound
    /// (`beer_shader::emit::USER_PROMOTED_SRV_SHIFTS`).
    pub(super) shifts: u32,
    /// The host list all of it is for (`HostList::id`, new at every reset).
    list: u64,
    /// The list, its refreshes, its writes and the copies' changes the
    /// copies of constants stand for.
    snapshots_key: (u64, u64, u64, u64),
    /// Root constant views by title address and size.
    cbvs: crate::host::FastMap<(u64, u32), u64>,
    /// Root views by record (index, generation) and the bytes read: the
    /// address and its bias.
    srvs: crate::host::FastMap<(u32, u32, u32), (u64, u32)>,
    /// The list and the copies' changes the slots made stand for.
    views_key: (u64, u64, u64),
    /// Slots made by heap, record, generation and shape: the slot and its
    /// bias.
    views: crate::host::FastMap<(usize, u32, u32, u8), (u32, u32)>,
    /// Slots of the fed heap's bytes by heap, address and length.
    fed: crate::host::FastMap<(usize, u64, u32), (u32, u32)>,
    /// Null views by heap and shape.
    nulls: crate::host::FastMap<(usize, u8), u32>,
    /// Bundles by heap, kind and their views' records: the first slot and
    /// the shift bits of its raw views.
    bundles: crate::host::FastMap<Vec<u64>, (u32, u32)>,
    /// How each record's view was made readable, by record and whether
    /// for writes.
    ready: crate::host::FastMap<(u32, u32, bool), Ready>,
    /// The slots bundles are cut from.
    run: SingleSlots,
    /// A bundle's key, while it is looked up.
    key: Vec<u64>,
    /// A bundle's entries and slots' biases, while it is made.
    entries: Vec<(u8, u8, Entry)>,
}

impl Promoted {
    /// The list's slots were given back: nothing made for it stands.
    pub(super) fn clear(&mut self) {
        use crate::host::Reuse;
        self.shifts = 0;
        self.list = 0;
        self.snapshots_key = (0, 0, 0, 0);
        self.cbvs.reuse();
        self.srvs.reuse();
        self.views_key = (0, 0, 0);
        self.views.reuse();
        self.fed.reuse();
        self.nulls.reuse();
        self.bundles.reuse();
        self.ready.reuse();
        self.run = SingleSlots::default();
        self.key.clear();
        self.entries.clear();
    }

    /// Entries kept, for the memory check.
    #[cfg(test)]
    fn kept(&self) -> usize {
        self.cbvs.len()
            + self.srvs.len()
            + self.views.len()
            + self.fed.len()
            + self.nulls.len()
            + self.bundles.len()
            + self.ready.len()
    }

    /// Before a bind's look-ups: copies and slots made under other keys
    /// are dropped (the slots stay the list's until they are given back).
    fn begin(&mut self, list: &HostList, slots_gone: bool) {
        let (id, refresh) = list.refresh_key();
        // Another list, or this one's slots given back: nothing stands.
        if self.list != id || slots_gone {
            self.clear();
            self.list = id;
        }
        let seq = crate::descriptor::stage::seq();
        let snapshots = (id, refresh, list.indirect_epoch(), seq);
        if self.snapshots_key != snapshots {
            self.snapshots_key = snapshots;
            self.cbvs.clear();
            self.srvs.clear();
        }
        let views = (id, seq, crate::descriptor::stage::moved());
        if self.views_key != views {
            self.views_key = views;
            self.views.clear();
            self.fed.clear();
            self.bundles.clear();
        }
        for len in [self.cbvs.len(), self.srvs.len(), self.views.len(), self.fed.len(), self.ready.len(), self.bundles.len()] {
            if len >= CACHE_MOST {
                self.cbvs.clear();
                self.srvs.clear();
                self.views.clear();
                self.fed.clear();
                self.bundles.clear();
                self.ready.clear();
                break;
            }
        }
    }
}

/// Counts of what binds found (`BEER_DIRECT_BINDINGS`, debug report): root
/// constant views, root views, table views made, of them null, bundles
/// made, bound from the list's, sampler tables, draws dropped (diagnostics
/// builds).
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const ROOT_CBVS: usize = 0;
const ROOT_SRVS: usize = 1;
const VIEWS_MADE: usize = 2;
const VIEWS_NULL: usize = 3;
const BUNDLES_MADE: usize = 4;
const BUNDLES_KEPT: usize = 5;
const SAMPLER_TABLES: usize = 6;
const DROPPED: usize = 7;

#[inline]
fn count(what: usize, n: u64) {
    if cfg!(feature = "diagnostics") {
        COUNTS[what].fetch_add(n, Ordering::Relaxed);
    }
}

/// The report's line, per frame (nothing without direct bindings).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let c: Vec<f64> = COUNTS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if c.iter().sum::<f64>() == 0.0 {
        return;
    }
    tracing::debug!(
        "direct bindings, per frame: {:.1} root constant views, {:.1} root views; table views made {:.1} (null \
         {:.1}); bundles made {:.1}, bound again {:.1}; sampler tables {:.1}; draws dropped {:.2}",
        c[ROOT_CBVS],
        c[ROOT_SRVS],
        c[VIEWS_MADE],
        c[VIEWS_NULL],
        c[BUNDLES_MADE],
        c[BUNDLES_KEPT],
        c[SAMPLER_TABLES],
        c[DROPPED],
    );
}

/// A one-slice array view of a 2D texture view, for a shader that declares
/// an array: the same mip, plane and clamp.
fn array_view(view: &View, shape: u8) -> Option<View> {
    match *view {
        View::Shader(resource, Some(mut words))
            if shape == 7 && words[1] == D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32 =>
        {
            words[1] = D3D12_SRV_DIMENSION_TEXTURE2DARRAY.0 as u32;
            words.copy_within(6..8, 8);
            words[6] = 0;
            words[7] = 1;
            Some(View::Shader(resource, Some(words)))
        }
        View::Unordered(resource, 0, Some(mut words))
            if shape == crate::descriptor::host::UAV_SHAPE | 7 && words[1] == D3D12_UAV_DIMENSION_TEXTURE2D.0 as u32 =>
        {
            words[1] = D3D12_UAV_DIMENSION_TEXTURE2DARRAY.0 as u32;
            words[5] = words[3];
            words[3] = 0;
            words[4] = 1;
            Some(View::Unordered(resource, 0, Some(words)))
        }
        _ => None,
    }
}

/// The shift bits of a raw view's `bias` at shift index `index` (0xFF:
/// none).
fn shift_bits(index: u8, bias: u32) -> u32 {
    if index == 0xFF { 0 } else { ((bias >> 2) & 3) << (2 * u32::from(index)) }
}

/// Where a copy of constants is read: on the CPU at submission, or on the
/// card (the bytes there are newer than title memory: flights' writes,
/// this list's shaders' writes, memory the GPU owns).
fn on_card(list: &HostList, address: u64, len: u64) -> bool {
    let (from, to) = (address as usize, (address + len) as usize);
    crate::heapfeed::holds(address, len)
        || crate::regions::owned(from, len as usize)
        || crate::pieces::holds(address, len)
        || (crate::host::late() && crate::host::flights_write(from, to))
        || list.defers_gpu_write(from, len as usize)
}

impl State {
    /// Binds the views stage `stage` takes directly. False if the draw
    /// must be dropped. Leaves the stage's raw view shifts in
    /// [`Promoted::shifts`] for its user data.
    pub(super) fn bind_promoted(&mut self, list: &HostList, stage: &crate::pipeline::host::Stage, compute: bool) -> bool {
        let bound = self.bind_promoted_views(list, stage, compute);
        if bound.is_none() {
            count(DROPPED, 1);
        }
        bound.is_some()
    }

    fn bind_promoted_views(&mut self, list: &HostList, stage: &crate::pipeline::host::Stage, compute: bool) -> Option<()> {
        let mut promoted = self.promoted.take().unwrap_or_default();
        promoted.begin(list, self.tables_gone);
        promoted.shifts = 0;
        let bound = self.bind_with(list, stage, compute, &mut promoted);
        self.promoted = Some(promoted);
        bound
    }

    fn bind_with(
        &mut self,
        list: &HostList,
        stage: &crate::pipeline::host::Stage,
        compute: bool,
        p: &mut Promoted,
    ) -> Option<()> {
        for &(table_slot, entry, param) in &stage.promoted_cbvs {
            let Ok(gpu) = self.promoted_cbv(list, p, compute, table_slot, entry) else {
                once!("draw: dropped, no upload memory for a directly bound constant view");
                return None;
            };
            count(ROOT_CBVS, 1);
            // SAFETY: an open list; the address is on 256 bytes in a buffer
            // the list holds (or the buffer of zeros).
            unsafe { self.sent.set(list, compute, param, Arg::Cbv, gpu) };
        }
        for &(index, table_slot, entry, max_bytes, param) in &stage.promoted_srvs {
            let Ok((gpu, bias)) = self.promoted_srv(list, p, compute, table_slot, entry, max_bytes) else {
                once!("draw: dropped, no upload memory for a directly bound buffer view");
                return None;
            };
            p.shifts |= shift_bits(index, bias);
            count(ROOT_SRVS, 1);
            // SAFETY: an open list; at least the bytes the shader reads lie
            // there, in a buffer the list holds.
            unsafe { self.sent.set(list, compute, param, Arg::Srv, gpu) };
        }
        let tables = !stage.promoted_table_srvs.is_empty()
            || stage.promoted_bundle.is_some()
            || !stage.promoted_table_uavs.is_empty()
            || stage.promoted_uav_bundle.is_some();
        if tables {
            let heap = match self.heaps[0] {
                0 => None,
                h => Some(crate::descriptor::heap(h as This)),
            };
            let Some((heap, host)) = heap.and_then(|h| Some((h, h.host()?))) else {
                once!("draw: dropped, it binds table views directly without a bound view heap");
                return None;
            };
            let heap_key = std::ptr::from_ref(heap) as usize;
            let kinds = [
                (&stage.promoted_table_srvs, &stage.promoted_bundle, ResourceType::Srv),
                (&stage.promoted_table_uavs, &stage.promoted_uav_bundle, ResourceType::Uav),
            ];
            for (own, bundle, kind) in kinds {
                for &(index, table_slot, entry, shape, param) in own {
                    let Some((slot, bias)) = self.promoted_view(list, p, heap, host, heap_key, compute, table_slot, entry, shape, kind)
                    else {
                        once!("draw: dropped, no free slot for a directly bound table view");
                        return None;
                    };
                    p.shifts |= shift_bits(index, bias);
                    // SAFETY: an open list; a slot of the bound view heap.
                    unsafe { self.sent.set(list, compute, param, Arg::Table, host.gpu_handle(slot).ptr) };
                }
                if let Some(bundle) = bundle {
                    let Some(first) = self.promoted_bundle(list, p, heap, host, heap_key, compute, bundle, kind) else {
                        once!("draw: dropped, no free slots for directly bound table views");
                        return None;
                    };
                    // SAFETY: an open list; `bundle.count` slots of the bound
                    // view heap from there.
                    unsafe { self.sent.set(list, compute, bundle.param, Arg::Table, host.gpu_handle(first).ptr) };
                }
            }
        }
        for &(table_slot, first, count_of, param) in &stage.promoted_samplers {
            let Some(handle) = self.promoted_samplers(compute, table_slot, first, count_of) else {
                once!("draw: dropped, it binds a sampler table directly without a bound sampler heap");
                return None;
            };
            count(SAMPLER_TABLES, 1);
            // SAFETY: an open list; `count_of` slots inside the bound
            // sampler heap.
            unsafe { self.sent.set(list, compute, param, Arg::Table, handle) };
        }
        // What this stage stores was not in the copies taken for it; draws
        // after it take new ones (dispatches move the epoch when recorded).
        if !compute && stage.translated().stores {
            list.bump_indirect_epoch();
        }
        Some(())
    }

    /// The record at entry `entry` of the table at root parameter
    /// `table_slot`.
    fn promoted_record(&self, compute: bool, table_slot: u8, entry: u32) -> Option<DecodedRecord> {
        let Some(&Root::Table(table)) = self.roots_ref(compute).get(usize::from(table_slot)) else {
            return None;
        };
        let handle = table.wrapping_add(u64::from(entry) * 32);
        crate::descriptor::record_from_words(crate::descriptor::record_words(handle))
    }

    /// The host copy constants at `address` are read from on the card,
    /// where they are newer than title memory ([`on_card`]); none where a
    /// fill from title memory at submission reads them right.
    fn constants_on_card(&mut self, list: &HostList, address: u64, len: u64) -> Lookup<std::sync::Arc<crate::shadow::Shadow>> {
        if !on_card(list, address, len) {
            return Ok(None);
        }
        match self.memo.find_ref(address, len, Asker::Constants) {
            Some(shadow) => Ok(Some(shadow.clone())),
            // Newer bytes with no copy that holds them all: a fill would
            // read old ones.
            None if list.defers_gpu_write(address as usize, len as usize) => Err(UploadUnavailable),
            None => Ok(None),
        }
    }

    /// The address a directly bound constant view of entry `entry` of the
    /// table at root parameter `table_slot` is read at: on 256 bytes, with
    /// room for the view (zeros: no view there).
    fn promoted_cbv(&mut self, list: &HostList, p: &mut Promoted, compute: bool, table_slot: u8, entry: u32) -> Result<u64, UploadUnavailable> {
        let zeros = || crate::shadow::zeros().unwrap_or(0);
        let (address, size) = match self.promoted_record(compute, table_slot, entry) {
            Some(DecodedRecord::Constant(address, size)) => (address, size),
            Some(DecodedRecord::Staged(r)) => match crate::descriptor::view_of_record(&r) {
                Some(View::Constant(address, size)) => (address, size),
                _ => return Ok(zeros()),
            },
            None => return Ok(zeros()),
        };
        if address == 0 || size == 0 || crate::shadow::in_null_page(address) {
            return Ok(zeros());
        }
        let len = u64::from(size);
        let need = len.next_multiple_of(256);
        // The fed heap: where it is, if it lies right; else copied on the card.
        if let Some(copy) = crate::heapfeed::copy_holding(address, len) {
            hold_fed_once(&mut self.fed_held, list, copy, address, len, Who::TableCbv);
            let gpu = copy.gpu(address);
            if gpu.is_multiple_of(256) && copy.room(address) >= need {
                return Ok(gpu);
            }
            return list.direct_constants(copy, address, len, len).ok_or(UploadUnavailable);
        }
        if let Some(&gpu) = p.cbvs.get(&(address, size)) {
            return Ok(gpu);
        }
        if !self.upload_blocks.is_empty()
            && self.in_upload_block(address)
            && let Some((_, gpu)) = self.upload_view(list, address)
            && gpu.is_multiple_of(256)
        {
            p.cbvs.insert((address, size), gpu);
            return Ok(gpu);
        }
        if let Some(shadow) = self.constants_on_card(list, address, len)? {
            shadow.refresh(list, address, len, Ask::sized(Who::TableCbv, len));
            let gpu = shadow.gpu(address);
            if gpu.is_multiple_of(256) && shadow.room(address) >= need {
                p.cbvs.insert((address, size), gpu);
                return Ok(gpu);
            }
            return list.direct_constants(&shadow, address, len, len).ok_or(UploadUnavailable);
        }
        if crate::regions::touches_owned(address as usize, size as usize) {
            crate::regions::refused(crate::regions::Refused::Constants, address as usize, size as usize);
        }
        let Some((_, _, gpu, to)) = list.scratch_view(len) else {
            return Err(UploadUnavailable);
        };
        list.defer_fill(to, address as *const u8, size as usize, crate::host::StepFrom::FillTable);
        p.cbvs.insert((address, size), gpu);
        Ok(gpu)
    }

    /// `len` bytes at title address `address`, then zeros to `need`
    /// bytes, in the list's scratch memory (filled at submission): the
    /// address.
    fn padded_scratch(list: &HostList, address: u64, len: u64, need: u64) -> Result<u64, UploadUnavailable> {
        let Some((_, _, gpu, to)) = list.scratch_view(need) else {
            return Err(UploadUnavailable);
        };
        let len = len.min(need);
        // SAFETY: `to` is mapped for `need` bytes and `len <= need`.
        unsafe { std::ptr::write_bytes(to.add(len as usize), 0, (need - len) as usize) };
        if len > 0 {
            list.defer_fill(to, address as *const u8, len as usize, crate::host::StepFrom::FillTable);
        }
        Ok(gpu)
    }

    /// The address a directly bound raw buffer view of entry `entry` of
    /// the table at root parameter `table_slot` is read at, on 16 bytes,
    /// and the bytes its view begins past that (what the shader adds):
    /// with `max_bytes` (at least 16) readable from there, zeros past the
    /// view's own bytes.
    fn promoted_srv(
        &mut self,
        list: &HostList,
        p: &mut Promoted,
        compute: bool,
        table_slot: u8,
        entry: u32,
        max_bytes: u32,
    ) -> Result<(u64, u32), UploadUnavailable> {
        let zeros = (crate::shadow::zeros().unwrap_or(0), 0);
        let need = u64::from(max_bytes.clamp(16, ROOT_READ_MOST));
        let r = match self.promoted_record(compute, table_slot, entry) {
            Some(DecodedRecord::Staged(r)) => r,
            Some(DecodedRecord::Constant(address, size)) => {
                if address == 0 || size == 0 || !address.is_multiple_of(4) {
                    return Ok(zeros);
                }
                let len = u64::from(size);
                if len >= need {
                    return Ok((self.promoted_cbv(list, p, compute, table_slot, entry)?, 0));
                }
                if let Some(shadow) = self.constants_on_card(list, address, len)? {
                    shadow.refresh(list, address, len, Ask::sized(Who::TableSrv, len));
                    return Ok((list.direct_constants(&shadow, address, len, need).ok_or(UploadUnavailable)?, 0));
                }
                return Ok((Self::padded_scratch(list, address, len, need)?, 0));
            }
            None => return Ok(zeros),
        };
        // The fed heap's bytes, where they are if all `need` lie there.
        if let Some((at, len)) = crate::descriptor::stage::carried_bytes(&r) {
            if len == 0 || !at.is_multiple_of(4) {
                return Ok(zeros);
            }
            let len = u64::from(len);
            if len >= need
                && let Some(copy) = crate::heapfeed::copy_holding(at, need)
                && copy.left(at) >= need
            {
                let bias = copy.offset(at) & 15;
                hold_fed_once(&mut self.fed_held, list, copy, at, need, Who::TableSrv);
                return Ok((copy.gpu(at) - bias, bias as u32));
            }
            let copy_len = len.min(need);
            if let Some(copy) = crate::heapfeed::copy_holding(at, copy_len) {
                hold_fed_once(&mut self.fed_held, list, copy, at, copy_len, Who::TableSrv);
                return Ok((list.direct_constants(copy, at, copy_len, need).ok_or(UploadUnavailable)?, 0));
            }
            return Ok(zeros);
        }
        let key = (r.i, r.generation, max_bytes);
        if let Some(&found) = p.srvs.get(&key) {
            return Ok(found);
        }
        let Some(view) = crate::descriptor::view_of_record(&r) else {
            return Ok(zeros);
        };
        let Some((address, len)) = crate::descriptor::host::buffer_range(&view) else {
            return Ok(zeros);
        };
        if len == 0 || !address.is_multiple_of(4) || crate::shadow::in_null_page(address) {
            p.srvs.insert(key, zeros);
            return Ok(zeros);
        }
        // A block the list handed out: its bytes in the list's upload memory.
        if !self.upload_blocks.is_empty()
            && self.in_upload_block(address)
            && let Some(left) = self
                .upload_blocks
                .iter()
                .find(|b| b.start <= address && address - b.start < b.len)
                .map(|b| b.len - (address - b.start))
            && let Some((offset, gpu)) = self.upload_view(list, address)
        {
            let bias = offset & 15;
            if len >= need && left >= need {
                let found = (gpu - bias, bias as u32);
                p.srvs.insert(key, found);
                return Ok(found);
            }
            return Ok((Self::padded_scratch(list, address, len.min(left), need)?, 0));
        }
        let Some((shadow, address, len)) = crate::descriptor::host::buffer_copy(&view) else {
            p.srvs.insert(key, zeros);
            return Ok(zeros);
        };
        let left = shadow.left(address);
        let refresh = len.min(left);
        if refresh == 0 {
            p.srvs.insert(key, zeros);
            return Ok(zeros);
        }
        if shadow.only_held() {
            shadow.owned_use(list, address, refresh, Ask::sized(Who::TableSrv, refresh));
        } else {
            shadow.refresh(list, address, refresh, Ask::sized(Who::TableSrv, refresh));
        }
        if len >= need && left >= need {
            let bias = shadow.offset(address) & 15;
            let found = (shadow.gpu(address) - bias, bias as u32);
            p.srvs.insert(key, found);
            return Ok(found);
        }
        // Fewer bytes than the shader reads: copied and padded with zeros,
        // on the card where its bytes are newer there, else at submission.
        let copy_len = refresh.min(need);
        if shadow.only_held() || on_card(list, address, copy_len) {
            let gpu = list.direct_constants(&shadow, address, copy_len, need).ok_or(UploadUnavailable)?;
            return Ok((gpu, 0));
        }
        let gpu = Self::padded_scratch(list, address, copy_len, need)?;
        p.srvs.insert(key, (gpu, 0));
        Ok((gpu, 0))
    }

    /// What the shader's entry of `shape` and `kind` reads.
    fn promoted_entry(&self, compute: bool, table_slot: u8, entry: u32, shape: u8, kind: ResourceType) -> Entry {
        let raw_srv = kind == ResourceType::Srv && shape & 0x3F == 11;
        match self.promoted_record(compute, table_slot, entry) {
            Some(DecodedRecord::Constant(address, size)) if raw_srv && address != 0 && size != 0 && address.is_multiple_of(4) => {
                Entry::Constant(address, size)
            }
            Some(DecodedRecord::Staged(r)) => {
                if raw_srv && let Some((at, len)) = crate::descriptor::stage::carried_bytes(&r) {
                    return if len == 0 || !at.is_multiple_of(4) { Entry::Null } else { Entry::Fed(at, len) };
                }
                match crate::descriptor::view_of_record(&r) {
                    Some(view) => Entry::View(r.i, r.generation, view),
                    None => Entry::Null,
                }
            }
            _ => Entry::Null,
        }
    }

    /// Makes `entry`'s memory readable for a use of `kind` by this list,
    /// again only when what was done before no longer stands. False: the
    /// draw cannot run.
    fn promoted_ready(&mut self, list: &HostList, p: &mut Promoted, entry: &Entry, kind: ResourceType) -> bool {
        let Entry::View(i, generation, view) = entry else {
            return true;
        };
        let uav = kind == ResourceType::Uav;
        let now = Ready {
            steady: None,
            refresh: list.refresh_key().1,
            textures: list.texture_writes(),
            opened: crate::bufobj::opened(),
        };
        let stands = !uav
            && p.ready.get(&(*i, *generation, uav)).is_some_and(|r| match r.steady {
                None => false,
                Some(Steady::Read | Steady::Any) => r.refresh == now.refresh,
                Some(Steady::Texture) => r.textures == now.textures,
                Some(Steady::Held { .. }) => true,
                Some(Steady::Object) => r.opened == now.opened,
            });
        if stands {
            return true;
        }
        let steady = readable(list, kind, view, None);
        p.ready.insert((*i, *generation, uav), Ready { steady, ..now });
        true
    }

    /// Makes slot `slot` show `entry` as a view of `shape` and `kind`: the
    /// bias of a raw buffer view. Nothing the shader can read as its shape
    /// is a null view.
    #[allow(clippy::too_many_arguments)]
    fn promoted_make(
        &mut self,
        list: &HostList,
        host: &crate::descriptor::host::HostHeap,
        slot: u32,
        entry: &Entry,
        shape: u8,
        kind: ResourceType,
    ) -> Result<u32, UploadUnavailable> {
        use crate::descriptor::host::{UAV_SHAPE, raw_uav_view, view_shape};
        let uav = kind == ResourceType::Uav;
        let null = |host: &crate::descriptor::host::HostHeap| {
            count(VIEWS_NULL, 1);
            if uav {
                host.null_uav_of_shape(slot, shape);
            } else {
                host.null_srv_of_shape(slot, shape);
            }
            Ok(0)
        };
        count(VIEWS_MADE, 1);
        let raw = shape & 0x3F == 11;
        match entry {
            Entry::Null => null(host),
            Entry::Fed(at, len) => {
                let Some(copy) = crate::heapfeed::copy_holding(*at, u64::from(*len)) else {
                    return null(host);
                };
                let offset = copy.offset(*at);
                let bias = offset & 15;
                let avail = copy.left(*at).min(u64::from(*len));
                if avail == 0 {
                    return null(host);
                }
                hold_fed_once(&mut self.fed_held, list, copy, *at, avail, Who::TableSrv);
                host.raw_at(slot, &copy.buffer, offset - bias, avail + bias);
                Ok(bias as u32)
            }
            Entry::Constant(address, size) => {
                let len = u64::from(*size);
                if let Some(shadow) = self.constants_on_card(list, *address, len)? {
                    shadow.refresh(list, *address, len, Ask::sized(Who::TableSrv, len));
                    let (buffer, at) = list.direct_constants_at(&shadow, *address, len, len).ok_or(UploadUnavailable)?;
                    host.raw_at(slot, &buffer, at, len);
                    return Ok(0);
                }
                let Some((buffer, at, _, to)) = list.scratch_view(len) else {
                    return Err(UploadUnavailable);
                };
                let buffer = buffer.to_owned();
                list.defer_fill(to, *address as *const u8, *size as usize, crate::host::StepFrom::FillTable);
                host.raw_at(slot, &buffer, at, len);
                Ok(0)
            }
            Entry::View(_, _, view) => {
                // A raw buffer view read: of the bytes of the view's copy
                // (brought up to date by `promoted_ready`), from the 16
                // bytes at or below them.
                if raw && !uav
                    && let Some((address, len)) = crate::descriptor::host::buffer_range(view)
                {
                    if len == 0 || !address.is_multiple_of(4) || crate::shadow::in_null_page(address) {
                        return null(host);
                    }
                    if !self.upload_blocks.is_empty()
                        && self.in_upload_block(address)
                        && self.upload_view(list, address).is_some()
                        && let Some(block) =
                            self.upload_blocks.iter().find(|b| b.start <= address && address - b.start < b.len)
                        && let Some((buffer, offset, _)) = &block.copy
                    {
                        let into = address - block.start;
                        let at = offset + into;
                        let bias = at & 15;
                        host.raw_at(slot, buffer, at - bias, len.min(block.len - into) + bias);
                        return Ok(bias as u32);
                    }
                    if let Some((shadow, address, len)) = crate::descriptor::host::buffer_copy(view) {
                        let len = len.min(shadow.left(address));
                        if len == 0 {
                            return null(host);
                        }
                        let offset = shadow.offset(address);
                        let bias = offset & 15;
                        host.raw_at(slot, &shadow.buffer, offset - bias, len + bias);
                        return Ok(bias as u32);
                    }
                    return null(host);
                }
                let wanted = if uav { UAV_SHAPE | (shape & 0x3F) } else { shape & 0x3F };
                let raw_view;
                let adapted;
                let mut view = view;
                if uav && raw && view_shape(view) == UAV_SHAPE | 10 {
                    let Some(made) = raw_uav_view(view) else {
                        return null(host);
                    };
                    raw_view = made;
                    view = &raw_view;
                }
                let actual = view_shape(view);
                if actual != wanted {
                    if actual & 0x3F != 2 || wanted & 0x3F != 7 {
                        return null(host);
                    }
                    let Some(made) = array_view(view, wanted) else {
                        return null(host);
                    };
                    adapted = made;
                    view = &adapted;
                }
                let (kept, shift) = host.make_held_shifted(slot, view);
                if let Some(resource) = kept {
                    self.held.push(HeldResource(resource));
                }
                Ok(if raw { shift } else { 0 })
            }
        }
    }

    /// The slot a directly bound table view of entry `entry` of the table
    /// at root parameter `table_slot` is bound at, and its bias: made once
    /// per list (and record), its memory made readable at every bind it
    /// needs that.
    #[allow(clippy::too_many_arguments)]
    fn promoted_view(
        &mut self,
        list: &HostList,
        p: &mut Promoted,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        compute: bool,
        table_slot: u8,
        entry: u32,
        shape: u8,
        kind: ResourceType,
    ) -> Option<(u32, u32)> {
        let outside = self.roots_ref(compute).get(usize::from(table_slot)).is_some_and(|root| {
            matches!(root, &Root::Table(table) if entry >= entries_in(heap, table))
        });
        let found = if outside {
            Entry::Null
        } else {
            self.promoted_entry(compute, table_slot, entry, shape, kind)
        };
        if !self.promoted_ready(list, p, &found, kind) {
            return None;
        }
        let shape_key = if kind == ResourceType::Uav { shape | crate::descriptor::host::UAV_SHAPE } else { shape };
        match &found {
            Entry::Null => {
                if let Some(&slot) = p.nulls.get(&(heap_key, shape_key)) {
                    return Some((slot, 0));
                }
                let slot = self.single(heap_key, host)?;
                self.promoted_make(list, host, slot, &found, shape, kind).ok()?;
                p.nulls.insert((heap_key, shape_key), slot);
                Some((slot, 0))
            }
            Entry::View(i, generation, _) => {
                let key = (heap_key, *i, *generation, shape_key);
                if let Some(&made) = p.views.get(&key) {
                    return Some(made);
                }
                let slot = self.single(heap_key, host)?;
                let bias = self.promoted_make(list, host, slot, &found, shape, kind).ok()?;
                p.views.insert(key, (slot, bias));
                Some((slot, bias))
            }
            Entry::Fed(at, len) => {
                let key = (heap_key, *at, *len);
                if let Some(&(slot, bias)) = p.fed.get(&key) {
                    if let Some(copy) = crate::heapfeed::copy_holding(*at, u64::from(*len)) {
                        hold_fed_once(&mut self.fed_held, list, copy, *at, u64::from(*len), Who::TableSrv);
                    }
                    return Some((slot, bias));
                }
                let slot = self.single(heap_key, host)?;
                let bias = self.promoted_make(list, host, slot, &found, shape, kind).ok()?;
                p.fed.insert(key, (slot, bias));
                Some((slot, bias))
            }
            // A copy of constants as they are now: made at every bind.
            Entry::Constant(..) => {
                let slot = self.single(heap_key, host)?;
                let bias = self.promoted_make(list, host, slot, &found, shape, kind).ok()?;
                Some((slot, bias))
            }
        }
    }

    /// `n` consecutive slots of `host` for this list: cut from a run taken
    /// [`RUN_AT_ONCE`] at a time.
    fn promoted_run(&mut self, p: &mut Promoted, heap_key: usize, host: &crate::descriptor::host::HostHeap, n: u32) -> Option<u32> {
        if p.run.heap == heap_key && p.run.remaining.len() >= n as usize {
            let first = p.run.remaining.start;
            p.run.remaining.start += n;
            return Some(first);
        }
        let (first, taken) = match host.dynamic(n.max(RUN_AT_ONCE)) {
            Some(first) => (first, n.max(RUN_AT_ONCE)),
            None => (host.dynamic(n)?, n),
        };
        self.dynamic.push((heap_key, first, taken));
        p.run = SingleSlots { heap: heap_key, remaining: first + n..first + taken };
        Some(first)
    }

    /// The first of the consecutive slots that show the views of `bundle`
    /// (a stage's table views of `kind` behind one table), adding their
    /// shifts to [`Promoted::shifts`]. Their memory is made readable at
    /// every bind that needs it; the slots are made once per list for the
    /// same records (every bind when one of them is a copy of constants).
    #[allow(clippy::too_many_arguments)]
    fn promoted_bundle(
        &mut self,
        list: &HostList,
        p: &mut Promoted,
        heap: &crate::descriptor::Heap,
        host: &crate::descriptor::host::HostHeap,
        heap_key: usize,
        compute: bool,
        bundle: &crate::pipeline::host::BundlePlan,
        kind: ResourceType,
    ) -> Option<u32> {
        let mut entries = std::mem::take(&mut p.entries);
        let mut key = std::mem::take(&mut p.key);
        entries.clear();
        key.clear();
        key.push(heap_key as u64);
        key.push(u64::from(kind == ResourceType::Uav));
        let mut cacheable = true;
        for &(at, index, table_slot, entry, shape) in &bundle.entries {
            let outside = self.roots_ref(compute).get(usize::from(table_slot)).is_some_and(|root| {
                matches!(root, &Root::Table(table) if entry >= entries_in(heap, table))
            });
            let found = if outside {
                Entry::Null
            } else {
                self.promoted_entry(compute, table_slot, entry, shape, kind)
            };
            key.push(u64::from(at) | u64::from(shape) << 8);
            match &found {
                Entry::View(i, generation, _) => key.push(u64::from(*i) << 32 | u64::from(*generation)),
                Entry::Fed(address, len) => {
                    key.push(1 << 63 | address);
                    key.push(u64::from(*len));
                }
                Entry::Constant(..) => cacheable = false,
                Entry::Null => key.push(u64::MAX),
            }
            entries.push((at, index, found));
        }
        let mut ok = true;
        for (_, _, found) in &entries {
            ok &= self.promoted_ready(list, p, found, kind);
        }
        let first = if !ok {
            None
        } else if let Some(&(first, bits)) = cacheable.then(|| p.bundles.get(&key)).flatten() {
            count(BUNDLES_KEPT, 1);
            for (_, _, found) in &entries {
                if let Entry::Fed(address, len) = found
                    && let Some(copy) = crate::heapfeed::copy_holding(*address, u64::from(*len))
                {
                    hold_fed_once(&mut self.fed_held, list, copy, *address, u64::from(*len), Who::TableSrv);
                }
            }
            p.shifts |= bits;
            Some(first)
        } else {
            let count_of = u32::from(bundle.count);
            let first = self.promoted_run(p, heap_key, host, count_of);
            if let Some(first) = first {
                count(BUNDLES_MADE, 1);
                // Registers of the range the shader does not read: null.
                for at in 0..count_of {
                    if !entries.iter().any(|e| u32::from(e.0) == at) {
                        if kind == ResourceType::Uav {
                            host.null_uav_of_shape(first + at, 2);
                        } else {
                            host.null_srv_of_shape(first + at, 2);
                        }
                    }
                }
                let mut bits = 0;
                for (at, index, found) in &entries {
                    let shape = bundle.entries.iter().find(|e| e.0 == *at).map_or(2, |e| e.4);
                    let bias = match self.promoted_make(list, host, first + u32::from(*at), found, shape, kind) {
                        Ok(bias) => bias,
                        Err(UploadUnavailable) => {
                            ok = false;
                            break;
                        }
                    };
                    bits |= shift_bits(*index, bias);
                }
                p.shifts |= bits;
                if ok && cacheable {
                    p.bundles.insert(key.clone(), (first, bits));
                }
            }
            first.filter(|_| ok)
        };
        p.entries = entries;
        p.key = key;
        first
    }

    /// The bound sampler heap's handle where a directly bound sampler table
    /// of `count` samplers from sampler `first` of the title's table at root
    /// parameter `table_slot` starts, its samplers made.
    fn promoted_samplers(&self, compute: bool, table_slot: u8, first: u32, count: u8) -> Option<u64> {
        let table = match self.roots_ref(compute).get(usize::from(table_slot)) {
            Some(&Root::Table(table)) => Some(table),
            _ => None,
        };
        let of_table = table.and_then(|table| {
            let heap = self.heap_of(table)?;
            heap.samplers().then_some(())?;
            Some((heap, heap.host()?, heap.index(table)?))
        });
        let (heap, host, index) = match of_table {
            Some((heap, host, index)) => (heap, host, index.saturating_add(first)),
            None => {
                let bound = self.heaps[1];
                if bound == 0 {
                    return None;
                }
                let heap = crate::descriptor::heap(bound as This);
                let host = heap.host()?;
                if !host.is_sampler() {
                    return None;
                }
                (heap, host, first)
            }
        };
        let index = index.min(host.count().saturating_sub(u32::from(count)));
        for k in index..(index + u32::from(count)).min(host.count()) {
            if let Some(handle) = heap.handle(k) {
                #[cfg(not(feature = "diagnostics"))]
                host.mirror_sampler_fast(k, handle);
                // (The diagnostics build counts every making.)
                #[cfg(feature = "diagnostics")]
                let _ = host.mirror(k, handle, false);
            }
        }
        Some(host.gpu_handle(index).ptr)
    }
}

/// Entries [`Promoted`] keeps over all states, for the memory check
/// (tests).
#[cfg(test)]
fn kept(p: &Promoted) -> usize {
    p.kept()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_list_kept_is_gone_when_its_slots_are_given_back() {
        let mut p = Promoted::default();
        for n in 0..100u32 {
            p.cbvs.insert((u64::from(n), 256), 0);
            p.srvs.insert((n, 1, 16), (0, 0));
            p.views.insert((1, n, 1, 2), (n, 0));
            p.fed.insert((1, u64::from(n), 16), (n, 0));
            p.nulls.insert((1, n as u8), n);
            p.bundles.insert(vec![u64::from(n)], (n, 0));
            p.ready.insert((n, 1, false), Ready { steady: None, refresh: 0, textures: 0, opened: 0 });
        }
        p.shifts = 5;
        assert!(kept(&p) > 0);
        p.clear();
        assert_eq!(kept(&p), 0);
        assert_eq!(p.shifts, 0);
    }

    #[test]
    fn raw_view_shifts_take_two_bits_at_their_index() {
        assert_eq!(shift_bits(0, 4), 1);
        assert_eq!(shift_bits(3, 12), 3 << 6);
        assert_eq!(shift_bits(15, 8), 2 << 30);
        assert_eq!(shift_bits(0xFF, 12), 0);
        // Only the word's offset in 16 bytes counts.
        assert_eq!(shift_bits(1, 13), 3 << 2);
    }

    #[test]
    fn a_2d_view_read_as_an_array_keeps_its_mip_plane_and_clamp() {
        let view = View::Shader(0, Some([41, 4, 0, 0, 2, 5, 1, 99, 0, 0]));
        let Some(View::Shader(_, Some(words))) = array_view(&view, 7) else { panic!("not adapted") };
        assert_eq!(words[1], D3D12_SRV_DIMENSION_TEXTURE2DARRAY.0 as u32);
        assert_eq!(&words[4..], &[2, 5, 0, 1, 1, 99]);
        assert!(array_view(&view, 10).is_none());
        let uav = View::Unordered(0, 0, Some([28, 4, 3, 1, 0, 0, 0, 0, 0, 0]));
        let Some(View::Unordered(_, _, Some(words))) = array_view(&uav, crate::descriptor::host::UAV_SHAPE | 7) else {
            panic!("not adapted")
        };
        assert_eq!(&words[1..6], &[D3D12_UAV_DIMENSION_TEXTURE2DARRAY.0 as u32, 3, 0, 1, 1]);
    }
}
