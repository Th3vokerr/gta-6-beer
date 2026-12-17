//! Work skipped where no lane needs it (`BEER_SKIP_IDLE_WAVES`): a costly cone of pure
//! arithmetic and explicit-level reads whose only use is one side of a `select` (a light's,
//! a shadow's or a material's term, picked or dropped per lane) moves into a branch of its
//! own, and the select becomes a phi at the join.
//!
//! - On a condition that is one value in every lane of a host wave ([`WaveUniform`]), the
//!   branch is on the condition itself: a wave that drops the term skips it. Only on
//!   NVIDIA's hosts, as the analysis was checked there.
//! - On any other condition (compute programs only), the branch is on `waveAnyTrue` of the
//!   side wanted, and inside it the select stays as it was, per lane: a wave none of whose
//!   lanes wants the term skips it, a mixed wave computes it and picks it per lane as before.
//!
//! What moves: arithmetic, conversions, compares, explicit-level texture reads and buffer
//! reads, handles. What stops the search (and never moves): stores, atomics, barriers, wave
//! and quad operations, derivatives, implicit-level samples, discards and anything unknown,
//! so each value is the one it was in every lane that uses it.

use super::{
    Attr, Bin, Const, Effect, FxHashMap, Module, Op, Term, TypeDef, V, for_each_operand, successors,
};

/// Weighted cost thresholds for hoisting a cone into a branch on a uniform condition.
const UNIFORM_MIN_COST: u32 = 16;
const UNIFORM_MIN_PURE_INSTS: usize = 10;
/// The same for a branch on `waveAnyTrue`, which costs the vote.
const WAVE_SKIP_MIN_COST: u32 = 24;
const WAVE_SKIP_MIN_PURE_INSTS: usize = 18;
const MAX_GROUP_SELECTS: usize = 16;
const MAX_SCAN_BACK: usize = 192;
const MAX_GATES_PER_SHADER: usize = 16;
const MAX_BLOCKS_FOR_GATING: usize = 2048;

/// What [`Module::wave_uniformity`] proved: the values that are one value in every lane of
/// a host wave that computes them together, and where that still holds of the lanes that
/// read them.
pub(super) struct WaveUniform {
    /// By instruction: one value in every lane that runs the instruction at the same time.
    pub(super) uni: Vec<bool>,
    /// By instruction: its block (`usize::MAX`: in none).
    pub(super) block_of: Vec<usize>,
    /// By block: the loops (indices of `apart`) it is in.
    pub(super) loops_of: Vec<Vec<u32>>,
    /// By loop: its blocks.
    pub(super) loops: Vec<Vec<bool>>,
    /// By loop: its lanes may go round it or leave it apart (a branch in it is on a
    /// condition the lanes do not share).
    pub(super) apart: Vec<bool>,
}

impl WaveUniform {
    /// Whether a value made in block `made` is, in block `read`, the value each lane there
    /// made at the same time: not when `made` is in a loop that `read` is outside of and that
    /// the lanes may go round apart.
    pub(super) fn together(&self, made: usize, read: usize) -> bool {
        made == read
            || made == usize::MAX
            || read == usize::MAX
            || !self.loops_of[made].iter().any(|&l| self.apart[l as usize] && !self.loops[l as usize][read])
    }

    /// Whether `v` is one value in every lane of a wave that reads it in block `read`.
    pub(super) fn at(&self, v: V, read: usize) -> bool {
        match v {
            V::Const(_) | V::Global(_) | V::Func(_) => true,
            V::Inst(i) => self.uni[i as usize] && self.together(self.block_of[i as usize], read),
        }
    }
}

/// One branch to make: the selects `start..end` of a block on `condition`, the side
/// `take_true` wanted, and the instructions that move into the branch.
struct Gate {
    condition: V,
    take_true: bool,
    /// `condition` differs between lanes: the branch is on `waveAnyTrue`, the selects stay.
    per_lane: bool,
    start: usize,
    end: usize,
    moved: Vec<u32>,
}

#[derive(Clone, Copy)]
struct ConeStats {
    cost: u32,
    tex_ops: u32,
    mem_ops: u32,
    insts: usize,
}

impl Module {
    /// `BEER_SKIP_IDLE_WAVES`, after the other passes: in a compute program (`pixel` false),
    /// branches on uniform conditions (on NVIDIA's hosts, `nvidia`) and on `waveAnyTrue`; in
    /// a pixel program, only on uniform conditions (`waveAnyTrue` leaves out helper lanes,
    /// whose values derivatives read). Loops included: the analysis knows where lanes go
    /// round a loop apart.
    pub(crate) fn skip_idle_waves(&mut self, pixel: bool, nvidia: bool) {
        self.skip_idle_waves_with(nvidia, !pixel);
    }

    pub(super) fn skip_idle_waves_with(&mut self, allow_uniform: bool, allow_wave_skip: bool) {
        if (!allow_uniform && !allow_wave_skip) || self.blocks.is_empty() || self.blocks.len() > MAX_BLOCKS_FOR_GATING
        {
            return;
        }
        let facts = self.wave_uniformity();
        let effects = self.effects();
        let mut uses = vec![0usize; self.insts.len()];
        for block in &self.blocks {
            for &id in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(i) = v {
                        uses[i as usize] += 1;
                    }
                });
            }
            if let Some(Term::CondBr(V::Inst(i), ..)) = block.term {
                uses[i as usize] += 1;
            }
        }
        let mut remaining = MAX_GATES_PER_SHADER;
        let orig_blocks = self.blocks.len();
        for b in 0..orig_blocks {
            if remaining == 0 {
                break;
            }
            if self.blocks[b].term.is_none() {
                continue;
            }
            let body = &self.blocks[b].body;
            let mut best: Option<(u32, Gate)> = None;
            let mut start = 0;
            while start < body.len() {
                let Op::Select(cond @ V::Inst(_), _, _) = self.insts[body[start] as usize].op else {
                    start += 1;
                    continue;
                };
                let mut end = start + 1;
                while end < body.len()
                    && end - start < MAX_GROUP_SELECTS
                    && matches!(self.insts[body[end] as usize].op, Op::Select(c, ..) if c == cond)
                {
                    end += 1;
                }
                let types_ok = body[start..end].iter().all(|&id| {
                    matches!(
                        self.types[self.insts[id as usize].ty.0 as usize],
                        TypeDef::Int(32) | TypeDef::Int(1) | TypeDef::Float
                    )
                });
                if types_ok {
                    let uniform = allow_uniform && facts.at(cond, b);
                    if uniform || allow_wave_skip {
                        let per_lane = !uniform;
                        for take_true in [true, false] {
                            if let Some((moved, stats)) =
                                self.private_arm(body, start, end, take_true, per_lane, &uses, &effects)
                                && best.as_ref().is_none_or(|(c, _)| stats.cost > *c)
                            {
                                best = Some((
                                    stats.cost,
                                    Gate {
                                        condition: cond,
                                        take_true,
                                        per_lane,
                                        start,
                                        end,
                                        moved,
                                    },
                                ));
                            }
                        }
                    }
                }
                start = end;
            }
            if let Some((_, gate)) = best {
                self.split_arm(b, gate);
                remaining -= 1;
            }
        }
    }

    /// `(cost, a texture read, a memory read)` of instruction `id` if it has no effect, reads
    /// no derivative and no other lane, and so may run in fewer lanes, later: `None` else.
    fn movable(&self, id: u32, effects: &[Effect]) -> Option<(u32, bool, bool)> {
        if matches!(self.class(effects, id), Effect::Writes | Effect::Lanes) {
            return None;
        }
        match &self.insts[id as usize].op {
            Op::Bin(Bin::SDiv | Bin::UDiv | Bin::URem, ..) => Some((2, false, false)),
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) | Op::Select(..) => Some((1, false, false)),
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                if self.material_read(id)
                    || name.starts_with("dx.op.textureLoad.")
                    || name.starts_with("dx.op.sampleLevel.")
                    || name.starts_with("dx.op.sampleCmpLevelZero.")
                    || name.starts_with("dx.op.textureGather.")
                    || name.starts_with("dx.op.textureGatherCmp.")
                {
                    return Some((10, true, true));
                }
                if name.starts_with("dx.op.rawBufferLoad.") || name.starts_with("dx.op.bufferLoad.") {
                    return Some((4, false, true));
                }
                if name.starts_with("dx.op.cbufferLoadLegacy.") || name.starts_with("dx.op.cbufferLoad.") {
                    return Some((2, false, true));
                }
                if matches!(
                    name,
                    "dx.op.createHandleFromBinding" | "dx.op.createHandleFromHeap" | "dx.op.annotateHandle" | "dx.op.getDimensions"
                ) {
                    return Some((1, false, false));
                }
                if matches!(name, "dx.op.dot2.f32" | "dx.op.dot3.f32" | "dx.op.dot4.f32" | "dx.op.tertiary.f32") {
                    return Some((2, false, false));
                }
                if name == "dx.op.unary.f32" {
                    let code = args.first().and_then(|&v| self.int_k(v)).map(|(_, k)| k);
                    // DXIL unary.f32 83..=86 are the screen-space derivatives: never moved
                    if matches!(code, Some(83..=86)) {
                        return None;
                    }
                    let cost = if matches!(code, Some(12..=25)) { 2 } else { 1 };
                    return Some((cost, false, false));
                }
                if matches!(
                    name,
                    "dx.op.binary.f32"
                        | "dx.op.unary.i32"
                        | "dx.op.binary.i32"
                        | "dx.op.tertiary.i32"
                        | "dx.op.unaryBits.i32"
                        | "dx.op.isSpecialFloat.f32"
                        | "dx.op.legacyF16ToF32"
                        | "dx.op.legacyF32ToF16"
                        | "dx.op.makeDouble"
                        | "dx.op.splitDouble"
                ) {
                    return Some((1, false, false));
                }
                None
            }
            _ => None,
        }
    }

    /// A read of a texture or typed buffer view (not a UAV, not a raw or structured buffer)
    /// at a level or texel the code names: no derivative, no other lane.
    fn material_read(&self, id: u32) -> bool {
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return false;
        };
        let Some(op) = self.funcs[*f as usize].name.strip_prefix("dx.op.").and_then(|n| n.split('.').next()) else {
            return false;
        };
        if !matches!(op, "textureLoad" | "sampleLevel" | "sampleCmpLevelZero" | "bufferLoad") {
            return false;
        }
        let Some(&h) = args.get(1) else { return false };
        let Some(&[_, _, V::Const(props)]) = self.call_args(h, "dx.op.annotateHandle") else {
            return false;
        };
        let Const::Aggregate(words) = &self.consts[props as usize].1 else {
            return false;
        };
        // (the kind alone: no UAV, rasterizer-ordered or coherent bit; no raw or structured buffer)
        words.first().is_some_and(|&w| matches!(self.int_k(V::Const(w)), Some((32, 1..=7 | 9 | 10))))
    }

    /// The instructions before the selects `start..end` of `body` used only by the side
    /// `take_true` of them (directly or through each other), if they are worth a branch.
    #[allow(clippy::too_many_arguments)]
    fn private_arm(
        &self,
        body: &[u32],
        start: usize,
        end: usize,
        take_true: bool,
        per_lane: bool,
        uses: &[usize],
        effects: &[Effect],
    ) -> Option<(Vec<u32>, ConeStats)> {
        let mut needed: FxHashMap<u32, usize> = FxHashMap::default();
        for &id in &body[start..end] {
            let Op::Select(_, t, f) = self.insts[id as usize].op else {
                return None;
            };
            // (all become phis at the join together: none may read another of the group)
            if [t, f].iter().any(|v| matches!(v, V::Inst(i) if body[start..end].contains(i))) {
                return None;
            }
            let chosen = if take_true { t } else { f };
            if let V::Inst(src) = chosen {
                *needed.entry(src).or_default() += 1;
            }
        }
        if needed.is_empty() {
            return None;
        }
        let mut moved = Vec::new();
        let (mut cost, mut tex_ops, mut mem_ops) = (0u32, 0u32, 0u32);
        for &id in body[..start].iter().rev().take(MAX_SCAN_BACK) {
            // (nothing moves past a store, a barrier, a wave operation, a derivative or an
            // unknown call)
            let Some((op_cost, is_tex, is_mem)) = self.movable(id, effects) else {
                break;
            };
            // (only what every use of is in the branch already)
            if needed.get(&id) != Some(&uses[id as usize]) {
                continue;
            }
            moved.push(id);
            cost = cost.saturating_add(op_cost);
            tex_ops += u32::from(is_tex);
            mem_ops += u32::from(is_mem);
            for_each_operand(&self.insts[id as usize].op, |v| {
                if let V::Inst(src) = v {
                    *needed.entry(src).or_default() += 1;
                }
            });
        }
        let stats = ConeStats {
            cost,
            tex_ops,
            mem_ops,
            insts: moved.len(),
        };
        let worthwhile = if per_lane {
            stats.cost >= WAVE_SKIP_MIN_COST
                && (stats.tex_ops >= 1 || stats.mem_ops >= 3 || stats.insts >= WAVE_SKIP_MIN_PURE_INSTS)
        } else {
            stats.cost >= UNIFORM_MIN_COST && (stats.mem_ops >= 1 || stats.insts >= UNIFORM_MIN_PURE_INSTS)
        };
        if !worthwhile {
            return None;
        }
        moved.reverse();
        Some((moved, stats))
    }

    /// Block `b` split at `gate`: `b` up to the selects (without the moved instructions),
    /// then a branch into a new block holding them, and a new join holding the selects as
    /// phis, then the rest of `b` and its exit.
    fn split_arm(&mut self, b: usize, gate: Gate) {
        let arm = self.new_block();
        let join = self.new_block();
        let mut body = std::mem::take(&mut self.blocks[b].body);
        self.blocks[join].body = body.split_off(gate.end);
        let selects = body.split_off(gate.start);
        let mut moving = gate.moved.iter().copied().peekable();
        body.retain(|id| moving.next_if_eq(id).is_none());
        self.blocks[b].body = body;
        self.blocks[arm].body = gate.moved;
        // the exits of `b` (a loop back to `b` too) now leave from the join: their phis
        // name it
        let term = self.blocks[b].term.take();
        for &succ in successors(term).iter() {
            for &phi in &self.blocks[succ].phis {
                if let Op::Phi(ref mut incoming) = self.insts[phi as usize].op {
                    for (_, pred) in incoming {
                        if *pred == b {
                            *pred = join;
                        }
                    }
                }
            }
        }
        self.blocks[join].term = term;
        self.blocks[arm].term = Some(Term::Br(join));
        if gate.per_lane {
            // `any = waveAnyTrue(the side wanted)`; in the branch each lane still picks its side
            let i1 = self.int(1);
            let i32t = self.int(32);
            let want = if gate.take_true {
                gate.condition
            } else {
                let yes = self.bool(true);
                self.push(b, i1, Op::Bin(Bin::Xor, gate.condition, yes))
            };
            let sig = self.func_ty(i1, vec![i32t, i1]);
            self.ptr(sig);
            let any_true = self.function("dx.op.waveAnyTrue", sig, Some(Attr::NoUnwind), false);
            let code = self.i32(113);
            let any = self.push(b, i1, Op::Call(func_index(any_true), vec![code, want]));
            self.blocks[b].term = Some(Term::CondBr(any, arm, join));
            for &id in &selects {
                let ty = self.insts[id as usize].ty;
                let Op::Select(cond, t, f) = self.insts[id as usize].op else {
                    unreachable!()
                };
                let bypass = if gate.take_true { f } else { t };
                let picked = self.push(arm, ty, Op::Select(cond, t, f));
                self.insts[id as usize].op = Op::Phi(vec![(picked, arm), (bypass, b)]);
            }
        } else {
            let (yes, no) = if gate.take_true { (arm, join) } else { (join, arm) };
            self.blocks[b].term = Some(Term::CondBr(gate.condition, yes, no));
            for &id in &selects {
                let Op::Select(_, t, f) = self.insts[id as usize].op else {
                    unreachable!()
                };
                let (taken, bypass) = if gate.take_true { (t, f) } else { (f, t) };
                self.insts[id as usize].op = Op::Phi(vec![(taken, arm), (bypass, b)]);
            }
        }
        self.blocks[join].phis = selects;
    }

    /// Which values are one value in every lane of a host wave, and where, knowing the
    /// loops the lanes may go round apart ([`WaveUniform`]).
    pub(super) fn wave_uniformity(&self) -> WaveUniform {
        let ni = self.insts.len();
        let nb = self.blocks.len();
        let mut uni = vec![false; ni];
        let tree = (!self.blocks.is_empty()).then(|| self.dominator_tree());
        let mut def_block = vec![usize::MAX; ni];
        let mut block_of = vec![usize::MAX; ni];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &p in &blk.phis {
                def_block[p as usize] = b;
            }
            for &i in blk.phis.iter().chain(&blk.body) {
                block_of[i as usize] = b;
            }
        }
        // the natural loops: a header and the blocks that reach a branch back to it
        let mut loops: Vec<Vec<bool>> = Vec::new();
        let mut loops_of: Vec<Vec<u32>> = vec![Vec::new(); nb];
        if let Some(tree) = &tree {
            let mut work = Vec::new();
            for &h in &tree.order {
                let tails: Vec<usize> =
                    tree.preds[h].iter().copied().filter(|&p| p < nb && Self::dominates(&tree.idom, h, p)).collect();
                if tails.is_empty() {
                    continue;
                }
                let mut inside = vec![false; nb];
                inside[h] = true;
                work.clear();
                for t in tails {
                    if !inside[t] {
                        inside[t] = true;
                        work.push(t);
                    }
                }
                while let Some(b) = work.pop() {
                    for &q in &tree.preds[b] {
                        if q < nb && !inside[q] {
                            inside[q] = true;
                            work.push(q);
                        }
                    }
                }
                for b in (0..nb).filter(|&b| inside[b]) {
                    loops_of[b].push(loops.len() as u32);
                }
                loops.push(inside);
            }
        }
        let mut state = WaveUniform {
            uni: Vec::new(),
            block_of,
            loops_of,
            loops,
            apart: Vec::new(),
        };
        state.apart = vec![false; state.loops.len()];
        let op_uniform = |id: u32, uni: &[bool], state: &WaveUniform| -> bool {
            let here = state.block_of[id as usize];
            let is_u_at = |v: V, read: usize| match v {
                V::Inst(i) => uni[i as usize] && state.together(state.block_of[i as usize], read),
                _ => true,
            };
            let is_u = |v: V| is_u_at(v, here);
            match &self.insts[id as usize].op {
                Op::Bin(_, a, b) | Op::Cmp(_, a, b) => is_u(*a) && is_u(*b),
                Op::Cast(_, v) | Op::Extract(v, _) => is_u(*v),
                Op::Select(c, t, f) => {
                    is_u(*t)
                        && is_u(*f)
                        && (is_u(*c) || self.wave_rlf_arg(*t) == Some(*f) || self.wave_rlf_arg(*f) == Some(*t))
                }
                Op::Phi(incoming) => {
                    let Some(tree) = &tree else {
                        return false;
                    };
                    let b = def_block[id as usize];
                    if b == usize::MAX || b == 0 || tree.idom[b] == usize::MAX {
                        return false;
                    }
                    if !incoming.iter().all(|&(v, from)| is_u_at(v, if from < nb { from } else { here })) {
                        return false;
                    }
                    // every branch between the definition's dominator and each way in is on a
                    // shared condition, or its both ways stay inside and rejoin
                    let mut visited = vec![false; nb];
                    let mut can_escape = vec![false; nb];
                    let mut region = Vec::new();
                    let mut stack = Vec::new();
                    for &(_, pred) in incoming {
                        if pred >= nb || tree.idom[pred] == usize::MAX {
                            return false;
                        }
                        let stop = if Self::dominates(&tree.idom, b, pred) { b } else { tree.idom[b] };
                        for &u in &region {
                            visited[u] = false;
                            can_escape[u] = false;
                        }
                        region.clear();
                        stack.clear();
                        stack.push(pred);
                        visited[pred] = true;
                        region.push(pred);
                        while let Some(x) = stack.pop() {
                            if x == stop {
                                continue;
                            }
                            if x == 0 {
                                return false;
                            }
                            for &p in &tree.preds[x] {
                                if !visited[p] {
                                    visited[p] = true;
                                    region.push(p);
                                    stack.push(p);
                                }
                            }
                        }
                        let mut changed_esc = true;
                        while changed_esc {
                            changed_esc = false;
                            for &u in &region {
                                if u == pred || u == stop || can_escape[u] {
                                    continue;
                                }
                                let escapes = successors(self.blocks[u].term).iter().any(|&s| {
                                    !visited[s]
                                        || (stop == b && s == stop)
                                        || (s != pred && s != stop && can_escape[s])
                                });
                                if escapes {
                                    can_escape[u] = true;
                                    changed_esc = true;
                                }
                            }
                        }
                        for &x in &region {
                            let Some(Term::CondBr(c, t, f)) = self.blocks[x].term else {
                                continue;
                            };
                            if is_u_at(c, x) {
                                continue;
                            }
                            if x == pred || x == stop {
                                return false;
                            }
                            if !visited[t]
                                || !visited[f]
                                || (stop == b && (t == stop || f == stop))
                                || can_escape[t]
                                || can_escape[f]
                            {
                                return false;
                            }
                        }
                    }
                    true
                }
                Op::Call(f, args) => {
                    let Some(func) = self.funcs.get(*f as usize) else {
                        return false;
                    };
                    let name = func.name.as_str();
                    let short = name.strip_prefix("dx.op.").unwrap_or(name);
                    if short.starts_with("groupId.")
                        || short.starts_with("waveReadLaneFirst.")
                        || short.starts_with("waveActiveAllEqual.")
                        || short.starts_with("waveActiveOp.")
                        || short.starts_with("waveActiveBit.")
                        || short == "waveAnyTrue"
                        || short == "waveAllTrue"
                        || short == "waveActiveBallot"
                        || short == "createHandleFromBinding"
                        || short == "waveGetLaneCount"
                        || short == "waveAllBitCount"
                    {
                        true
                    } else if short.starts_with("cbufferLoadLegacy.") {
                        args.get(1).is_some_and(|&h| is_u(h)) && args.get(2).is_some_and(|&row| is_u(row))
                    } else if short == "createHandleFromHeap" {
                        args.get(3).is_some_and(|&nu| self.int_k(nu) == Some((1, 0)))
                            || args.get(1).is_some_and(|&idx| is_u(idx))
                    } else if short == "annotateHandle" {
                        args.get(1).is_some_and(|&h| is_u(h))
                    } else if short.starts_with("waveReadLaneAt.") {
                        args.get(2).is_some_and(|&lane| is_u(lane))
                    } else if short.starts_with("rawBufferLoad.") {
                        self.raw_srv_load(id).is_some()
                            && args.get(1).is_some_and(|&h| is_u(h))
                            && args.get(2).is_some_and(|&idx| is_u(idx))
                            && args.get(3).is_none_or(|&off| {
                                matches!(off, V::Const(c) if matches!(self.consts[c as usize].1, Const::Undef))
                                    || is_u(off)
                            })
                    } else if short.starts_with("unary.")
                        || short.starts_with("unaryBits.")
                        || short.starts_with("binary.")
                        || short.starts_with("tertiary.")
                        || short.starts_with("quaternary.")
                        || short.starts_with("isSpecialFloat.")
                        || short.starts_with("dot")
                        || short.starts_with("legacyF16ToF32")
                        || short.starts_with("legacyF32ToF16")
                        || short == "getDimensions"
                    {
                        args.iter().skip(1).all(|&a| is_u(a))
                    } else {
                        false
                    }
                }
                _ => false,
            }
        };
        for id in 0..ni as u32 {
            if state.block_of[id as usize] == usize::MAX {
                continue;
            }
            if matches!(
                self.insts[id as usize].op,
                Op::Bin(..) | Op::Cmp(..) | Op::Cast(..) | Op::Extract(..) | Op::Select(..) | Op::Phi(..) | Op::Call(..)
            ) {
                uni[id as usize] = true;
            }
        }
        // to the fixpoint: a loop whose branch differs between lanes lets them apart, which
        // makes what it computes differ outside it
        loop {
            let mut changed = false;
            for (b, blk) in self.blocks.iter().enumerate() {
                if state.loops_of[b].is_empty() {
                    continue;
                }
                let Some(Term::CondBr(c, _, _)) = blk.term else {
                    continue;
                };
                let shared = match c {
                    V::Inst(i) => uni[i as usize] && state.together(state.block_of[i as usize], b),
                    _ => true,
                };
                if !shared {
                    for &l in &state.loops_of[b] {
                        if !state.apart[l as usize] {
                            state.apart[l as usize] = true;
                            changed = true;
                        }
                    }
                }
            }
            for id in 0..ni as u32 {
                if uni[id as usize] && !op_uniform(id, &uni, &state) {
                    uni[id as usize] = false;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        state.uni = uni;
        state
    }
}

/// The function index of a declared function's value.
fn func_index(f: V) -> u32 {
    match f {
        V::Func(i) => i,
        _ => unreachable!("a function declaration"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::pred;
    use super::*;

    /// A cone of `n` multiply-adds of `x`.
    fn cone(s: &mut crate::emit::shader::Shader, b: usize, x: V, n: usize) -> V {
        let one = s.m.f32(1.0f32.to_bits());
        let mut acc = x;
        for _ in 0..n {
            acc = s.op(b, "tertiary.f32", Attr::ReadNone, s.t.f32, 46, &[acc, x, one]);
        }
        acc
    }

    #[test]
    fn a_lane_condition_branches_on_wave_any_true_and_keeps_the_select() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let ptr_c = s.m.global("gc", s.t.i32, 3);
        let ptr_x = s.m.global("gx", s.t.f32, 3);
        let ptr_o0 = s.m.global("go0", s.t.f32, 3);
        let ptr_o1 = s.m.global("go1", s.t.f32, 3);
        let lane = s.op(b, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let c_val = s.m.load(b, ptr_c);
        let x = s.m.load(b, ptr_x);
        let sum_lane = s.m.bin(b, Bin::Add, c_val, lane);
        let zero_i = s.m.i32(0);
        let cond = s.m.cmp(b, pred::NE, sum_lane, zero_i);
        let acc = cone(&mut s, b, x, 16);
        let r0 = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 24, &[acc]);
        let one = s.m.f32(1.0f32.to_bits());
        let r1 = s.m.bin(b, Bin::Mul, acc, one);
        let zero_f = s.m.f32(0.0f32.to_bits());
        let sel0 = s.m.select(b, cond, r0, zero_f);
        let sel1 = s.m.select(b, cond, r1, zero_f);
        s.m.store(b, ptr_o0, sel0);
        s.m.store(b, ptr_o1, sel1);
        s.m.terminate(b, Term::Ret);

        let before = s.m.blocks.len();
        s.m.skip_idle_waves_with(false, true);
        assert_eq!(s.m.blocks.len(), before + 2, "a branch and a join");
        let votes =
            s.m.blocks[b].body.iter().filter(|&&id| s.m.call_args(V::Inst(id), "dx.op.waveAnyTrue").is_some()).count();
        assert_eq!(votes, 1);
        let arm = before;
        let picks = s.m.blocks[arm]
            .body
            .iter()
            .filter(|&&id| matches!(s.m.insts[id as usize].op, Op::Select(c, _, _) if c == cond))
            .count();
        assert_eq!(picks, 2, "each lane still picks its side in a mixed wave");
        assert_eq!(s.m.blocks[before + 1].phis.len(), 2);
    }

    #[test]
    fn the_false_side_votes_on_the_negated_condition() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let ptr_x = s.m.global("ix", s.t.f32, 3);
        let ptr_o = s.m.global("io", s.t.f32, 3);
        let lane = s.op(b, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let zero_i = s.m.i32(0);
        let cond = s.m.cmp(b, pred::EQ, lane, zero_i);
        let x = s.m.load(b, ptr_x);
        let acc = cone(&mut s, b, x, 18);
        let zero_f = s.m.f32(0.0f32.to_bits());
        let sel = s.m.select(b, cond, zero_f, acc);
        s.m.store(b, ptr_o, sel);
        s.m.terminate(b, Term::Ret);

        let before = s.m.blocks.len();
        s.m.skip_idle_waves_with(false, true);
        assert_eq!(s.m.blocks.len(), before + 2);
        assert!(
            s.m.blocks[b]
                .body
                .iter()
                .any(|&id| matches!(s.m.insts[id as usize].op, Op::Bin(Bin::Xor, c, _) if c == cond))
        );
    }

    #[test]
    fn a_split_loop_block_names_the_join_in_its_phis() {
        let mut s = crate::emit::shader::Shader::new(false);
        let entry = s.entry;
        let loop_b = s.m.new_block();
        let exit_b = s.m.new_block();
        let ptr_x = s.m.global("lx", s.t.f32, 3);
        let ptr_o = s.m.global("lo", s.t.f32, 3);
        let x = s.m.load(entry, ptr_x);
        let zero_i = s.m.i32(0);
        let one_i = s.m.i32(1);
        let four_i = s.m.i32(4);
        s.m.terminate(entry, Term::Br(loop_b));
        let iv = s.m.phi(loop_b, s.t.i32);
        let lane = s.op(loop_b, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let cond = s.m.cmp(loop_b, pred::NE, lane, iv);
        let acc = cone(&mut s, loop_b, x, 18);
        let zero_f = s.m.f32(0.0f32.to_bits());
        let sel = s.m.select(loop_b, cond, acc, zero_f);
        s.m.store(loop_b, ptr_o, sel);
        let next_iv = s.m.bin(loop_b, Bin::Add, iv, one_i);
        let keep = s.m.cmp(loop_b, pred::IULT, next_iv, four_i);
        s.m.set_phi(iv, vec![(zero_i, entry), (next_iv, loop_b)]);
        s.m.terminate(loop_b, Term::CondBr(keep, loop_b, exit_b));
        s.m.terminate(exit_b, Term::Ret);

        let before = s.m.blocks.len();
        s.m.skip_idle_waves_with(false, true);
        assert_eq!(s.m.blocks.len(), before + 2);
        let join = before + 1;
        let V::Inst(iv_id) = iv else { unreachable!() };
        let Op::Phi(ref inc) = s.m.insts[iv_id as usize].op else { unreachable!() };
        assert!(inc.contains(&(zero_i, entry)));
        assert!(inc.contains(&(next_iv, join)));
        assert!(!inc.iter().any(|&(_, p)| p == loop_b));
    }

    #[test]
    fn nothing_moves_past_a_store() {
        let mut s = crate::emit::shader::Shader::new(false);
        let b = s.entry;
        let ptr_x = s.m.global("fx", s.t.f32, 3);
        let ptr_side = s.m.global("fside", s.t.f32, 3);
        let ptr_o = s.m.global("fo", s.t.f32, 3);
        let lane = s.op(b, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let zero_i = s.m.i32(0);
        let cond = s.m.cmp(b, pred::NE, lane, zero_i);
        let x = s.m.load(b, ptr_x);
        let acc = cone(&mut s, b, x, 18);
        let one = s.m.f32(1.0f32.to_bits());
        s.m.store(b, ptr_side, one);
        let zero_f = s.m.f32(0.0f32.to_bits());
        let sel = s.m.select(b, cond, acc, zero_f);
        s.m.store(b, ptr_o, sel);
        s.m.terminate(b, Term::Ret);

        let before = s.m.blocks.len();
        s.m.skip_idle_waves_with(false, true);
        assert_eq!(s.m.blocks.len(), before);
    }

    #[test]
    fn a_pixel_program_makes_no_wave_vote() {
        let mut s = crate::emit::shader::Shader::new(true);
        let b = s.entry;
        let ptr_x = s.m.global("px", s.t.f32, 3);
        let ptr_o = s.m.global("po", s.t.f32, 3);
        let lane = s.op(b, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let zero_i = s.m.i32(0);
        let cond = s.m.cmp(b, pred::NE, lane, zero_i);
        let x = s.m.load(b, ptr_x);
        let acc = cone(&mut s, b, x, 18);
        let zero_f = s.m.f32(0.0f32.to_bits());
        let sel = s.m.select(b, cond, acc, zero_f);
        s.m.store(b, ptr_o, sel);
        s.m.terminate(b, Term::Ret);

        let before = s.m.blocks.len();
        s.m.skip_idle_waves(true, true);
        assert_eq!(s.m.blocks.len(), before, "a lane condition in a pixel program: no branch");
    }

    /// A pixel program choosing a costly term by a value read from the wave's first lane.
    fn uniform_choice() -> (crate::emit::shader::Shader, V) {
        let mut s = crate::emit::shader::Shader::new(true);
        let b = s.entry;
        let ptr_c = s.m.global("uc", s.t.i32, 3);
        let ptr_x = s.m.global("ux", s.t.f32, 3);
        let ptr_o = s.m.global("uo", s.t.f32, 3);
        let c_val = s.m.load(b, ptr_c);
        let first = s.op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, s.t.i32, 118, &[c_val]);
        let zero_i = s.m.i32(0);
        let cond = s.m.cmp(b, pred::NE, first, zero_i);
        let x = s.m.load(b, ptr_x);
        let acc = cone(&mut s, b, x, 18);
        let zero_f = s.m.f32(0.0f32.to_bits());
        let sel = s.m.select(b, cond, acc, zero_f);
        s.m.store(b, ptr_o, sel);
        s.m.terminate(b, Term::Ret);
        (s, cond)
    }

    #[test]
    fn a_uniform_condition_branches_on_itself_on_nvidia_hosts() {
        let (mut s, cond) = uniform_choice();
        let (b, before) = (s.entry, s.m.blocks.len());
        s.m.skip_idle_waves(true, true);
        assert_eq!(s.m.blocks.len(), before + 2);
        assert!(matches!(s.m.blocks[b].term, Some(Term::CondBr(c, ..)) if c == cond));
        let (mut s, _) = uniform_choice();
        let before = s.m.blocks.len();
        s.m.skip_idle_waves(true, false);
        assert_eq!(s.m.blocks.len(), before, "not on other hosts");
    }

    #[test]
    fn a_value_from_a_loop_the_lanes_leave_apart_is_not_uniform() {
        let mut s = crate::emit::shader::Shader::new(false);
        let entry = s.entry;
        let head = s.m.new_block();
        let exit = s.m.new_block();
        let ptr = s.m.global("ax", s.t.i32, 3);
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        s.m.terminate(entry, Term::Br(head));
        let i = s.m.phi(head, s.t.i32);
        let next = s.m.bin(head, Bin::Add, i, one);
        let lane = s.op(head, "waveGetLaneIndex", Attr::ReadNone, s.t.i32, 111, &[]);
        let more = s.m.cmp(head, pred::IULT, next, lane);
        s.m.set_phi(i, vec![(zero, entry), (next, head)]);
        s.m.terminate(head, Term::CondBr(more, head, exit));
        s.m.store(exit, ptr, next);
        s.m.terminate(exit, Term::Ret);
        let facts = s.m.wave_uniformity();
        // (the count each lane leaves with is its own)
        assert!(!facts.at(next, exit));
        assert!(facts.at(zero, exit));
    }
}
