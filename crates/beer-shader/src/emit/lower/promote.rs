//! Direct bindings (`BEER_DIRECT_BINDINGS=1`, off by default): which of a
//! stage's table bindings the code reads at fixed places leave the
//! descriptor heap for the root signature, and the handles the lowering
//! makes for them.
//!
//! A table constant view becomes a root constant view, a raw buffer read at
//! fixed offsets a root view, a texture, typed buffer or raw buffer a
//! one-descriptor table (or one of a shared table, a bundle), a texture
//! written through unordered access a table UAV, and a sampler table a
//! sampler descriptor table. The choice is [`emit::abi`]'s; this module
//! collects the candidates from the program and maps the plan onto
//! registers. With the switch off nothing here runs: every map stays empty
//! and the lowering is the one it was.
//!
//! Each kind keeps its own switch, on by default under the main one
//! (`BEER_PROMOTE_CBVS`, `BEER_PROMOTE_SRVS`, `BEER_PROMOTE_TABLE_SRVS`,
//! `BEER_BUNDLE_TABLE_SRVS`, `BEER_PROMOTE_TABLE_UAVS`,
//! `BEER_PROMOTE_SAMPLERS`, `BEER_JOINED_TABLES`,
//! `BEER_UNIFIED_ABI_PLANNER`, `BEER_STAGE_WEIGHTS`,
//! `BEER_ROOT_BUDGET_GUARD`; `BEER_BOUNDED_ROOT_BYTES` off).

use super::*;
use crate::emit as emit;

thread_local! {
    /// Direct bindings are off for this thread's translations (the
    /// unpromoted form the host asks for: replacements and pipelines whose
    /// root signature is refused), or were given up by the root budget guard.
    static PROMOTE_CBVS_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Dwords the root budget guard takes off the planners' budget.
    static ABI_SHRINK: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// The main switch, set for this thread (tests).
    static DIRECT_FORCED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// `BEER_DIRECT_BINDINGS`: on for `1`, `on` or `true`; off otherwise.
pub(crate) fn direct_value(value: Option<&str>) -> bool {
    value.map(str::trim).is_some_and(|s| s == "1" || s.eq_ignore_ascii_case("on") || s.eq_ignore_ascii_case("true"))
}

/// Whether translations bind directly what they can (`BEER_DIRECT_BINDINGS=1`).
pub fn direct_bindings() -> bool {
    if let Some(on) = DIRECT_FORCED.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| direct_value(std::env::var("BEER_DIRECT_BINDINGS").ok().as_deref()))
}

/// Runs `f` with the main switch set to `on` on this thread.
pub fn with_direct_bindings<R>(on: bool, f: impl FnOnce() -> R) -> R {
    crate::with_translation_setting(&DIRECT_FORCED, Some(on), f)
}

/// Whether this thread's translation binds directly: the main switch, and
/// not inside [`with_promote_cbvs_disabled`].
pub fn promote_bindings_enabled() -> bool {
    !PROMOTE_CBVS_DISABLED.get() && direct_bindings()
}

/// `BEER_ROOT_BUDGET_GUARD` (on by default under the main switch): a stage
/// whose root parameters come out past its cap is lowered again with a
/// smaller budget, then with no direct bindings.
pub fn root_budget_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| env_switch_on("BEER_ROOT_BUDGET_GUARD"))
}

/// Runs `f` with direct bindings off on this thread: the binding layout
/// hand-written replacements and refused pipelines are made for.
pub fn with_promote_cbvs_disabled<R>(f: impl FnOnce() -> R) -> R {
    crate::with_translation_setting(&PROMOTE_CBVS_DISABLED, true, f)
}

/// An on-by-default switch: off for `0`, `off` or `false`.
pub(crate) fn env_switch_on(name: &str) -> bool {
    env_switch_value(std::env::var(name).ok().as_deref())
}

/// [`env_switch_on`] of a variable's value (`None`: not set).
pub(crate) fn env_switch_value(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        Some(s) => !(s == "0" || s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("false")),
        None => true,
    }
}

/// What a use in block `b` counts for: one, or with the blocks' loop
/// depths its [`emit::abi::use_weight`].
fn use_weight_at(depth: Option<&[u32]>, b: usize) -> u64 {
    depth.map_or(1, |d| emit::abi::use_weight(d.get(b).copied().unwrap_or(0)))
}

/// By how many dwords the root parameters of the lowered stage `l` pass the
/// cap of `stage`, where it binds something directly to give up.
fn root_overshoot(stage: HwStage, l: &Lowered) -> Option<u32> {
    if !l.promoted.any() {
        return None;
    }
    let user = l.user_data.iter().map(|u| u.index + 1).max().unwrap_or(0).next_multiple_of(4);
    let dwords = emit::root_dwords_of(user, &l.root_cbvs, &l.root_srvs, &l.root_uavs, l.promoted.tables());
    dwords.checked_sub(emit::stage_root_cap(stage)).filter(|&over| over > 0)
}

/// The root budget guard's state across the attempts of one lowering,
/// restored when the lowering ends (also by a panic).
pub(super) struct Budget {
    shrink: u32,
    disabled: bool,
    shrunk: u8,
}

impl Budget {
    pub(super) fn save() -> Self {
        Budget { shrink: ABI_SHRINK.get(), disabled: PROMOTE_CBVS_DISABLED.get(), shrunk: 0 }
    }

    /// Whether the stage `l` passed its cap and is to be lowered again:
    /// first with a budget smaller by what it passed by, then with no
    /// direct bindings.
    pub(super) fn again(&mut self, stage: HwStage, l: &Lowered) -> bool {
        if self.shrunk >= 2 || !root_budget_guard() {
            return false;
        }
        let Some(over) = root_overshoot(stage, l) else {
            return false;
        };
        if self.shrunk == 0 {
            ABI_SHRINK.set(ABI_SHRINK.get() + over + 2);
        } else {
            PROMOTE_CBVS_DISABLED.set(true);
        }
        self.shrunk += 1;
        true
    }
}

impl Drop for Budget {
    fn drop(&mut self) {
        ABI_SHRINK.set(self.shrink);
        PROMOTE_CBVS_DISABLED.set(self.disabled);
    }
}

/// The plan of one lowering: table places (root parameter, entry) and what
/// each became.
#[derive(Default)]
pub(super) struct State {
    /// Root constant views: register.
    cbvs: BTreeMap<(u8, u32), u8>,
    /// Root views: register, most bytes read.
    srvs: BTreeMap<(u8, u32), (u8, u32)>,
    /// Table SRVs: register, encoded shape, second property word.
    table_srvs: BTreeMap<(u8, u32), (u8, u8, u32)>,
    /// The first register of the bundle.
    bundle_first: Option<u8>,
    /// Samplers: register, whether it compares.
    samplers: BTreeMap<(u8, u32), (u8, bool)>,
    /// Sampler tables: first register, root parameter, first entry, count.
    sampler_tables: Vec<(u8, u8, u32, u8)>,
    /// Table UAVs: register, encoded shape, second property word.
    table_uavs: BTreeMap<(u8, u32), (u8, u8, u32)>,
    raw_uav_shift_base: u8,
    pub(super) packed_shifts: bool,
}

impl<'a> Lower<'a> {
    /// Plans the stage's direct bindings, before its code is lowered (the
    /// hook in [`Self::run`]). Nothing without the main switch.
    pub(super) fn plan_direct(&mut self) {
        if !promote_bindings_enabled() {
            return;
        }
        self.promote.packed_shifts = Self::packed_shifts_enabled();
        if emit::abi::unified() {
            self.plan_unified();
        } else {
            self.promote.cbvs = self.plan_promoted_cbvs();
            self.promote.srvs = self.plan_promoted_srvs();
            self.promote.table_srvs = self.plan_promoted_table_srvs();
        }
    }

    /// What the lowered stage binds directly: what was planned of what its
    /// code made a handle of (the hook in [`Self::run`], after the shader
    /// is finished).
    pub(super) fn direct_result(&self, root_cbvs: &[u8], root_srvs: &[u8]) -> emit::Promoted {
        if !self.promote.packed_shifts && self.promote.cbvs.is_empty() && self.promote.srvs.is_empty()
            && self.promote.table_srvs.is_empty() && self.promote.sampler_tables.is_empty()
            && self.promote.table_uavs.is_empty()
        {
            return emit::Promoted::default();
        }
        let mut cbvs: Vec<(u8, u8, u32)> = self
            .promote
            .cbvs
            .iter()
            .filter(|&(_, b_reg)| root_cbvs.contains(b_reg))
            .map(|(&(slot, entry), &b_reg)| (b_reg, slot, entry))
            .collect();
        cbvs.sort_unstable_by_key(|&(b_reg, _, _)| b_reg);
        let mut srvs: Vec<(u8, u8, u32, u32)> = self
            .promote
            .srvs
            .iter()
            .filter(|&(_, &(t_reg, _))| root_srvs.contains(&t_reg))
            .map(|(&(slot, entry), &(t_reg, max_bytes))| (t_reg, slot, entry, max_bytes))
            .collect();
        srvs.sort_unstable_by_key(|&(t_reg, _, _, _)| t_reg);
        let emitted: HashSet<u8> = self.s.table_srvs.iter().map(|r| r.0).collect();
        let mut table_srvs: Vec<(u8, u8, u32, u8)> = self
            .promote
            .table_srvs
            .iter()
            .filter(|&(_, &(t_reg, _, _))| emitted.contains(&t_reg))
            .map(|(&(slot, entry), &(t_reg, shape, _))| (t_reg, slot, entry, shape))
            .collect();
        table_srvs.sort_unstable_by_key(|&(t_reg, _, _, _)| t_reg);
        let bundle = self
            .promote
            .bundle_first
            .map_or(0, |first| table_srvs.iter().filter(|e| e.0 >= first).count().min(255) as u8);
        let samplers: Vec<(u8, u8, u32, u8)> = self
            .promote
            .sampler_tables
            .iter()
            .copied()
            .filter(|&(first, _, _, count)| {
                self.s.table_samplers.iter().any(|r| r.0 >= first && u32::from(r.0) < u32::from(first) + u32::from(count))
            })
            .collect();
        let emitted: HashSet<u8> = self.s.table_uavs.iter().map(|r| r.0).collect();
        let mut table_uavs: Vec<(u8, u8, u32, u8)> = self
            .promote
            .table_uavs
            .iter()
            .filter(|&(_, &(u_reg, _, _))| emitted.contains(&u_reg))
            .map(|(&(slot, entry), &(u_reg, shape, _))| (u_reg, slot, entry, shape))
            .collect();
        table_uavs.sort_unstable_by_key(|&(u_reg, _, _, _)| u_reg);
        emit::Promoted {
            cbvs,
            srvs,
            table_srvs,
            bundle,
            samplers,
            table_uavs,
            raw_uav_shift_base: self.promote.raw_uav_shift_base,
            packed_shifts: self.promote.packed_shifts && root_srvs.contains(&emit::shader::SLOT_TABLES),
        }
    }

    /// The direct handle of the descriptor `src` with `props`, if it is
    /// bound directly (the hook in [`Self::handle`]). A join of identical
    /// table entries is bound by its first; everything else keeps the heap.
    pub(super) fn direct_handle(&mut self, src: &Source, sampler: bool, props: (u32, u32)) -> Option<V> {
        if self.promote.cbvs.is_empty()
            && self.promote.srvs.is_empty()
            && self.promote.table_srvs.is_empty()
            && self.promote.samplers.is_empty()
            && self.promote.table_uavs.is_empty()
        {
            return None;
        }
        if let Some(entry) = self.joined_entry(src, sampler) {
            if sampler {
                let cmp = props.0 & 0x8000 != 0;
                if let Some(place) = self.sampler_place(entry)
                    && let Some(&(reg, compare)) = self.promote.samplers.get(&place)
                    && cmp == compare
                {
                    return Some(self.s.table_sampler_handle(reg, cmp));
                }
            } else if matches!(props.0, 1 | 2 | 4..=7)
                && let Some((reg, shape, props1)) = self.promoted_table_srv_info(entry)
                && props == (u32::from(shape), props1)
            {
                return Some(self.s.table_srv_handle(reg, props));
            }
        }
        let Source::Loaded { .. } = src else {
            return None;
        };
        if sampler {
            let cmp = props.0 & 0x8000 != 0;
            if let Some(place) = self.sampler_place(src)
                && let Some(&(s_reg, as_cmp)) = self.promote.samplers.get(&place)
                && as_cmp == cmp
            {
                return Some(self.s.table_sampler_handle(s_reg, cmp));
            }
            return None;
        }
        if props.0 & 0x1000 != 0
            && let Some((u_reg, shape, props1)) = self.promoted_table_uav_info(src)
            && props == (u32::from(shape) | 0x1000, props1)
        {
            return Some(self.s.table_uav_handle(u_reg, props));
        }
        if props == (11, 0)
            && let Some(t_reg) = self.promoted_srv_reg(src)
        {
            return Some(self.s.root_srv_handle(t_reg));
        }
        if let Some((t_reg, shape, props1)) = self.promoted_table_srv_info(src)
            && props == (u32::from(shape), props1)
        {
            return Some(self.s.table_srv_handle(t_reg, props));
        }
        None
    }

    /// The root constant view a table constant view `src` is bound as, if
    /// it is (the hooks in [`Self::smem`] and [`Self::buffer`]).
    pub(super) fn direct_cbv(&mut self, src: &Source) -> Option<V> {
        let b_reg = self.promoted_cbv_reg(src)?;
        Some(self.s.root_cbv_handle(b_reg))
    }

    /// The shift of a raw view bound directly (the hook in
    /// [`Self::view_shift`]): two bits of `USER_PROMOTED_SRV_SHIFTS` each,
    /// root views from field 0 up, raw table SRVs from field 15 down, raw
    /// table UAVs below those.
    pub(super) fn direct_shift(&mut self, src: &Source) -> Option<V> {
        if self.promote.srvs.is_empty() && self.promote.table_srvs.is_empty() && self.promote.table_uavs.is_empty() {
            return None;
        }
        let k = if let Some(t_reg) = self.promoted_srv_reg(src) {
            u32::from(t_reg - emit::shader::PROMOTED_SRV_BASE)
        } else if let Some((t_reg, 11, 0)) = self.promoted_table_srv_info(src) {
            u32::from(15u8.saturating_sub(t_reg))
        } else if let Some((u_reg, 11, 0)) = self.promoted_table_uav_info(src) {
            u32::from(15u8.saturating_sub(self.promote.raw_uav_shift_base).saturating_sub(u_reg))
        } else {
            return None;
        };
        let packed = self.host_word(RootType::Other(emit::shader::USER_PROMOTED_SRV_SHIFTS), 0, 0);
        let c = self.cur;
        Some(if k == 0 {
            let m3 = self.s.m.i32(3);
            let two = self.s.m.i32(2);
            let lo = self.s.m.bin(c, Bin::And, packed, m3);
            self.s.m.bin(c, Bin::Shl, lo, two)
        } else if k == 1 {
            let m12 = self.s.m.i32(12);
            self.s.m.bin(c, Bin::And, packed, m12)
        } else {
            let s = self.s.m.i32(2 * k - 2);
            let m12 = self.s.m.i32(12);
            let r = self.s.m.bin(c, Bin::LShr, packed, s);
            self.s.m.bin(c, Bin::And, r, m12)
        })
    }

    /// A table list's word with the packed shift taken off (the hooks in
    /// [`Self::listed`], [`Self::in_heap`] and [`Self::listed_shift`]).
    pub(super) fn table_slot(&mut self, word: V) -> V {
        if !self.promote.packed_shifts {
            return word;
        }
        let mask = self.s.m.i32(emit::shader::TABLE_SLOT_MASK);
        self.s.m.bin(self.cur, Bin::And, word, mask)
    }

    /// The packed shift of a table list's word, where the host packs it
    /// (the hook in [`Self::listed_shift`]).
    pub(super) fn packed_shift(&mut self, src: &Source, word: V) -> Option<V> {
        if !(self.promote.packed_shifts && self.through_tables(src, true)) {
            return None;
        }
        let c = self.cur;
        let s26 = self.s.m.i32(emit::shader::SHIFT_PACK_SHIFT - 2);
        let m12 = self.s.m.i32(12);
        let shifted = self.s.m.bin(c, Bin::LShr, word, s26);
        Some(self.s.m.bin(c, Bin::And, shifted, m12))
    }

    /// Returns the promoted root-SRV register (`>= PROMOTED_SRV_BASE`) if `src`
    /// is a static, wave-uniform constant-offset table buffer SRV selected for promotion.
    fn promoted_srv_reg(&self, src: &Source) -> Option<u8> {
        let Source::Loaded { load, .. } = src else {
            return None;
        };
        if self.x.res.waterfall.loads.contains(load) {
            return None;
        }
        let (slot, dword) = self.table_place(src)?;
        if dword % 8 != 0 {
            return None;
        }
        self.promote.srvs.get(&(slot, dword / 8)).map(|&(t_reg, _)| t_reg)
    }

    /// Returns `(t_reg, base_dxil_shape, props1)` if `src` is a static,
    /// wave-uniform table SRV promoted to a Tier-3 1-DWORD root descriptor table
    /// in [`emit::shader::PROMOTED_TABLE_SRV_SPACE`].
    fn promoted_table_srv_info(&self, src: &Source) -> Option<(u8, u8, u32)> {
        let Source::Loaded { load, .. } = src else {
            return None;
        };
        if self.x.res.waterfall.loads.contains(load) {
            return None;
        }
        let (slot, dword) = self.table_place(src)?;
        if dword % 8 != 0 {
            return None;
        }
        self.promote.table_srvs
            .get(&(slot, dword / 8))
            .map(|&(t_reg, encoded_shape, props1)| (t_reg, encoded_shape & 0x7F, props1))
    }

    /// Returns `(u_reg, base_dxil_shape, props1)` if `src` is a static table
    /// texture UAV promoted to a 1-DWORD root descriptor table.
    fn promoted_table_uav_info(&self, src: &Source) -> Option<(u8, u8, u32)> {
        if self.promote.table_uavs.is_empty() {
            return None;
        }
        let Source::Loaded { load, .. } = src else {
            return None;
        };
        if self.x.res.waterfall.loads.contains(load) {
            return None;
        }
        let (slot, dword) = self.table_place(src)?;
        if dword % 8 != 0 {
            return None;
        }
        self.promote.table_uavs
            .get(&(slot, dword / 8))
            .map(|&(u_reg, encoded_shape, props1)| (u_reg, encoded_shape & 0x7F, props1))
    }

    /// The sampler `src` is, as (root parameter, sampler of the table),
    /// when the code loads it from a fixed place of a sampler table with
    /// nothing added to the table's address: sampler `k` is the sixteen
    /// bytes at `16 * k` (the console's sampler descriptor), and its heap
    /// index is the table's own plus `k` ([`Self::heap_index`]).
    fn sampler_place(&self, src: &Source) -> Option<(u8, u32)> {
        let Source::Loaded { load, first } = src else {
            return None;
        };
        if self.x.res.waterfall.loads.contains(load) {
            return None;
        }
        let li: &Inst = &self.x.p.blocks[load.0].insts[load.1];
        let Fields::Smem { soffset, .. } = &li.fields else {
            return None;
        };
        if let Some((slot, dword)) = self.table_place(src) {
            if !matches!(soffset, Operand::Scalar { code: NULL, .. }) {
                return None;
            }
            return (dword % 4 == 0).then_some((slot, dword / 4));
        }
        // Constant-offset `RootType::SamplerHeap` access (base = 0):
        // sentinel `slot = u8::MAX` tells the host to bind from the bound sampler heap at `first`.
        // `a.offset` holds the full resolved byte offset from `SamplerHeap` base (including any
        // constant `s_add` on the base register, immediate `offset`, and constant `soffset`).
        let a = self.scalar.get(load)?;
        if a.dynamic.is_none()
            && self.x.native.layout.get(a.param).map(|p| p.root) == Some(RootType::SamplerHeap)
        {
            let byte_off = a.offset.wrapping_add(4 * u32::from(*first));
            if byte_off.is_multiple_of(16) && byte_off < 0x8000 {
                return Some((u8::MAX, byte_off / 16));
            }
        }
        None
    }

    // Restrict to direct scalar alternatives. Dynamic offsets, lane
    // sources, sampler-heap indices and raw buffer bias stay on the old path.
    fn joined_entry<'t>(&self, src: &'t Source, sampler: bool) -> Option<&'t Source> {
        let (Source::Select { args, .. } | Source::Phi { args, .. }) = src else { return None };
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ENABLED.get_or_init(|| env_switch_on("BEER_JOINED_TABLES")) {
            return None;
        }
        let place = |arm: &Source| {
            let Source::Loaded { load, .. } = arm else { return None };
            let a = self.scalar.get(load)?;
            let Fields::Smem { soffset: Operand::Scalar { code: NULL, .. }, .. } =
                &self.x.p.blocks[load.0].insts[load.1].fields else { return None };
            if self.x.res.waterfall.loads.contains(load) || a.offset % 4 != 0 {
                return None;
            }
            let (slot, dword) = self.table_place(arm)?;
            if sampler {
                self.sampler_place(arm)?;
            } else if dword % 8 != 0 || self.used_kind(arm)?.kind != ResourceType::Srv {
                return None;
            }
            Some((a.param, slot, dword))
        };
        let first = args.first()?;
        let key = place(first)?;
        args[1..].iter().all(|arm| place(arm) == Some(key)).then_some(first)
    }

    /// The table samplers the code names at fixed places, by table: each
    /// sampler's uses (as [`Self::cbv_candidates`] counts them) and whether
    /// they compare; `None` for one used both ways (it stays in the heap,
    /// a sampler register is one kind).
    fn sampler_candidates(&self, depth: Option<&[u32]>) -> BTreeMap<u8, BTreeMap<u32, (u64, Option<bool>)>> {
        let mut tables: BTreeMap<u8, BTreeMap<u32, (u64, Option<bool>)>> = BTreeMap::new();
        for (b, block) in self.x.p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                let Some(&src) = self.descriptors.get(&((b, i), true)) else {
                    continue;
                };
                let src = self.joined_entry(src, true).unwrap_or(src);
                let Some((slot, k)) = self.sampler_place(src) else {
                    continue;
                };
                let cmp = matches!(inst.name(), "image_sample_c" | "image_sample_c_cl" | "image_sample_c_lz");
                let e = tables.entry(slot).or_default().entry(k).or_insert((0, Some(cmp)));
                e.0 = e.0.saturating_add(use_weight_at(depth, b));
                if e.1 != Some(cmp) {
                    e.1 = None;
                }
            }
        }
        tables
    }

    /// The table places every use of which stores to or loads from one
    /// kind of texture through unordered access at a fixed place of a
    /// table: their uses (as [`Self::cbv_candidates`] counts them), their
    /// DXIL shape and second property word. Not an atomic, not a place
    /// read as numbers, not a place with another use. In place order.
    fn table_uav_candidates(&self, depth: Option<&[u32]>, allow_raw: bool) -> Vec<((u8, u32), (u64, (u8, u32)))> {
        let mut stats: BTreeMap<(u8, u32), (u64, (u8, u32))> = BTreeMap::new();
        let mut banned: HashSet<(u8, u32)> = HashSet::new();
        for &(slot, dword) in &self.halves_only {
            if dword % 8 == 0 {
                banned.insert((slot, dword / 8));
            }
        }
        let ban_leaves = |src: &Source, banned: &mut HashSet<(u8, u32)>| {
            for leaf in src.leaves() {
                if let Some((slot, dword)) = self.table_place(leaf)
                    && dword % 8 == 0
                {
                    banned.insert((slot, dword / 8));
                }
            }
        };
        for (&load_site, _) in &self.scalar {
            let load_inst = &self.x.p.blocks[load_site.0].insts[load_site.1];
            if self.read_as_numbers(load_site, load_inst) {
                for first in (0u8..16).step_by(4) {
                    let probe = Source::Loaded { load: load_site, first };
                    if let Some((slot, dword)) = self.table_place(&probe)
                        && dword % 8 == 0
                    {
                        banned.insert((slot, dword / 8));
                    }
                }
            }
        }
        for (b, block) in self.x.p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                let Some(&src) = self.descriptors.get(&((b, i), false)) else {
                    continue;
                };
                let name = inst.name();
                let cand: Option<(u8, u32)> = match &inst.fields {
                    Fields::Image { dim, d16, tfe, lwe, dmask, .. }
                        if !*tfe && !*lwe && !name.starts_with("image_atomic_") =>
                    {
                        let store = name == "image_store";
                        let uav = store || self.used_kind(src).is_some_and(|u| u.kind == ResourceType::Uav);
                        // The shapes a texture UAV has (no cube).
                        let shape = match dim {
                            0 => Some(1u8),
                            1 => Some(2u8),
                            2 => Some(4u8),
                            4 => Some(6u8),
                            5 => Some(7u8),
                            _ => None,
                        };
                        let load = matches!(name, "image_load" | "image_load_mip");
                        match shape {
                            // As `Self::image` annotates each: a store of
                            // four float channels, a load of floats or of
                            // integers, the sizes.
                            Some(shape) if uav && store && *dmask == 0xF => Some((shape, 0x409)),
                            Some(shape) if uav && load => {
                                let int_load = !*d16 && self.image_load_read_as_int(inst);
                                Some((shape, if int_load { 0x405 } else { 0x409 }))
                            }
                            Some(shape) if uav && name == "image_get_resinfo" => Some((shape, 0x409)),
                            _ => None,
                        }
                    }
                    Fields::Buffer {
                        offen,
                        idxen,
                        offset,
                        format,
                        lds,
                        tfe,
                        ..
                    } if !*lds && !*tfe => {
                        let store = name.starts_with("buffer_store_");
                        let atomic = name.starts_with("buffer_atomic_");
                        let is_load = name.starts_with("buffer_load_")
                            || (format.is_some() && name.starts_with("tbuffer_load_format_"));
                        let used = self.used_kind(src);
                        let is_cbv = used.is_some_and(|u| u.kind == ResourceType::Cbv);
                        let uav = !is_cbv && (store || atomic || used.is_some_and(|u| u.kind == ResourceType::Uav));
                        if !uav {
                            None
                        } else {
                            let typed = name.contains("_format_") && format.is_none();
                            if !typed || format.is_some() {
                                // Raw/structured buffer UAV (`RWByteAddressBuffer`, shape 11, props1 0)
                                let stride_ok = !*idxen
                                    || (format.is_none()
                                        && used.is_some_and(|u| {
                                            u.stride == 1 || (u.stride >= 4 && u.stride.is_multiple_of(4))
                                        }));
                                (allow_raw && (store || atomic || is_load) && stride_ok).then_some((11u8, 0u32))
                            } else if format.is_none() && !*offen && *offset == 0 && !atomic {
                                let d16 = name.contains("_format_d16_");
                                let scalar_uint = !d16
                                    && used.is_some_and(|u| {
                                        u.kind == ResourceType::Uav
                                            && emit::by_hash::current_lowering().uint_buffer
                                                == Some((u.user_data, u.table_offset_dwords))
                                            && self
                                                .table_place(src)
                                                .is_some_and(|(_, dword)| dword == u.table_offset_dwords)
                                    });
                                if (store || is_load)
                                    && !d16
                                    && !scalar_uint
                                    && self.half_place(src, inst).is_none()
                                {
                                    Some((10u8, 0x409))
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        }
                    }
                    _ => None,
                };
                if let Some(kind) = cand
                    && let Source::Loaded { load, .. } = src
                    && !self.x.res.waterfall.loads.contains(load)
                    && let Some((slot, dword)) = self.table_place(src)
                    && dword % 8 == 0
                {
                    let key = (slot, dword / 8);
                    let weight = use_weight_at(depth, b);
                    match stats.get_mut(&key) {
                        Some((score, existing)) => {
                            if *existing != kind {
                                banned.insert(key);
                            } else {
                                *score = score.saturating_add(weight);
                            }
                        }
                        None => {
                            stats.insert(key, (weight, kind));
                        }
                    }
                } else {
                    ban_leaves(src, &mut banned);
                }
            }
        }
        stats
            .into_iter()
            .filter(|(k, _)| !banned.contains(k))
            .collect()
    }

    /// The unified resource-binding plan (`BEER_UNIFIED_ABI_PLANNER`,
    /// [`emit::abi`]): the stage's root CBVs, root SRVs, table SRVs (with
    /// their bundle), table UAVs and sampler tables, chosen together under
    /// one root-signature budget by weighted uses per DWORD. Each kind still
    /// answers to its own switch (`BEER_PROMOTE_CBVS`, `BEER_PROMOTE_SRVS`,
    /// `BEER_PROMOTE_TABLE_SRVS`, `BEER_BUNDLE_TABLE_SRVS`,
    /// `BEER_PROMOTE_TABLE_UAVS`, `BEER_PROMOTE_SAMPLERS`).
    fn plan_unified(&mut self) {
        use emit::abi::{self, Candidate, Kind};
        if !promote_bindings_enabled() || PROMOTE_CBVS_DISABLED.get() {
            return;
        }
        let stage = self.x.native.stage;
        // The whole of a compute stage's signature less a margin; of a
        // graphics stage's, its share of a pipeline's (`stage_root_cap`).
        let cap = match stage {
            HwStage::Cs => emit::stage_root_cap(stage) - 4,
            HwStage::Ps | HwStage::Vs | HwStage::Ms => emit::stage_root_cap(stage),
            _ => return,
        };
        let budget = cap.saturating_sub(self.abi_fixed_dwords());
        if budget == 0 {
            return;
        }
        let depth = abi::loop_depths(&self.x.p.blocks);
        let depth = Some(&depth[..]);
        let bounded = emit::by_hash::current_lowering().bounded_scalar_reads;
        let (allow_raw, allow_tex) = self.table_srv_promotion().unwrap_or((false, false));
        let allow_raw = allow_raw && !bounded;
        let mut candidates: Vec<Candidate> = Vec::new();
        // A root CBV moves loads onto NVIDIA's dedicated ULDC constant cache
        // (offloading L1TEX), so weigh it at 4x (2x per DWORD, matching Raw
        // tables); constant-offset root SRVs weigh 3x (1.5x per DWORD).
        if self.cbv_promotion_on() {
            for (place, uses) in self.cbv_candidates(depth) {
                candidates.push(Candidate { place, kind: Kind::Cbv, weight: uses.saturating_mul(4) });
            }
        }
        let mut taken: HashSet<(u8, u32)> = candidates.iter().map(|c| c.place).collect();
        if self.srv_promotion_on() {
            for (place, (uses, max_bytes)) in self.const_srv_candidates(taken.clone(), depth) {
                // Resource length varies per draw. Choose the bounded ABI
                // at translation time, never change an existing root slot.
                static LIMIT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
                let threshold = *LIMIT.get_or_init(|| std::env::var("BEER_BOUNDED_ROOT_BYTES")
                    .ok().and_then(|v| v.parse().ok()).unwrap_or(0));
                let kind = if allow_raw && threshold > 0 && max_bytes >= threshold {
                    Kind::Raw
                } else {
                    Kind::ConstRaw { max_bytes }
                };
                candidates.push(Candidate { place, kind, weight: uses.saturating_mul(3) });
                taken.insert(place);
            }
        }
        if allow_raw || allow_tex {
            for (place, (weight, (shape, props1))) in self.table_srv_candidates(HashSet::new(), depth) {
                if taken.contains(&place) {
                    continue;
                }
                if shape == 11 {
                    if allow_raw {
                        candidates.push(Candidate { place, kind: Kind::Raw, weight });
                    }
                } else if allow_tex {
                    candidates.push(Candidate { place, kind: Kind::View { shape, props1 }, weight });
                }
            }
        }
        // Texture UAVs: compute and pixel stages (elsewhere a UAV needs a
        // feature the code does not declare), not rasterizer-ordered ones,
        // and with the title's root UAVs at most eight registers.
        let root_descriptors = self.x.native.layout.iter().filter(|e| e.root == RootType::Descriptor).count();
        let uavs = if abi::promote_table_uavs() && matches!(stage, HwStage::Cs | HwStage::Ps) && !self.s.ordered_views {
            abi::MOST_UAVS.saturating_sub(root_descriptors)
        } else {
            0
        };
        if uavs > 0 {
            for (place, (weight, (shape, props1))) in self.table_uav_candidates(depth, allow_raw) {
                let w = if shape == 11 { weight.saturating_mul(2) } else { weight };
                candidates.push(Candidate { place, kind: Kind::Uav { shape, props1 }, weight: w });
            }
        }
        // Sampler tables: one candidate a table, from its first named
        // sampler to its last (sixteen at most).
        let sampler_tables = if abi::promote_samplers() { self.sampler_candidates(depth) } else { BTreeMap::new() };
        for (&slot, samplers) in &sampler_tables {
            let kept: Vec<(u32, u64)> = samplers.iter().filter(|(_, v)| v.1.is_some()).map(|(&k, v)| (k, v.0)).collect();
            let (Some(&(first, _)), Some(&(last, _))) = (kept.first(), kept.last()) else {
                continue;
            };
            let count = last - first + 1;
            if count > 64 {
                continue;
            }
            let weight = kept.iter().fold(0u64, |a, k| a.saturating_add(k.1));
            candidates.push(Candidate { place: (slot, first), kind: Kind::Samplers { count: count as u8 }, weight });
        }
        static WEIGHTS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *WEIGHTS.get_or_init(|| env_switch_on("BEER_STAGE_WEIGHTS")) {
            for candidate in &mut candidates {
                candidate.weight = candidate.weight.saturating_mul(abi::stage_weight(stage, candidate.kind));
            }
        }
        let plan = abi::plan(
            &candidates,
            abi::Limits {
                budget,
                bundle: abi::bundle_mode(),
                raw_views: if bounded { 0 } else { abi::RAW_VIEWS },
                raw_tables: allow_raw,
                allow_bundle_raw: matches!(stage, HwStage::Ps | HwStage::Cs),
                uavs,
            },
        );
        debug_assert!(plan.dwords() <= budget);
        for (idx, &place) in plan.cbvs.iter().enumerate() {
            self.promote.cbvs.insert(place, emit::shader::PROMOTED_CBV_BASE + idx as u8);
        }
        for (idx, &(place, max_bytes)) in plan.root_srvs.iter().enumerate() {
            self.promote.srvs.insert(place, (emit::shader::PROMOTED_SRV_BASE + idx as u8, max_bytes.max(16)));
        }
        // Table registers: the raw buffers first (their shift is field
        // `15 - t_reg` of `USER_PROMOTED_SRV_SHIFTS`), then the views with a
        // table each, then the bundle's, consecutive. When `plan.bundle_raw` is
        // set, the bundle starts at `t0` and covers both raw tables and views.
        let mut reg = 0u8;
        if plan.bundle_raw {
            self.promote.bundle_first = Some(0);
        }
        self.promote.raw_uav_shift_base = plan.raw_tables.len() as u8;
        for &place in &plan.raw_tables {
            self.promote.table_srvs.insert(place, (reg, 11, 0));
            reg += 1;
        }
        let encoded = |shape: u8, props1: u32| shape | if props1 == 0x405 { 0x80 } else { 0 };
        for &(place, shape, props1) in &plan.views {
            self.promote.table_srvs.insert(place, (reg, encoded(shape, props1), props1));
            reg += 1;
        }
        if !plan.bundled.is_empty() {
            if !plan.bundle_raw {
                self.promote.bundle_first = Some(reg);
            }
            for &(place, shape, props1) in &plan.bundled {
                self.promote.table_srvs.insert(place, (reg, encoded(shape, props1), props1));
                reg += 1;
            }
        }
        for (idx, &(place, shape, props1)) in plan.uavs.iter().enumerate() {
            let enc = if shape == 11 { 11 } else { encoded(shape, props1) };
            self.promote.table_uavs.insert(place, (idx as u8, enc, props1));
        }
        let mut s_reg = 0u8;
        for &((slot, first), count) in &plan.samplers {
            if u32::from(s_reg) + u32::from(count) > 128 {
                break;
            }
            for (&k, &(_, cmp)) in &sampler_tables[&slot] {
                if let Some(cmp) = cmp
                    && k >= first
                    && k - first < u32::from(count)
                {
                    self.promote.samplers.insert((slot, k), (s_reg + (k - first) as u8, cmp));
                }
            }
            self.promote.sampler_tables.push((s_reg, slot, first, count));
            s_reg += count;
        }
    }

    /// Selects static, wave-uniform read-only table SRVs (dynamic-offset raw
    /// buffers, textures, and typed float4 buffers) to promote to Tier-3 1-DWORD
    /// root descriptor tables (`t0..` in `PROMOTED_TABLE_SRV_SPACE`) within the
    /// remaining root-signature budget after Tier-1 CBVs and Tier-2 root SRVs.
    fn plan_promoted_table_srvs(&self) -> BTreeMap<(u8, u32), (u8, u8, u32)> {
        let Some((allow_raw, allow_tex)) = self.table_srv_promotion() else {
            return BTreeMap::new();
        };
        let stage = self.x.native.stage;
        let base_dw = self.abi_fixed_dwords()
            + (self.promote.cbvs.len() as u32) * 2
            + (self.promote.srvs.len() as u32) * 2;
        let max_promoted = match stage {
            HwStage::Cs => 20.min(58u32.saturating_sub(base_dw)) as usize,
            HwStage::Ps => 12.min(34u32.saturating_sub(base_dw)) as usize,
            HwStage::Vs | HwStage::Ms => 6.min(24u32.saturating_sub(base_dw)) as usize,
            _ => 0,
        };
        if max_promoted == 0 {
            return BTreeMap::new();
        }
        let max_raw_promoted = if allow_raw && !emit::by_hash::current_lowering().bounded_scalar_reads {
            16usize.saturating_sub(self.promote.srvs.len())
        } else {
            0
        };
        let banned: HashSet<(u8, u32)> = self
            .promote.cbvs
            .keys()
            .chain(self.promote.srvs.keys())
            .copied()
            .collect();
        let mut ranked: Vec<((u8, u32), (u64, (u8, u32)))> = self
            .table_srv_candidates(banned, None)
            .into_iter()
            .filter(|(_, (_, (shape, _)))| (*shape == 11 && max_raw_promoted > 0) || (*shape != 11 && allow_tex))
            .collect();
        ranked.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(&b.0)));

        let mut picked_raw: Vec<((u8, u32), u8, u32)> = Vec::new();
        let mut picked_tex: Vec<((u8, u32), u8, u32)> = Vec::new();
        for (place, (_, (shape, props1))) in ranked {
            if picked_raw.len() + picked_tex.len() >= max_promoted {
                break;
            }
            if shape == 11 {
                if picked_raw.len() >= max_raw_promoted {
                    continue;
                }
                picked_raw.push((place, shape, props1));
            } else {
                picked_tex.push((place, shape, props1));
            }
        }

        let mut out = BTreeMap::new();
        let mut next_reg = 0u8;
        for (place, shape, props1) in picked_raw.into_iter().chain(picked_tex) {
            let encoded_shape = shape | if props1 == 0x405 { 0x80 } else { 0 };
            out.insert(place, (next_reg, encoded_shape, props1));
            next_reg += 1;
        }
        out
    }

    /// The root-signature DWORDs the stage takes before any promoted
    /// binding, as the planners estimate them: its user data (with room for
    /// `USER_PROMOTED_SRV_SHIFTS`), its root descriptors, the host's own
    /// root SRVs (`t252`, `t253`, `t255`), title memory by address, the
    /// ray-tracing structures, a graphics stage's `USER_ZERO`, and what a
    /// stage that passed its cap must give back ([`ABI_SHRINK`]).
    fn abi_fixed_dwords(&self) -> u32 {
        let stage = self.x.native.stage;
        let first = self.user_first();
        let ud_raw = self
            .x
            .native
            .layout
            .iter()
            .map(|e| u32::from(e.user_data) + e.sgprs)
            .max()
            .unwrap_or(0)
            .saturating_sub(first);
        // Reserve room inside `b0` for `USER_PROMOTED_SRV_SHIFTS` (1 dword) and,
        // on NVIDIA graphics stages, `USER_ZERO` (1 dword), rounded up to the
        // 4-dword CBV granularity. (`USER_ZERO` lives in `b0`, not a separate
        // root parameter.)
        let extra_ud = 1 + u32::from(user_zero_wanted(stage));
        let ud_with_host = (ud_raw + extra_ud).next_multiple_of(4).min(32);
        // Count only root descriptors that this stage actually references (the
        // shared pass layout often declares unused descriptors).
        let root_desc_dw = self
            .x
            .native
            .layout
            .iter()
            .enumerate()
            .filter(|&(param, e)| {
                e.root == RootType::Descriptor
                    && (self
                        .x
                        .native
                        .used
                        .iter()
                        .any(|u| u.root == RootType::Descriptor && u.user_data == e.user_data)
                        || self.descriptors.values().any(|s| {
                            s.leaves()
                                .into_iter()
                                .any(|l| matches!(l, Source::Built { address, .. } if address.param == param))
                        }))
            })
            .count() as u32
            * 2;
        // `t253` (SLOT_SHIFTS) and `t255` (SLOT_STRIDES) are only emitted when a
        // buffer/smem instruction accesses a non-table ResourceHeap descriptor.
        let uses_heap_buf = self.x.p.blocks.iter().enumerate().any(|(b, block)| {
            block.insts.iter().enumerate().any(|(i, inst)| {
                matches!(&inst.fields, Fields::Smem { .. } | Fields::Buffer { .. })
                    && self.descriptors.get(&((b, i), false)).is_some_and(|src| {
                        src.leaves().into_iter().any(|l| {
                            matches!(l, Source::Fetched { .. } | Source::Lanes { .. } | Source::LanePhi { .. })
                        })
                    })
            })
        });
        let sys_dw = if self.promote.packed_shifts && !uses_heap_buf {
            1
        } else if self.promote.packed_shifts {
            // t252 (1) + t255 SLOT_STRIDES (2); packed shifts avoid t253 on most stages
            3
        } else if uses_heap_buf {
            // t252 (1) + t253 (2) + t255 SLOT_STRIDES (2)
            5
        } else {
            3
        };
        let has_mem = self.scalar.values().any(|a| a.param == MEMORY);
        let mem_dw = if has_mem { 4 } else { 0 };
        let rt_dw = if emit::sites::listed(emit::by_hash::current_hash()) { 6 } else { 0 };
        ud_with_host
            + root_desc_dw
            + sys_dw
            + mem_dw
            + rt_dw
            + ABI_SHRINK.get()
    }

    /// Whether `BEER_PROMOTE_TABLE_SRVS` promotes this stage's table SRVs
    /// to root descriptor tables, as (raw buffers, textures and typed
    /// buffers); default on; `0`/`off`, `raw`, `tex`, `cs`, `ps` or a list
    /// of hashes.
    fn table_srv_promotion(&self) -> Option<(bool, bool)> {
        enum Mode {
            Off,
            All,
            RawOnly,
            TexOnly,
            Cs,
            Ps,
            Hashes(Vec<u64>),
        }
        static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
        let mode = MODE.get_or_init(|| {
            let Ok(raw) = std::env::var("BEER_PROMOTE_TABLE_SRVS") else {
                return Mode::All;
            };
            let s = raw.trim();
            if s.is_empty() || s == "1" || s.eq_ignore_ascii_case("all") {
                Mode::All
            } else if s == "0" || s.eq_ignore_ascii_case("off") {
                Mode::Off
            } else if s.eq_ignore_ascii_case("raw") {
                Mode::RawOnly
            } else if s.eq_ignore_ascii_case("tex") {
                Mode::TexOnly
            } else if s.eq_ignore_ascii_case("cs") {
                Mode::Cs
            } else if s.eq_ignore_ascii_case("ps") {
                Mode::Ps
            } else {
                let hashes: Vec<u64> = s
                    .split(',')
                    .filter_map(|p| u64::from_str_radix(p.trim().trim_start_matches("0x"), 16).ok())
                    .collect();
                if hashes.is_empty() { Mode::Off } else { Mode::Hashes(hashes) }
            }
        });
        if !promote_bindings_enabled() || PROMOTE_CBVS_DISABLED.get() {
            return None;
        }
        let stage = self.x.native.stage;
        let any = matches!(stage, HwStage::Cs | HwStage::Ps | HwStage::Vs | HwStage::Ms);
        match mode {
            Mode::Off => None,
            Mode::All => any.then_some((true, true)),
            Mode::RawOnly => any.then_some((true, false)),
            Mode::TexOnly => any.then_some((false, true)),
            Mode::Cs => (stage == HwStage::Cs).then_some((true, true)),
            Mode::Ps => (stage == HwStage::Ps).then_some((true, true)),
            Mode::Hashes(hs) => hs.contains(&emit::by_hash::current_hash()).then_some((true, true)),
        }
    }

    /// The table places every use of which reads one kind of SRV at a fixed
    /// place of a table (see [`Self::plan_promoted_table_srvs`]), less
    /// `banned`: their uses (a raw buffer's count twice; as
    /// [`Self::cbv_candidates`] counts them), their DXIL shape and second
    /// property word. In place order.
    fn table_srv_candidates(
        &self,
        mut banned: HashSet<(u8, u32)>,
        depth: Option<&[u32]>,
    ) -> Vec<((u8, u32), (u64, (u8, u32)))> {
        // `(score, (shape, props1))` per `(table_slot, entry)`.
        let mut stats: BTreeMap<(u8, u32), (u64, (u8, u32))> = BTreeMap::new();
        for &(slot, dword) in &self.halves_only {
            if dword % 8 == 0 {
                banned.insert((slot, dword / 8));
            }
        }
        let ban_leaves = |src: &Source, banned: &mut HashSet<(u8, u32)>| {
            for leaf in src.leaves() {
                if let Some((slot, dword)) = self.table_place(leaf)
                    && dword % 8 == 0
                {
                    banned.insert((slot, dword / 8));
                }
            }
        };
        // Ban any descriptor load whose dwords are read as numbers (`getDimensions`/size).
        for (&load_site, _) in &self.scalar {
            let load_inst = &self.x.p.blocks[load_site.0].insts[load_site.1];
            if self.read_as_numbers(load_site, load_inst) {
                for first in (0u8..16).step_by(4) {
                    let probe = Source::Loaded { load: load_site, first };
                    if let Some((slot, dword)) = self.table_place(&probe)
                        && dword % 8 == 0
                    {
                        banned.insert((slot, dword / 8));
                    }
                }
            }
        }

        for (b, block) in self.x.p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                let site = (b, i);
                let Some(&src) = self.descriptors.get(&(site, false)) else {
                    continue;
                };
                let src = if matches!(&inst.fields, Fields::Image { .. }) {
                    self.joined_entry(src, false).unwrap_or(src)
                } else {
                    src
                };
                let used = self.used_kind(src);
                let name = inst.name();
                let cand: Option<(u8, u32, u64)> = match &inst.fields {
                    Fields::Smem { .. }
                        if name.starts_with("s_buffer_load_dword")
                            && used.is_some_and(|u| u.kind == ResourceType::Srv) =>
                    {
                        Some((11, 0, 2))
                    }
                    Fields::Buffer {
                        offset,
                        offen,
                        idxen,
                        format,
                        lds,
                        tfe,
                        ..
                    } if !*lds && !*tfe && used.is_some_and(|u| u.kind == ResourceType::Srv) => {
                        let store = name.starts_with("buffer_store_");
                        let atomic = name.starts_with("buffer_atomic_");
                        let d16 = name.starts_with("buffer_") && name.contains("_format_d16_");
                        let typed = name.contains("_format_") && format.is_none();
                        let is_load = name.starts_with("buffer_load_")
                            || (format.is_some() && name.starts_with("tbuffer_load_format_"));
                        if !store && !atomic && is_load {
                            let u = used.unwrap();
                            if !typed || format.is_some() {
                                let stride_ok = !*idxen
                                    || (format.is_none()
                                        && (u.stride == 1 || (u.stride >= 4 && u.stride.is_multiple_of(4))));
                                stride_ok.then_some((11, 0, 2))
                            } else if !d16 && !*offen && *offset == 0 {
                                Some((10, 0x409, 1))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                    Fields::Image {
                        dim,
                        d16,
                        tfe,
                        lwe,
                        ..
                    } if !*tfe
                        && !*lwe
                        && !name.starts_with("image_store")
                        && !name.starts_with("image_atomic_")
                        && used.is_some_and(|u| u.kind == ResourceType::Srv) =>
                    {
                        let shape = match dim {
                            0 => Some(1u8),
                            1 => Some(2u8),
                            2 => Some(4u8),
                            3 if name.starts_with("image_sample")
                                || name.starts_with("image_gather")
                                || name == "image_get_resinfo" =>
                            {
                                Some(5u8)
                            }
                            4 => Some(6u8),
                            5 => Some(7u8),
                            _ => None,
                        };
                        let sample = matches!(
                            name,
                            "image_sample"
                                | "image_sample_o"
                                | "image_sample_cl"
                                | "image_sample_lz"
                                | "image_sample_l"
                                | "image_sample_lz_o"
                                | "image_sample_b"
                                | "image_sample_b_cl"
                                | "image_sample_c_lz"
                                | "image_sample_d"
                                | "image_sample_d_cl"
                                | "image_get_lod"
                                | "image_sample_c"
                                | "image_sample_c_cl"
                                | "image_gather4"
                                | "image_gather4_lz"
                                | "image_gather4_lz_o"
                                | "image_gather4_l"
                                | "image_gather4_l_o"
                        );
                        let valid_op = sample
                            || matches!(name, "image_load" | "image_load_mip" | "image_get_resinfo");
                        if let Some(shape) = shape
                            && valid_op
                        {
                            let int_load = !sample
                                && !*d16
                                && matches!(name, "image_load" | "image_load_mip")
                                && self.image_load_read_as_int(inst);
                            let props1 = if int_load { 0x405u32 } else { 0x409u32 };
                            Some((shape, props1, 1))
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some((shape, props1, weight)) = cand
                    && let Source::Loaded { load, .. } = src
                    && !self.x.res.waterfall.loads.contains(load)
                    && let Some((slot, dword)) = self.table_place(src)
                    && dword % 8 == 0
                {
                    let key = (slot, dword / 8);
                    let weight = weight.saturating_mul(use_weight_at(depth, b));
                    match stats.get_mut(&key) {
                        Some((score, existing)) => {
                            if *existing != (shape, props1) {
                                banned.insert(key);
                            } else {
                                *score = score.saturating_add(weight);
                            }
                        }
                        None => {
                            stats.insert(key, (weight, (shape, props1)));
                        }
                    }
                } else {
                    ban_leaves(src, &mut banned);
                }
            }
        }

        stats
            .into_iter()
            .filter(|(k, _)| !banned.contains(k))
            .collect()
    }

    /// Selects static read-only constant-offset table buffer SRVs to promote to
    /// native D3D12 root SRVs (`t128+` in `ROOT_CBV_SPACE`) within the remaining
    /// root-signature budget after [`Self::plan_promoted_cbvs`].
    fn plan_promoted_srvs(&self) -> BTreeMap<(u8, u32), (u8, u32)> {
        if !self.srv_promotion_on() {
            return BTreeMap::new();
        }
        let stage = self.x.native.stage;
        let ud_est = self
            .x
            .native
            .layout
            .iter()
            .map(|e| u32::from(e.user_data) + e.sgprs)
            .max()
            .unwrap_or(0)
            .min(24)
            .next_multiple_of(4);
        // Reserve up to 4 DWORDs in b0 for adding USER_PROMOTED_SRV_SHIFTS (rounded to 4).
        let ud_with_shift = (ud_est + 4).min(28);
        let root_desc_dw = self
            .x
            .native
            .layout
            .iter()
            .filter(|e| e.root == RootType::Descriptor)
            .count() as u32
            * 2;
        let has_heap = self
            .x
            .native
            .layout
            .iter()
            .any(|e| e.root == RootType::ResourceHeap);
        let sys_dw = if self.promote.packed_shifts && !has_heap { 1 } else { 3 };
        let cbv_dw = (self.promote.cbvs.len() as u32) * 2;
        let base_dw = ud_with_shift
            + root_desc_dw
            + sys_dw
            + cbv_dw
            + if stage == HwStage::Cs { 0 } else { 1 }
            + ABI_SHRINK.get();
        let max_promoted = match stage {
            HwStage::Cs => 12.min((60u32.saturating_sub(base_dw)) / 2) as usize,
            HwStage::Ps => 6.min((36u32.saturating_sub(base_dw)) / 2) as usize,
            HwStage::Vs | HwStage::Ms => 3.min((28u32.saturating_sub(base_dw)) / 2) as usize,
            _ => 0,
        };
        if max_promoted == 0 {
            return BTreeMap::new();
        }
        let mut ranked = self.const_srv_candidates(self.promote.cbvs.keys().copied().collect(), None);
        ranked.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(max_promoted);
        ranked
            .into_iter()
            .enumerate()
            .map(|(idx, (place, (_, max_bytes)))| {
                (place, (emit::shader::PROMOTED_SRV_BASE + idx as u8, max_bytes.max(16)))
            })
            .collect()
    }

    /// Whether `BEER_PROMOTE_SRVS` promotes this stage's constant-offset
    /// table buffers to root SRVs (default on; `0`/`off`, `cs`, `ps` or a
    /// list of hashes). Never under `bounded_scalar_reads`.
    fn srv_promotion_on(&self) -> bool {
        enum Mode {
            Off,
            All,
            Cs,
            Ps,
            Hashes(Vec<u64>),
        }
        static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
        let mode = MODE.get_or_init(|| {
            let Ok(raw) = std::env::var("BEER_PROMOTE_SRVS") else {
                return Mode::All;
            };
            let s = raw.trim();
            if s.is_empty() || s == "1" || s.eq_ignore_ascii_case("all") {
                Mode::All
            } else if s == "0" || s.eq_ignore_ascii_case("off") {
                Mode::Off
            } else if s.eq_ignore_ascii_case("cs") {
                Mode::Cs
            } else if s.eq_ignore_ascii_case("ps") {
                Mode::Ps
            } else {
                let hashes: Vec<u64> = s
                    .split(',')
                    .filter_map(|p| u64::from_str_radix(p.trim().trim_start_matches("0x"), 16).ok())
                    .collect();
                if hashes.is_empty() { Mode::Off } else { Mode::Hashes(hashes) }
            }
        });
        if !promote_bindings_enabled()
            || PROMOTE_CBVS_DISABLED.get()
            || emit::by_hash::current_lowering().bounded_scalar_reads
        {
            return false;
        }
        let stage = self.x.native.stage;
        match mode {
            Mode::Off => false,
            Mode::All => matches!(stage, HwStage::Cs | HwStage::Ps | HwStage::Vs | HwStage::Ms),
            Mode::Cs => stage == HwStage::Cs,
            Mode::Ps => stage == HwStage::Ps,
            Mode::Hashes(hs) => hs.contains(&emit::by_hash::current_hash()),
        }
    }

    /// The table places every use of which is a dword load of a raw buffer
    /// SRV at a fixed offset (see [`Self::plan_promoted_srvs`]), less
    /// `banned`: their uses (as [`Self::cbv_candidates`] counts them) and
    /// the end of their reads in bytes. In place order.
    fn const_srv_candidates(
        &self,
        mut banned: HashSet<(u8, u32)>,
        depth: Option<&[u32]>,
    ) -> Vec<((u8, u32), (u64, u32))> {
        const MAX_CONST_SRV_BYTES: u32 = 0x1_0000;
        // `(use_count, max_end_bytes)` per `(table_slot, entry)`.
        let mut stats: BTreeMap<(u8, u32), (u64, u32)> = BTreeMap::new();
        for &(slot, dword) in &self.halves_only {
            if dword % 8 == 0 {
                banned.insert((slot, dword / 8));
            }
        }
        let ban_leaves = |src: &Source, banned: &mut HashSet<(u8, u32)>| {
            for leaf in src.leaves() {
                if let Some((slot, dword)) = self.table_place(leaf)
                    && dword % 8 == 0
                {
                    banned.insert((slot, dword / 8));
                }
            }
        };

        // Ban any descriptor load whose dwords are read as numbers (`getDimensions`).
        for (&load_site, _) in &self.scalar {
            let load_inst = &self.x.p.blocks[load_site.0].insts[load_site.1];
            if self.read_as_numbers(load_site, load_inst) {
                for first in (0u8..16).step_by(4) {
                    let probe = Source::Loaded { load: load_site, first };
                    if let Some((slot, dword)) = self.table_place(&probe)
                        && dword % 8 == 0
                    {
                        banned.insert((slot, dword / 8));
                    }
                }
            }
        }

        for (b, block) in self.x.p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                let site = (b, i);
                let Some(&src) = self.descriptors.get(&(site, false)) else {
                    continue;
                };
                let const_srv_end = match &inst.fields {
                    Fields::Smem { offset, soffset, .. }
                        if matches!(soffset, Operand::Scalar { code: NULL, .. })
                            && *offset >= 0
                            && (*offset as u32) % 4 == 0
                            && self.used_kind(src).is_some_and(|u| u.kind == ResourceType::Srv) =>
                    {
                        let count = match inst.name().strip_prefix("s_buffer_load_dword") {
                            Some("") => Some(1u32),
                            Some("x2") => Some(2),
                            Some("x4") => Some(4),
                            Some("x8") => Some(8),
                            Some("x16") => Some(16),
                            _ => None,
                        };
                        count
                            .and_then(|c| (*offset as u32).checked_add(4 * c))
                            .filter(|&end| end > 0 && end <= MAX_CONST_SRV_BYTES)
                    }
                    Fields::Buffer {
                        soffset,
                        offset,
                        offen: false,
                        idxen: false,
                        format: None,
                        lds: false,
                        tfe: false,
                        ..
                    } if matches!(
                        soffset,
                        Operand::Scalar { code: NULL, .. } | Operand::Const(128)
                    ) && u32::from(*offset) % 4 == 0
                        && self.used_kind(src).is_some_and(|u| u.kind == ResourceType::Srv) =>
                    {
                        let count = match inst.name().strip_prefix("buffer_load_dword") {
                            Some("") => Some(1u32),
                            Some("x2") => Some(2),
                            Some("x3") => Some(3),
                            Some("x4") => Some(4),
                            _ => None,
                        };
                        count
                            .and_then(|c| u32::from(*offset).checked_add(4 * c))
                            .filter(|&end| end > 0 && end <= MAX_CONST_SRV_BYTES)
                    }
                    _ => None,
                };
                if let Some(end) = const_srv_end
                    && let Source::Loaded { load, .. } = src
                    && !self.x.res.waterfall.loads.contains(load)
                    && let Some((slot, dword)) = self.table_place(src)
                    && dword % 8 == 0
                {
                    let e = stats.entry((slot, dword / 8)).or_insert((0, 0));
                    e.0 += use_weight_at(depth, b);
                    e.1 = e.1.max(end);
                } else {
                    ban_leaves(src, &mut banned);
                }
            }
        }

        stats
            .into_iter()
            .filter(|(k, _)| !banned.contains(k))
            .collect()
    }

    /// Returns the promoted root-CBV register (`>= PROMOTED_CBV_BASE`) if `src`
    /// is a static, wave-uniform table CBV selected for promotion.
    fn promoted_cbv_reg(&self, src: &Source) -> Option<u8> {
        let Source::Loaded { load, .. } = src else {
            return None;
        };
        if self.x.res.waterfall.loads.contains(load) {
            return None;
        }
        let (slot, dword) = self.table_place(src)?;
        if dword % 8 != 0 {
            return None;
        }
        self.promote.cbvs.get(&(slot, dword / 8)).copied()
    }

    /// Whether table lists carry their views' shifts in their words: never
    /// here. The host would have to pack them while it builds every table
    /// list, the work of every draw whatever the switch; the shifts are read
    /// from `t<SLOT_SHIFTS>` as without direct bindings.
    fn packed_shifts_enabled() -> bool {
        false
    }

    /// Selects static, proven-CBV descriptor-table slots to promote to native
    /// D3D12 root CBVs (`b128+` in `ROOT_CBV_SPACE`) under `BEER_PROMOTE_CBVS`
    /// (default ON; disable with `BEER_PROMOTE_CBVS=0`).
    fn plan_promoted_cbvs(&self) -> BTreeMap<(u8, u32), u8> {
        if !self.cbv_promotion_on() {
            return BTreeMap::new();
        }
        let stage = self.x.native.stage;
        let ud_est = self
            .x
            .native
            .layout
            .iter()
            .map(|e| u32::from(e.user_data) + e.sgprs)
            .max()
            .unwrap_or(0)
            .min(24)
            .next_multiple_of(4);
        let root_desc_dw = self
            .x
            .native
            .layout
            .iter()
            .filter(|e| e.root == RootType::Descriptor)
            .count() as u32
            * 2;
        let has_heap = self
            .x
            .native
            .layout
            .iter()
            .any(|e| e.root == RootType::ResourceHeap);
        let sys_dw = if self.promote.packed_shifts && !has_heap { 1 } else { 3 };
        let base_dw = ud_est + root_desc_dw + sys_dw + if stage == HwStage::Cs { 0 } else { 1 } + ABI_SHRINK.get();
        let max_promoted = match stage {
            HwStage::Cs => 14.min((60u32.saturating_sub(base_dw)) / 2) as usize,
            HwStage::Ps => 8.min((36u32.saturating_sub(base_dw)) / 2) as usize,
            HwStage::Vs | HwStage::Ms => 3.min((28u32.saturating_sub(base_dw)) / 2) as usize,
            _ => 0,
        };
        if max_promoted == 0 {
            return BTreeMap::new();
        }
        let mut ranked = self.cbv_candidates(None);
        // Promote the most heavily read CBVs first; tie-break deterministically.
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(max_promoted);
        ranked
            .into_iter()
            .enumerate()
            .map(|(idx, (place, _))| (place, emit::shader::PROMOTED_CBV_BASE + idx as u8))
            .collect()
    }

    /// Whether `BEER_PROMOTE_CBVS` promotes this stage's table constant
    /// buffers (default on; `0`/`off`, `cs`, `ps` or a list of hashes).
    fn cbv_promotion_on(&self) -> bool {
        enum Mode {
            Off,
            All,
            Cs,
            Ps,
            Hashes(Vec<u64>),
        }
        static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
        let mode = MODE.get_or_init(|| {
            let Ok(raw) = std::env::var("BEER_PROMOTE_CBVS") else {
                return Mode::All;
            };
            let s = raw.trim();
            if s.is_empty() || s == "1" || s.eq_ignore_ascii_case("all") {
                Mode::All
            } else if s == "0" || s.eq_ignore_ascii_case("off") {
                Mode::Off
            } else if s.eq_ignore_ascii_case("cs") {
                Mode::Cs
            } else if s.eq_ignore_ascii_case("ps") {
                Mode::Ps
            } else {
                let hashes: Vec<u64> = s
                    .split(',')
                    .filter_map(|p| u64::from_str_radix(p.trim().trim_start_matches("0x"), 16).ok())
                    .collect();
                if hashes.is_empty() { Mode::Off } else { Mode::Hashes(hashes) }
            }
        });
        if !promote_bindings_enabled() || PROMOTE_CBVS_DISABLED.get() {
            return false;
        }
        let stage = self.x.native.stage;
        match mode {
            Mode::Off => false,
            Mode::All => matches!(stage, HwStage::Cs | HwStage::Ps | HwStage::Vs | HwStage::Ms),
            Mode::Cs => stage == HwStage::Cs,
            Mode::Ps => stage == HwStage::Ps,
            Mode::Hashes(hs) => hs.contains(&emit::by_hash::current_hash()),
        }
    }

    /// The table places every use of which is a read of a constant buffer
    /// at a fixed place of a table, with their uses: each use one, or
    /// (`depth`: the blocks' loop depths) its [`emit::abi::use_weight`].
    /// In place order.
    fn cbv_candidates(&self, depth: Option<&[u32]>) -> Vec<((u8, u32), u64)> {
        let mut counts: BTreeMap<(u8, u32), u64> = BTreeMap::new();
        let mut banned: HashSet<(u8, u32)> = HashSet::new();
        let ban_leaves = |src: &Source, banned: &mut HashSet<(u8, u32)>| {
            for leaf in src.leaves() {
                if let Some((slot, dword)) = self.table_place(leaf)
                    && dword % 8 == 0
                {
                    banned.insert((slot, dword / 8));
                }
            }
        };

        for (b, block) in self.x.p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                let site = (b, i);
                let Some(&src) = self.descriptors.get(&(site, false)) else {
                    continue;
                };
                let cbv_read = match &inst.fields {
                    Fields::Smem { .. } => {
                        self.used_kind(src).is_some_and(|u| u.kind == ResourceType::Cbv)
                    }
                    Fields::Buffer { .. } => {
                        let name = inst.name();
                        let typed = name.contains("_format_");
                        let is_load = name.contains("_load_");
                        !typed
                            && is_load
                            && self.used_kind(src).is_some_and(|u| u.kind == ResourceType::Cbv)
                    }
                    _ => false,
                };
                if cbv_read {
                    if let Source::Loaded { load, .. } = src
                        && !self.x.res.waterfall.loads.contains(load)
                        && let Some((slot, dword)) = self.table_place(src)
                        && dword % 8 == 0
                    {
                        *counts.entry((slot, dword / 8)).or_insert(0) += use_weight_at(depth, b);
                    } else {
                        ban_leaves(src, &mut banned);
                    }
                } else {
                    ban_leaves(src, &mut banned);
                }
            }
        }

        counts
            .into_iter()
            .filter(|(k, _)| !banned.contains(k))
            .collect()
    }
}
