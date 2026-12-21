//! Exact DXIL integer, guarded-select and register-join passes. Ported from
//! larp-more-better v0.6.3 `opt/bitcode_passes.rs` (GPL-3.0-or-later) onto
//! Tequila's in-tree versions, which already track several guards per use,
//! acyclic joins, heap-view offsets and aligned phis:
//!
//! - [`Module::simplify_integer`]: unsigned address range analysis
//!   ([`Module::unsigned_max`], [`Module::add_cannot_wrap`],
//!   [`Module::low_bits_zero`]) removes redundant `UMin`/`UMax`, wrap
//!   compares, bit masks and cast chains. v0.6.3 keeps an inner clamp that is
//!   tighter than the outer one.
//! - [`Module::remove_guarded_selects`]: backward demand propagation across
//!   pure lane-local ALU drops per-lane register selects whose other side no
//!   demanded lane reads. Nothing is moved or speculated: the kept side was
//!   already computed for every lane. A value that metadata names is
//!   demanded everywhere.
//! - [`Module::retype_float_joins`]: connected `i32` phis and selects that
//!   carry float bits, and whose outside uses bitcast back to `f32`, become
//!   `f32` (no `i32` register copies across joins). The replaced casts leave
//!   the body at once.
//! - [`Module::strip_redundant_u32_clamps`] (v0.6.3 lever 10 `u32_range`): a
//!   monotone, whole-function unsigned upper-bound lattice (loop-carried
//!   values included) removes `UMin(x, K)` clamps that can never act.
//!
//! `LARP_BITCODE_PASSES` (default on; `0`, `off`, `false` or `no` turns all
//! four off).

use std::cell::Cell;

use super::*;

thread_local! {
    static PASSES_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// A switch that is on unless `0`, `off`, `false` or `no`.
pub(super) fn switch_default_on(value: Option<&str>) -> bool {
    value.is_none_or(|v| {
        !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

/// A switch that is off unless `1`, `on`, `true` or `yes`.
pub(super) fn switch_opt_in(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// `LARP_BITCODE_PASSES` (default on).
pub(crate) fn bitcode_passes_enabled() -> bool {
    if let Some(on) = PASSES_OVERRIDE.with(Cell::get) {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch_default_on(std::env::var("LARP_BITCODE_PASSES").ok().as_deref()))
}

/// Runs `f` with [`bitcode_passes_enabled`] forced on this thread.
#[cfg(test)]
pub(super) fn with_bitcode_passes<R>(on: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            PASSES_OVERRIDE.with(|o| o.set(self.0));
        }
    }
    let _reset = Reset(PASSES_OVERRIDE.with(|o| o.replace(Some(on))));
    f()
}

/// Upper bound of a value of at most 32 bits in the [`Module::u32_upper_bounds`] lattice.
fn bound_of(m: &Module, v: V, hi: &[u32]) -> u32 {
    if let Some((_, k)) = m.int_k(v) {
        return (k & 0xFFFF_FFFF) as u32;
    }
    match v {
        V::Inst(i) => hi.get(i as usize).copied().unwrap_or(u32::MAX),
        _ => u32::MAX,
    }
}

/// The largest lane count D3D12 allows a wave (`WaveGetLaneIndex < 128`).
const MAX_WAVE_LANES: u32 = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
struct GuardSet {
    entries: [(V, bool); 4],
    len: u8,
}

impl GuardSet {
    const DUMMY: (V, bool) = (V::Inst(0), false);

    fn empty() -> Self {
        Self { entries: [Self::DUMMY; 4], len: 0 }
    }

    fn single(v: V, holds: bool) -> Self {
        Self {
            entries: [(v, holds), Self::DUMMY, Self::DUMMY, Self::DUMMY],
            len: 1,
        }
    }

    fn slice(&self) -> &[(V, bool)] {
        &self.entries[..self.len as usize]
    }

    fn push(&mut self, v: V, holds: bool) {
        if self.slice().contains(&(v, holds)) {
            return;
        }
        if (self.len as usize) < self.entries.len() {
            self.entries[self.len as usize] = (v, holds);
            self.len += 1;
        } else {
            self.entries[3] = (v, holds);
        }
    }

    fn with(mut self, v: V, holds: bool) -> Self {
        self.push(v, holds);
        self
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Demand {
    #[default]
    Unused,
    When(GuardSet),
    Always,
}

impl Demand {
    fn record(self, demands: &mut [Self], operand: V) {
        if let V::Inst(i) = operand {
            let previous = &mut demands[i as usize];
            if *previous == Self::Unused {
                *previous = self;
            } else if *previous != self && self != Self::Unused {
                *previous = Self::Always;
            }
        }
    }
}

impl Module {
    /// Mesh hash sequences repeatedly truncate both the inputs and output
    /// of an unsigned multiply-add to 24 bits. Reduction modulo 2^24
    /// commutes with both operations, including a wrapping 32-bit UMad.
    /// Only bypass a mask when the next reduction is its sole observer.
    pub(super) fn late_umad_masks(&self, blocked: &[u8], repl: &mut [Option<V>]) {
        const LOW: u32 = 0x00ff_ffff;
        let mut uses = None;
        for block in &self.blocks {
            for &id in &block.body {
                let Some(result @ V::Inst(mad)) = self.and_mask(V::Inst(id), LOW) else {
                    continue;
                };
                let Some(&[op, x, y, z]) = self.call_args(result, "dx.op.tertiary.i32") else {
                    continue;
                };
                if self.int_k(op) != Some((32, 49)) {
                    continue;
                }
                let counts = uses.get_or_insert_with(|| {
                    let mut counts = self.instruction_uses();
                    for md in &self.mds {
                        if let MdDef::Value(_, V::Inst(i)) = *md {
                            counts[i as usize] += 1;
                        }
                    }
                    counts
                });
                if counts[mad as usize] != 1 {
                    continue;
                }
                for arg in [x, y, z] {
                    if let V::Inst(i) = arg
                        && counts[i as usize] == 1
                        && blocked[i as usize] == 0
                        && let Some(src @ V::Inst(j)) = self.and_mask(arg, LOW)
                        && blocked[j as usize] == 0
                    {
                        repl[i as usize] = Some(src);
                    }
                }
            }
        }
    }

    /// Operations whose output depends only on the operands of this lane.
    /// Memory, handles and operations that observe other lanes end the walk.
    pub(super) fn propagates_demand(&self, op: &Op) -> bool {
        match op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Extract(..) => true,
            Op::Call(f, args) => {
                let Some(name) = self.funcs[*f as usize].name.strip_prefix("dx.op.") else {
                    return false;
                };
                match name.split('.').next().unwrap() {
                    "unary" => args
                        .first()
                        .and_then(|&v| self.int_value(v))
                        .is_some_and(|code| matches!(code, 6..=29)),
                    "binary"
                    | "tertiary"
                    | "unaryBits"
                    | "dot2"
                    | "dot3"
                    | "dot4"
                    | "isSpecialFloat"
                    | "legacyF16ToF32"
                    | "legacyF32ToF16" => true,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn guards_imply(&self, gs: &GuardSet, target: V, depth: u32) -> Option<bool> {
        for &(g, h) in gs.slice() {
            if let Some(r) = self.guard_implies(g, h, target, depth) {
                return Some(r);
            }
        }
        if depth > 0
            && let Some(op) = self.op_of(target)
        {
            match *op {
                Op::Bin(Bin::And, a, b) => {
                    let ra = self.guards_imply(gs, a, depth - 1);
                    if ra == Some(false) {
                        return Some(false);
                    }
                    let rb = self.guards_imply(gs, b, depth - 1);
                    if rb == Some(false) {
                        return Some(false);
                    }
                    if ra == Some(true) && rb == Some(true) {
                        return Some(true);
                    }
                }
                Op::Bin(Bin::Or, a, b) => {
                    let ra = self.guards_imply(gs, a, depth - 1);
                    if ra == Some(true) {
                        return Some(true);
                    }
                    let rb = self.guards_imply(gs, b, depth - 1);
                    if rb == Some(true) {
                        return Some(true);
                    }
                    if ra == Some(false) && rb == Some(false) {
                        return Some(false);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn collect_conjuncts(&self, g: V, h: bool, out: &mut [(V, bool); 16], len: &mut usize, depth: u32) {
        if *len >= out.len() {
            return;
        }
        if !out[..*len].contains(&(g, h)) {
            out[*len] = (g, h);
            *len += 1;
        }
        if depth == 0 || *len >= out.len() {
            return;
        }
        let Some(op) = self.op_of(g) else { return };
        match *op {
            Op::Bin(Bin::And, a, b) if h => {
                self.collect_conjuncts(a, true, out, len, depth - 1);
                self.collect_conjuncts(b, true, out, len, depth - 1);
            }
            Op::Bin(Bin::Or, a, b) if !h => {
                self.collect_conjuncts(a, false, out, len, depth - 1);
                self.collect_conjuncts(b, false, out, len, depth - 1);
            }
            Op::Bin(Bin::Xor, a, b) => match (self.int_k(a), self.int_k(b)) {
                (None, Some((1, 1))) => self.collect_conjuncts(a, !h, out, len, depth - 1),
                (Some((1, 1)), None) => self.collect_conjuncts(b, !h, out, len, depth - 1),
                _ => {}
            },
            Op::Select(c, t, f) if self.int_bits(self.type_of(g)) == Some(1) => {
                let kt = self.int_k(t).map(|k| k.1);
                let kf = self.int_k(f).map(|k| k.1);
                if h {
                    if kt == Some(0) {
                        self.collect_conjuncts(c, false, out, len, depth - 1);
                        self.collect_conjuncts(f, true, out, len, depth - 1);
                    } else if kf == Some(0) {
                        self.collect_conjuncts(c, true, out, len, depth - 1);
                        self.collect_conjuncts(t, true, out, len, depth - 1);
                    }
                } else if kt == Some(1) {
                    self.collect_conjuncts(c, false, out, len, depth - 1);
                    self.collect_conjuncts(f, false, out, len, depth - 1);
                } else if kf == Some(1) {
                    self.collect_conjuncts(c, true, out, len, depth - 1);
                    self.collect_conjuncts(t, false, out, len, depth - 1);
                }
            }
            _ => {}
        }
    }

    fn record_demand(&self, demands: &mut [Demand], demand: Demand, operand: V) {
        let V::Inst(i) = operand else { return };
        let previous = &mut demands[i as usize];
        if *previous == Demand::Unused {
            *previous = demand;
        } else if *previous != demand && demand != Demand::Unused {
            match (*previous, demand) {
                (Demand::When(g1), Demand::When(g2)) => {
                    let mut merged = GuardSet::empty();
                    for &(a, ha) in g1.slice() {
                        if self.guards_imply(&g2, a, 4) == Some(ha) {
                            merged.push(a, ha);
                        }
                    }
                    for &(b, hb) in g2.slice() {
                        if self.guards_imply(&g1, b, 4) == Some(hb) {
                            merged.push(b, hb);
                        }
                    }
                    if merged.len == 0 {
                        let mut c1 = [GuardSet::DUMMY; 16];
                        let mut n1 = 0usize;
                        for &(a, ha) in g1.slice() {
                            self.collect_conjuncts(a, ha, &mut c1, &mut n1, 5);
                        }
                        for &(a, ha) in &c1[..n1] {
                            if self.guards_imply(&g2, a, 5) == Some(ha) {
                                merged.push(a, ha);
                            }
                        }
                    }
                    *previous = if merged.len > 0 {
                        Demand::When(merged)
                    } else {
                        Demand::Always
                    };
                }
                _ => *previous = Demand::Always,
            }
        }
    }

    /// Trace use conditions back from register selects, including through nested
    /// selects, shared ALU expressions, and acyclic `Op::Phi` joins whenever
    /// every use needs the same or implied lanes.
    pub(super) fn remove_guarded_selects(&mut self) -> bool {
        if self.blocks.is_empty() || !bitcode_passes_enabled() {
            return false;
        }
        let tree = self.dominator_tree();
        let effects = self.effects();
        let k_false = self.bool(false);
        let k_true = self.bool(true);
        let nb = self.blocks.len();
        let mut rpo_pos = vec![usize::MAX; nb];
        for (pos, &b) in tree.order.iter().enumerate() {
            rpo_pos[b] = pos;
        }
        let mut def_block = vec![usize::MAX; self.insts.len()];
        let mut phi_always = vec![false; nb];
        for &b in &tree.order {
            for &p in &self.blocks[b].phis {
                def_block[p as usize] = b;
            }
            for &id in &self.blocks[b].body {
                def_block[id as usize] = b;
            }
            if tree.preds[b]
                .iter()
                .any(|&pred| rpo_pos[pred] == usize::MAX || rpo_pos[pred] >= rpo_pos[b])
            {
                phi_always[b] = true;
            }
        }
        let mut demands = vec![Demand::Unused; self.insts.len()];
        let mut repl = vec![None; self.insts.len()];
        for &b in &tree.order {
            if let Some(Term::CondBr(c, ..)) = self.blocks[b].term {
                Demand::Always.record(&mut demands, c);
            }
            if phi_always[b] {
                for &p in &self.blocks[b].phis {
                    for_each_operand(&self.insts[p as usize].op, |v| {
                        Demand::Always.record(&mut demands, v);
                    });
                }
            }
        }
        // LMB v0.6.3: a value metadata names is read whatever the lane.
        for md in &self.mds {
            if let MdDef::Value(_, v) = *md {
                Demand::Always.record(&mut demands, v);
            }
        }
        let mut changed = false;
        for &b in tree.order.iter().rev() {
            for &i in self.blocks[b].body.iter().rev() {
                let op = &self.insts[i as usize].op;
                let demand = demands[i as usize];
                if demand == Demand::Unused && !self.has_effect(&effects, i) {
                    continue;
                }
                match *op {
                    Op::Select(c, t, f) => {
                        let chosen = self.exact_select(c, t, f).or_else(|| {
                            let Demand::When(gs) = demand else {
                                return None;
                            };
                            self.guards_imply(&gs, c, 5)
                                .map(|holds| if holds { t } else { f })
                        });
                        if let Some(chosen) = chosen {
                            self.record_demand(&mut demands, demand, chosen);
                            repl[i as usize] = Some(chosen);
                            changed = true;
                        } else {
                            self.record_demand(&mut demands, demand, c);
                            let dt = match demand {
                                Demand::When(gs) => Demand::When(gs.with(c, true)),
                                _ => Demand::When(GuardSet::single(c, true)),
                            };
                            let df = match demand {
                                Demand::When(gs) => Demand::When(gs.with(c, false)),
                                _ => Demand::When(GuardSet::single(c, false)),
                            };
                            self.record_demand(&mut demands, dt, t);
                            self.record_demand(&mut demands, df, f);
                        }
                    }
                    Op::Bin(Bin::And, a, b_op)
                        if self.int_bits(self.insts[i as usize].ty) == Some(1) =>
                    {
                        if let Demand::When(gs) = demand {
                            if let Some(av) = self.guards_imply(&gs, a, 4) {
                                let chosen = if av { b_op } else { k_false };
                                self.record_demand(&mut demands, demand, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                            if let Some(bv) = self.guards_imply(&gs, b_op, 4) {
                                let chosen = if bv { a } else { k_false };
                                self.record_demand(&mut demands, demand, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                        }
                        self.record_demand(&mut demands, demand, a);
                        self.record_demand(&mut demands, demand, b_op);
                    }
                    Op::Bin(Bin::Or, a, b_op)
                        if self.int_bits(self.insts[i as usize].ty) == Some(1) =>
                    {
                        if let Demand::When(gs) = demand {
                            if let Some(av) = self.guards_imply(&gs, a, 4) {
                                let chosen = if av { k_true } else { b_op };
                                self.record_demand(&mut demands, demand, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                            if let Some(bv) = self.guards_imply(&gs, b_op, 4) {
                                let chosen = if bv { k_true } else { a };
                                self.record_demand(&mut demands, demand, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                        }
                        self.record_demand(&mut demands, demand, a);
                        self.record_demand(&mut demands, demand, b_op);
                    }
                    _ => {
                        let operands = if self.propagates_demand(op) {
                            demand
                        } else {
                            Demand::Always
                        };
                        for_each_operand(op, |v| self.record_demand(&mut demands, operands, v));
                    }
                }
            }
            if !phi_always[b] {
                for &p in &self.blocks[b].phis {
                    let d = demands[p as usize];
                    if d == Demand::Unused {
                        continue;
                    }
                    let phi_d = match d {
                        Demand::When(gs) => {
                            let mut kept = GuardSet::empty();
                            for &(g, h) in gs.slice() {
                                let dom_ok = match g {
                                    V::Inst(gi) => {
                                        let gb = def_block[gi as usize];
                                        gb != usize::MAX
                                            && gb != b
                                            && Self::dominates(&tree.idom, gb, b)
                                    }
                                    _ => true,
                                };
                                if dom_ok {
                                    kept.push(g, h);
                                }
                            }
                            if kept.len > 0 {
                                Demand::When(kept)
                            } else {
                                Demand::Always
                            }
                        }
                        other => other,
                    };
                    for_each_operand(&self.insts[p as usize].op, |v| {
                        self.record_demand(&mut demands, phi_d, v);
                    });
                }
            }
        }
        if changed {
            for blk in &mut self.blocks {
                blk.body.retain(|&i| repl[i as usize].is_none());
            }
            self.rewrite_values(&repl);
            self.resolve_md_values(&repl);
        }
        changed
    }

    fn exact_select(&self, c: V, t: V, f: V) -> Option<V> {
        if t == f {
            return Some(t);
        }
        match self.int_k(c) {
            Some((1, 1)) => Some(t),
            Some((1, 0)) => Some(f),
            _ => None,
        }
    }

    /// A terminal xor with true can swap successors without changing any
    /// predecessor identities. Only fold single-use inversions so the two
    /// polarities never become live together at the terminator.
    fn fold_branch_inversions(&mut self) -> bool {
        let mut candidates = Vec::new();
        for (b, block) in self.blocks.iter().enumerate() {
            if let Some(Term::CondBr(v @ V::Inst(i), t, f)) = block.term
                && block.body.last() == Some(&i)
                && let Some(c) = self.bool_not(v)
            {
                candidates.push((b, i, Term::CondBr(c, f, t)));
            }
        }
        if candidates.is_empty() {
            return false;
        }
        let mut uses = self.instruction_uses();
        for md in &self.mds {
            if let MdDef::Value(_, V::Inst(id)) = *md {
                uses[id as usize] += 1;
            }
        }
        let mut changed = false;
        for (b, id, term) in candidates {
            if uses[id as usize] == 1 {
                self.blocks[b].term = Some(term);
                changed = true;
            }
        }
        changed
    }

    /// Late retyping and widening expose copies after the main CSE walk.
    /// Only reuse earlier expressions in the same block. A trivial phi
    /// must name a single non-self value on every edge.
    pub(super) fn fold_exact_copies(&mut self) -> bool {
        if self.blocks.is_empty() || !bitcode_passes_enabled() {
            return false;
        }
        let mut repl = vec![None; self.insts.len()];
        let kinds = self.heap_index_kinds();
        let mut local = FxHashMap::default();
        let flipped = self.fold_branch_inversions();
        for b in self.dominator_tree().order {
            local.clear();
            for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                let i = id as usize;
                if kinds[i] != 0 {
                    continue;
                }
                let inst = &self.insts[i];
                let get = |v| resolve(&repl, v);
                let key = match &inst.op {
                    Op::Phi(edges) => {
                        if let Some(&(v, _)) = edges.first() {
                            let v = get(v);
                            if v != V::Inst(id) && edges.iter().all(|&(x, _)| get(x) == v) {
                                repl[i] = Some(v);
                            }
                        }
                        continue;
                    }
                    &Op::Select(c, t, f) => {
                        repl[i] = self.exact_select(get(c), get(t), get(f));
                        continue;
                    }
                    &Op::Extract(src, lane) => (inst.ty, get(src), Some(lane)),
                    &Op::Cast(Cast::Bitcast, src) => {
                        let src = get(src);
                        if let Some(&Op::Cast(Cast::Bitcast, x)) = self.op_of(src)
                            && self.type_of(x) == inst.ty
                        {
                            repl[i] = Some(get(x));
                            continue;
                        }
                        (inst.ty, src, None)
                    }
                    _ => continue,
                };
                let first = *local.entry(key).or_insert(V::Inst(id));
                if first != V::Inst(id) {
                    repl[i] = Some(first);
                }
            }
        }
        if repl.iter().all(Option::is_none) {
            return flipped;
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&i| repl[i as usize].is_none());
        }
        self.rewrite_values(&repl);
        self.resolve_md_values(&repl);
        true
    }

    /// VGPRs carry float bits through chains of selects and phis, including
    /// back edges. Retype a connected set of joins together when all of its
    /// inputs are float bits and its only external uses cast back to float.
    pub(super) fn retype_float_joins(&mut self) -> bool {
        if self.blocks.is_empty() || !bitcode_passes_enabled() {
            return false;
        }
        let (float, i32t) = (self.float(), self.int(32));
        let instructions = || {
            self.blocks
                .iter()
                .flat_map(|b| b.phis.iter().chain(&b.body).copied())
        };
        let joins: Vec<_> = instructions()
            .filter(|&i| {
                let inst = &self.insts[i as usize];
                inst.ty == i32t && matches!(inst.op, Op::Phi(_) | Op::Select(..))
            })
            .collect();
        if joins.is_empty() {
            return false;
        }
        let mut index = vec![None; self.insts.len()];
        for (n, &i) in joins.iter().enumerate() {
            index[i as usize] = Some(n);
        }
        let join_index = |v: V| match v {
            V::Inst(i) => index[i as usize],
            _ => None,
        };
        let mut neighbors = vec![Vec::new(); joins.len()];
        let mut blocked = vec![false; joins.len()];
        for (n, &i) in joins.iter().enumerate() {
            let mut input = |v| {
                if let Some(m) = join_index(v) {
                    if n != m {
                        neighbors[n].push(m);
                        neighbors[m].push(n);
                    }
                } else if !matches!(v, V::Const(_))
                    && !matches!(self.op_of(v), Some(&Op::Cast(Cast::Bitcast, f))
                        if self.type_of(f) == float)
                {
                    blocked[n] = true;
                }
            };
            match &self.insts[i as usize].op {
                Op::Phi(incoming) => incoming.iter().for_each(|&(v, _)| input(v)),
                &Op::Select(_, a, b) => {
                    input(a);
                    input(b);
                }
                _ => unreachable!(),
            }
        }
        let mut casts = Vec::new();
        let mut block_use = |v| {
            if let Some(n) = join_index(v) {
                blocked[n] = true;
            }
        };
        for i in instructions() {
            let inst = &self.insts[i as usize];
            if let Op::Cast(Cast::Bitcast, v) = inst.op
                && inst.ty == float
                && let Some(n) = join_index(v)
            {
                casts.push((i, n));
            } else if index[i as usize].is_none() {
                for_each_operand(&inst.op, &mut block_use);
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, v) = *md {
                block_use(v);
            }
        }
        let mut seen = vec![false; joins.len()];
        let mut convert = vec![false; joins.len()];
        let mut repl = vec![None; self.insts.len()];
        for (cast, n) in casts {
            if !seen[n] {
                let mut component = vec![n];
                seen[n] = true;
                let mut cursor = 0;
                while let Some(&m) = component.get(cursor) {
                    cursor += 1;
                    for &next in &neighbors[m] {
                        if !seen[next] {
                            seen[next] = true;
                            component.push(next);
                        }
                    }
                }
                if component.iter().all(|&m| !blocked[m]) {
                    for m in component {
                        convert[m] = true;
                    }
                }
            }
            if convert[n] {
                repl[cast as usize] = Some(V::Inst(joins[n]));
            }
        }
        for (n, &i) in joins.iter().enumerate() {
            if !convert[n] {
                continue;
            }
            let mut op = self.insts[i as usize].op.clone();
            let mut input = |v: V| {
                if join_index(v).is_some() {
                    v
                } else if self.undef_value(v) {
                    self.undef(float)
                } else {
                    self.fold_bitcast(v, float).expect("proved float bits")
                }
            };
            match &mut op {
                Op::Phi(incoming) => incoming.iter_mut().for_each(|(v, _)| *v = input(*v)),
                Op::Select(_, a, b) => {
                    *a = input(*a);
                    *b = input(*b);
                }
                _ => unreachable!(),
            }
            self.insts[i as usize] = Inst { ty: float, op };
        }
        if repl.iter().all(Option::is_none) {
            return false;
        }
        // LMB v0.6.3: drop the replaced casts at once, so no pass between
        // here and dead-code removal sees a bitcast from float to float.
        for blk in &mut self.blocks {
            blk.body.retain(|&i| repl[i as usize].is_none());
        }
        self.rewrite_values(&repl);
        self.resolve_md_values(&repl);
        true
    }

    /// A conservative bound for integer address expressions. Stop at unknown
    /// producers and at arithmetic that could wrap at the operand's width.
    pub(super) fn unsigned_max(&self, v: V, bits: u32, depth: u32) -> u64 {
        if let Some((_, k)) = self.int_k(v) {
            return k;
        }
        let full = mask(bits);
        let V::Inst(i) = v else { return full };
        if depth == 0 {
            return full;
        }
        let bound = |x| self.unsigned_max(x, bits, depth - 1);
        let constant = |x| self.int_k(x).map(|(_, k)| k);
        let op = &self.insts[i as usize].op;
        match *op {
            Op::Bin(Bin::And, a, b) => {
                let a = bound(a);
                if a == 0 { 0 } else { a.min(bound(b)) }
            }
            Op::Bin(Bin::Or | Bin::Xor, a, b) => {
                // The numeric maximum is not itself a mask of possible bits.
                let possible = |x| {
                    constant(x).unwrap_or_else(|| {
                        u64::MAX.checked_shr(bound(x).leading_zeros()).unwrap_or(0)
                    })
                };
                let a = possible(a);
                if a == full { full } else { a | possible(b) }
            }
            Op::Bin(Bin::Add, a, b) => bound(a).saturating_add(bound(b)).min(full),
            Op::Bin(Bin::Mul, a, b) => bound(a).saturating_mul(bound(b)).min(full),
            Op::Bin(Bin::LShr | Bin::Shl, a, b) => {
                let Some(n) = constant(b).filter(|&n| n < u64::from(bits)) else {
                    return full;
                };
                let max = bound(a);
                if matches!(op, Op::Bin(Bin::LShr, ..)) {
                    max >> n
                } else if max <= full >> n {
                    max << n
                } else {
                    full & (full << n)
                }
            }
            Op::Cast(Cast::ZExt, x) => {
                let Some(from) = self.int_bits(self.type_of(x)) else {
                    return full;
                };
                self.unsigned_max(x, from, depth - 1)
            }
            Op::Select(c, a, b) => {
                let a_max = if bits == 32 && self.is_heap_view_offset(c, a) {
                    CONSTANTS_REACH
                } else {
                    bound(a)
                };
                if a_max == full {
                    full
                } else {
                    a_max.max(bound(b))
                }
            }
            Op::Phi(ref incoming) if !incoming.is_empty() => {
                // A cycle reaches the depth limit and contributes the full
                // range, unless a mask or clamp on the back edge bounds it.
                let mut max = 0;
                for &(x, _) in incoming {
                    max = max.max(bound(x));
                    if max == full {
                        break;
                    }
                }
                max
            }
            Op::Extract(..) | Op::Cast(Cast::Bitcast, _)
                if self.int_bits(self.type_of(v)) == Some(32)
                    && self.host_table_dword(v) == Some(SLOT_SHIFTS) =>
            {
                12
            }
            Op::Call(f, ref args) => {
                let name = self.funcs[f as usize].name.as_str();
                if name == "dx.op.legacyF32ToF16"
                    && args.first().and_then(|&op| self.int_value(op)) == Some(130)
                {
                    0xFFFF
                } else if name == "dx.op.tertiary.i32"
                    && args.len() == 4
                    && self.int_value(args[0]) == Some(52)
                    && let Some((_, w)) = self.int_k(args[1])
                {
                    let w = (w as u32) & 31;
                    (1u64 << w) - 1
                } else if name == "dx.op.tertiary.i32"
                    && let &[opcode, a, b, c] = args.as_slice()
                    && self.int_value(opcode) == Some(49)
                {
                    bound(a)
                        .saturating_mul(bound(b))
                        .saturating_add(bound(c))
                        .min(full)
                } else if let Some((a, b)) = self.binary_i32_operands(op, 40) {
                    bound(a).min(bound(b))
                } else if let Some((a, b)) = self.binary_i32_operands(op, 39) {
                    bound(a).max(bound(b))
                } else {
                    full
                }
            }
            _ => full,
        }
    }

    pub(super) fn add_cannot_wrap(&self, a: V, b: V, bits: u32, depth: u32) -> bool {
        self.unsigned_max(a, bits, depth)
            .checked_add(self.unsigned_max(b, bits, depth))
            .is_some_and(|max| max <= mask(bits))
    }

    pub(super) fn low_bits_zero(&self, v: V, count: u32, depth: u32) -> bool {
        if count == 0 {
            return true;
        }
        if let Some((_, k)) = self.int_k(v) {
            return k.trailing_zeros() >= count;
        }
        if depth == 0 {
            return false;
        }
        let aligned = |x| self.low_bits_zero(x, count, depth - 1);
        match self.op_of(v) {
            Some(&Op::Bin(Bin::Shl, x, s)) => self.int_k(s).is_some_and(|(bits, s)| {
                s < u64::from(bits)
                    && self.low_bits_zero(x, count.saturating_sub(s as u32), depth - 1)
            }),
            Some(&Op::Bin(Bin::LShr, x, s)) => self.int_k(s).is_some_and(|(bits, s)| {
                s < u64::from(bits)
                    && self.low_bits_zero(x, (count + s as u32).min(bits), depth - 1)
            }),
            Some(&Op::Cast(Cast::ZExt, x)) => self
                .int_bits(self.type_of(x))
                .is_some_and(|bits| self.low_bits_zero(x, count.min(bits), depth - 1)),
            Some(&Op::Bin(Bin::Mul, a, b)) => {
                if let Some((_, k)) = self.int_k(a) {
                    k == 0
                        || self.low_bits_zero(b, count.saturating_sub(k.trailing_zeros()), depth - 1)
                } else if let Some((_, k)) = self.int_k(b) {
                    k == 0
                        || self.low_bits_zero(a, count.saturating_sub(k.trailing_zeros()), depth - 1)
                } else {
                    aligned(a) || aligned(b)
                }
            }
            Some(&Op::Bin(Bin::Add | Bin::Sub | Bin::Or | Bin::Xor, a, b))
            | Some(&Op::Select(_, a, b)) => aligned(a) && aligned(b),
            Some(&Op::Bin(Bin::And, a, b)) => aligned(a) || aligned(b),
            Some(Op::Phi(incoming)) if !incoming.is_empty() => {
                incoming.iter().all(|&(inc, _)| {
                    if inc == v {
                        return true;
                    }
                    if let Some(&Op::Bin(Bin::Add | Bin::Sub | Bin::Or | Bin::Xor, a, b)) =
                        self.op_of(inc)
                    {
                        if a == v && aligned(b) {
                            return true;
                        }
                        if b == v && aligned(a) {
                            return true;
                        }
                    }
                    aligned(inc)
                })
            }
            _ => false,
        }
    }

    /// The sum in UMax(sum, term) is already at least term if it cannot wrap.
    pub(super) fn nonwrapping_max_sum(&self, op: &Op) -> Option<V> {
        let (a, b) = self.binary_i32_operands(op, 39)?;
        for (sum, term) in [(a, b), (b, a)] {
            if let Some(&Op::Bin(Bin::Add, x, y)) = self.op_of(sum)
                && (term == x || term == y)
                && self.add_cannot_wrap(x, y, 32, 8)
            {
                return Some(sum);
            }
        }
        None
    }

    /// Folds integer address operations and composes casts without changing width or signedness.
    pub(super) fn simplify_integer(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        if !bitcode_passes_enabled() {
            return None;
        }
        let inst = &self.insts[i as usize];
        match inst.op {
            Op::Cmp(pred::IULT, sum, base) => {
                let &Op::Bin(Bin::Add, a, b) = self.op_of(sum)? else {
                    return None;
                };
                let bits = self.int_bits(self.type_of(sum))?;
                if (base == a || base == b) && self.add_cannot_wrap(a, b, bits, 8) {
                    return Some(self.bool(false));
                }
                None
            }
            Op::Call(..) => {
                if let Some(sum) = self.nonwrapping_max_sum(&inst.op) {
                    return Some(sum);
                }
                let (x, limit) = self.umin_limit(&inst.op)?;
                if self.unsigned_max(x, 32, 6) <= limit {
                    return Some(x);
                }
                if self.int_k(x).is_some() {
                    return Some(self.k(inst.ty, 32, limit));
                }
                // UMin(UMin(input, inner), limit) is UMin(input, limit) only
                // when the outer clamp is at least as tight as the inner one
                // (LMB v0.6.3: a looser outer clamp must keep the inner one).
                if let V::Inst(inner) = x
                    && let Some((input, inner_limit)) =
                        self.umin_limit(&self.insts[inner as usize].op)
                    && limit <= inner_limit
                    && let Op::Call(_, args) = &mut self.insts[i as usize].op
                {
                    for arg in &mut args[1..] {
                        if *arg == x {
                            *arg = input;
                        }
                    }
                    *changed = true;
                }
                None
            }
            Op::Bin(outer @ (Bin::LShr | Bin::Shl), source, amount) => {
                let (bits @ 1..=64, shift) = self.int_k(amount)? else {
                    return None;
                };
                if shift >= u64::from(bits) {
                    return None;
                }
                if shift == 0 {
                    return Some(source);
                }
                let ty = inst.ty;
                let &Op::Bin(inner, a, b) = self.op_of(source)? else {
                    return None;
                };
                if inner == Bin::And {
                    // Drop an input mask only if every bit it could clear
                    // is already zero or shifted out of the destination.
                    let (x, k) = self
                        .int_k(b)
                        .map(|(_, k)| (a, k))
                        .or_else(|| self.int_k(a).map(|(_, k)| (b, k)))?;
                    let retained = if outer == Bin::LShr {
                        mask(bits) << shift
                    } else {
                        mask(bits) >> shift
                    };
                    let max = self.unsigned_max(x, bits, 6);
                    let possible = u64::MAX.checked_shr(max.leading_zeros()).unwrap_or(0);
                    let lost = possible & retained & !k;
                    if self.low_bits_zero(x, u64::BITS - lost.leading_zeros(), 5) {
                        self.insts[i as usize].op = Op::Bin(outer, x, amount);
                        *changed = true;
                    }
                    return None;
                }
                if !matches!(inner, Bin::LShr | Bin::Shl) {
                    return None;
                }
                let (_, first) = self.int_k(b)?;
                if first >= u64::from(bits) {
                    return None;
                }
                let (op, n) = if inner == outer {
                    if first + shift >= u64::from(bits) {
                        return Some(self.k(ty, bits, 0));
                    }
                    (outer, first + shift)
                } else {
                    // Opposite shifts cancel only when the inner shift
                    // discarded no information.
                    let exact = if inner == Bin::Shl {
                        self.unsigned_max(a, bits, 6) <= mask(bits) >> first
                    } else {
                        self.low_bits_zero(a, first as u32, 6)
                    };
                    if !exact {
                        return None;
                    }
                    if first == shift {
                        return Some(a);
                    }
                    (
                        if first > shift { inner } else { outer },
                        first.abs_diff(shift),
                    )
                };
                let k = self.k(ty, bits, n);
                self.insts[i as usize].op = Op::Bin(op, a, k);
                *changed = true;
                None
            }
            Op::Bin(Bin::And, a, b) => {
                let (x, bits, k) = self
                    .int_k(b)
                    .map(|(w, k)| (a, w, k))
                    .or_else(|| self.int_k(a).map(|(w, k)| (b, w, k)))?;
                let max = self.unsigned_max(x, bits, 6);
                let possible = u64::MAX.checked_shr(max.leading_zeros()).unwrap_or(0);
                let cleared = possible & !k;
                let count = u64::BITS - cleared.leading_zeros();
                self.low_bits_zero(x, count, 4).then_some(x)
            }
            Op::Cast(outer @ (Cast::Trunc | Cast::ZExt | Cast::SExt), V::Inst(inner)) => {
                let Op::Cast(extension @ (Cast::ZExt | Cast::SExt), x) =
                    self.insts[inner as usize].op
                else {
                    return None;
                };
                let cast = match outer {
                    Cast::Trunc => {
                        let to = self.int_bits(inst.ty)?;
                        let from = self.int_bits(self.type_of(x))?;
                        match to.cmp(&from) {
                            std::cmp::Ordering::Less => Cast::Trunc,
                            std::cmp::Ordering::Equal => return Some(x),
                            std::cmp::Ordering::Greater => extension,
                        }
                    }
                    Cast::SExt => extension,
                    Cast::ZExt if extension == Cast::ZExt => Cast::ZExt,
                    _ => return None,
                };
                self.insts[i as usize].op = Op::Cast(cast, x);
                *changed = true;
                None
            }
            _ => None,
        }
    }

    /// Points metadata at the replacements of `repl` (v0.6.3 `rewrite_inst_values`).
    pub(super) fn resolve_md_values(&mut self, repl: &[Option<V>]) {
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = resolve(repl, *v);
            }
        }
    }

    /// Unsigned upper bounds of every reached integer value of at most 32
    /// bits. Starts from "anything" and only ever lowers a bound to one
    /// computed from sound bounds, so every round, including one cut short,
    /// is sound; loop-carried values settle within the round limit or stay
    /// at the type's maximum.
    pub(super) fn u32_upper_bounds(&self) -> Vec<u32> {
        let mut hi = vec![u32::MAX; self.insts.len()];
        if self.blocks.is_empty() {
            return hi;
        }
        let tree = self.dominator_tree();
        for _ in 0..8 {
            let mut changed = false;
            for &b in &tree.order {
                for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    let inst = &self.insts[i as usize];
                    let Some(bits @ 1..=32) = self.int_bits(inst.ty) else {
                        continue;
                    };
                    let ty_max = if bits == 32 { u32::MAX } else { (1u32 << bits) - 1 };
                    let at = |v: V| bound_of(self, v, &hi);
                    let shift = |v: V| self.int_k(v).map(|(_, k)| k).filter(|&k| k < u64::from(bits));
                    let next = match &inst.op {
                        &Op::Bin(Bin::And, a, b) => at(a).min(at(b)),
                        &Op::Bin(Bin::Or | Bin::Xor, a, b) => {
                            let up = |x: u32| u32::MAX.checked_shr(x.leading_zeros()).unwrap_or(0);
                            up(at(a)) | up(at(b))
                        }
                        &Op::Bin(Bin::LShr, a, b) => shift(b).map_or(ty_max, |s| at(a) >> s),
                        &Op::Bin(Bin::Shl, a, b) => shift(b).map_or(ty_max, |s| {
                            let x = at(a);
                            if x <= ty_max >> s { x << s } else { ty_max }
                        }),
                        &Op::Bin(Bin::Add, a, b) => at(a).checked_add(at(b)).unwrap_or(ty_max),
                        &Op::Bin(Bin::Mul, a, b) => at(a).checked_mul(at(b)).unwrap_or(ty_max),
                        &Op::Bin(Bin::UDiv, a, b) => match self.int_k(b) {
                            Some((_, d)) if d > 0 && d <= u64::from(u32::MAX) => at(a) / d as u32,
                            _ => ty_max,
                        },
                        &Op::Bin(Bin::URem, a, b) => match self.int_k(b) {
                            Some((_, d)) if d > 0 && d <= u64::from(u32::MAX) => {
                                at(a).min(d as u32 - 1)
                            }
                            _ => ty_max,
                        },
                        &Op::Cast(Cast::ZExt, x) => {
                            let from = self
                                .int_bits(self.type_of(x))
                                .filter(|&w| w < 32)
                                .map_or(u32::MAX, |w| (1u32 << w) - 1);
                            at(x).min(from)
                        }
                        &Op::Cast(Cast::Trunc, x) => at(x),
                        &Op::Select(_, a, b) => at(a).max(at(b)),
                        Op::Phi(incoming) if !incoming.is_empty() => {
                            incoming.iter().map(|&(x, _)| at(x)).max().unwrap_or(ty_max)
                        }
                        Op::Call(f, args) if self.funcs[*f as usize].name.starts_with("dx.op.") => {
                            let code = args.first().and_then(|&a| self.int_k(a)).map(|(_, c)| c);
                            match (code, args.len()) {
                                // WaveGetLaneIndex / WaveGetLaneCount: sound for any wave size.
                                (Some(111), 1) => MAX_WAVE_LANES - 1,
                                (Some(112), 1) => MAX_WAVE_LANES,
                                // UMin / UMax.
                                (Some(40), 3) => at(args[1]).min(at(args[2])),
                                (Some(39), 3) => at(args[1]).max(at(args[2])),
                                // Ubfe(width, offset, value): the width is taken modulo 32.
                                (Some(52), 4) => match self.int_k(args[1]).map(|(_, w)| w & 31) {
                                    Some(w) => (1u32 << w) - 1,
                                    None => ty_max,
                                },
                                // LegacyF32ToF16 gives the 16 bits of a half.
                                (Some(130), 2) => 0xFFFF,
                                _ => ty_max,
                            }
                        }
                        _ => ty_max,
                    }
                    .min(ty_max);
                    if next < hi[i as usize] {
                        hi[i as usize] = next;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        hi
    }

    /// LMB v0.6.3 lever 10 (`u32_range`): removes `UMin(x, K)` where the
    /// [`Self::u32_upper_bounds`] lattice proves `x <= K`, including clamps
    /// of loop-carried and deep address chains [`Self::unsigned_max`]'s
    /// bounded recursion cannot see through.
    pub(super) fn strip_redundant_u32_clamps(&mut self) -> bool {
        if self.blocks.is_empty() || !bitcode_passes_enabled() {
            return false;
        }
        let hi = self.u32_upper_bounds();
        let reached = self.reached();
        let mut repl = vec![None; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                let inst = &self.insts[i as usize];
                if self.int_bits(inst.ty) != Some(32) {
                    continue;
                }
                if let Some((x, limit)) = self.umin_limit(&inst.op)
                    && self.int_bits(self.type_of(x)) == Some(32)
                    && u64::from(bound_of(self, x, &hi)) <= limit
                {
                    repl[i as usize] = Some(x);
                } else if let Op::Bin(Bin::And, a, b) = inst.op {
                    for (x, k) in [(a, b), (b, a)] {
                        if let Some((32, k)) = self.int_k(k) {
                            let max = bound_of(self, x, &hi);
                            let possible = u32::MAX.checked_shr(max.leading_zeros()).unwrap_or(0);
                            let lost = possible & !(k as u32);
                            if self.low_bits_zero(x, 32 - lost.leading_zeros(), 4) {
                                repl[i as usize] = Some(x);
                                break;
                            }
                        }
                    }
                }
            }
        }
        if repl.iter().all(Option::is_none) {
            return false;
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&i| repl[i as usize].is_none());
        }
        self.rewrite_values(&repl);
        self.resolve_md_values(&repl);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::shader::Shader;

    /// Forces the passes on for one test, whatever `LARP_BITCODE_PASSES` says.
    struct On(Option<bool>);

    impl Drop for On {
        fn drop(&mut self) {
            PASSES_OVERRIDE.with(|o| o.set(self.0));
        }
    }

    fn on() -> On {
        On(PASSES_OVERRIDE.with(|o| o.replace(Some(true))))
    }

    fn umin(s: &mut Shader, b: usize, x: V, k: u32) -> V {
        let k = s.m.i32(k);
        let i32t = s.t.i32;
        s.op(b, "binary.i32", Attr::ReadNone, i32t, 40, &[x, k])
    }

    fn inst(v: V) -> u32 {
        let V::Inst(i) = v else { unreachable!() };
        i
    }

    fn call_args(m: &Module, v: V) -> Vec<V> {
        match &m.insts[inst(v) as usize].op {
            Op::Call(_, args) => args.clone(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn late_umad_only_drops_masks_hidden_by_the_final_reduction() {
        let _on = on();
        for case in ["low", "wider", "input", "result", "metadata", "other_opcode"] {
            let mut s = Shader::new(false);
            let b = s.m.new_block();
            let ty = s.t.i32;
            let ptr = s.m.global("out", ty, 3);
            let x = s.m.load(b, ptr);
            let low = s.m.i32(0x00ff_ffff);
            let input = s.m.bin(b, Bin::And, x, low);
            let k = s.m.i32(12_616_645);
            let add = s.m.i32(1_013_904_223);
            let code = if case == "other_opcode" { 52 } else { 49 };
            let mad = s.op(b, "tertiary.i32", Attr::ReadNone, ty, code, &[k, input, add]);
            let mask = if case == "wider" { s.m.i32(0x0fff_ffff) } else { low };
            let output = s.m.bin(b, Bin::And, mask, mad);
            s.m.store(b, ptr, output);
            match case {
                "input" => s.m.store(b, ptr, input),
                "result" => s.m.store(b, ptr, mad),
                "metadata" => { s.m.md_value(mad); }
                _ => {}
            }
            s.m.terminate(b, Term::Ret);
            let mut repl = vec![None; s.m.insts.len()];
            s.m.late_umad_masks(&s.m.heap_index_kinds(), &mut repl);
            assert_eq!(repl[inst(input) as usize], (case == "low").then_some(x), "{case}");
            assert_eq!(repl[inst(output) as usize], None);
        }
    }

    #[test]
    fn shifted_fields_only_cancel_when_no_bits_are_lost() {
        let _on = on();
        let mut m = Module::default();
        let b = m.new_block();
        let ty = m.int(32);
        let ptr = m.global("x", ty, 3);
        let x = m.load(b, ptr);
        let four = m.i32(4);
        let eight = m.i32(8);
        let high = m.i32(!15);
        let low = m.i32(255);
        let aligned = m.bin(b, Bin::And, x, high);
        let small = m.bin(b, Bin::And, x, low);
        for (a, inner, outer, exact) in [
            (aligned, Bin::LShr, Bin::Shl, true),
            (x, Bin::LShr, Bin::Shl, false),
            (small, Bin::Shl, Bin::LShr, true),
            (x, Bin::Shl, Bin::LShr, false),
        ] {
            let v = m.bin(b, inner, a, four);
            let result = m.bin(b, outer, v, four);
            let mut changed = false;
            assert_eq!(
                m.simplify_integer(inst(result), &mut changed),
                exact.then_some(a)
            );
            assert!(!changed);
        }
        let left = m.bin(b, Bin::Shl, small, eight);
        let net = m.bin(b, Bin::LShr, left, four);
        let mut changed = false;
        assert_eq!(m.simplify_integer(inst(net), &mut changed), None);
        assert!(changed);
        assert!(matches!(m.op_of(net), Some(&Op::Bin(Bin::Shl, v, s)) if v == small && s == four));
        let invalid = m.i32(32);
        let bad = m.bin(b, Bin::Shl, left, invalid);
        assert_eq!(m.simplify_integer(inst(bad), &mut false), None);
        m.terminate(b, Term::Ret);
        assert_eq!(m.ssa_check(), Ok(()));
    }

    #[test]
    fn shift_only_drops_masks_outside_the_observed_field() {
        let _on = on();
        let mut m = Module::default();
        let b = m.new_block();
        let ty = m.int(32);
        let ptr = m.global("x", ty, 3);
        let x = m.load(b, ptr);
        let eight = m.i32(8);
        for (op, mask, remove) in [
            (Bin::LShr, 0xffff_ff00, true),
            (Bin::LShr, 0xffff_fe00, false),
            (Bin::Shl, 0x00ff_ffff, true),
            (Bin::Shl, 0x00ff_fffe, false),
        ] {
            let mask = m.i32(mask);
            let field = m.bin(b, Bin::And, mask, x);
            let shifted = m.bin(b, op, field, eight);
            let mut changed = false;
            assert_eq!(m.simplify_integer(inst(shifted), &mut changed), None);
            assert_eq!(changed, remove);
            assert!(matches!(m.op_of(shifted), Some(&Op::Bin(_, v, _))
                if v == if remove { x } else { field }));
        }
    }

    #[test]
    fn late_exact_copies_keep_types_metadata_and_phi_dominance() {
        let _on = on();
        let mut s = Shader::new(false);
        let b = s.entry;
        let [l, r, join] = std::array::from_fn(|_| s.m.new_block());
        let h = s.user_data_handle();
        let z = s.m.i32(0);
        let row = s.op(
            b,
            "cbufferLoadLegacy.i32",
            Attr::ReadOnly,
            s.t.cbuf_ret,
            59,
            &[h, z],
        );
        let x = s.m.extract(b, row, 0);
        let copy = s.m.extract(b, row, 0);
        let other = s.m.extract(b, row, 1);
        let a = s.m.cast(b, Cast::Bitcast, x, s.t.f32);
        let dup = s.m.cast(b, Cast::Bitcast, copy, s.t.f32);
        let c = s.m.cmp(b, pred::NE, other, z);
        let identity = s.m.select(b, c, a, dup);
        let yes = s.m.bool(true);
        let selected = s.m.select(b, yes, identity, dup);
        s.m.terminate(b, Term::CondBr(c, l, r));
        s.m.terminate(l, Term::Br(join));
        s.m.terminate(r, Term::Br(join));
        let phi = s.m.phi(join, s.t.f32);
        s.m.set_phi(phi, vec![(selected, l), (a, r)]);
        s.m.md_value(phi);
        let ptr = s.m.global("out", s.t.f32, 3);
        s.m.store(join, ptr, phi);
        s.m.terminate(join, Term::Ret);
        assert!(s.m.fold_exact_copies());
        assert!(s.m.blocks[join].phis.is_empty());
        assert!(s.m.blocks[b].body.contains(&inst(other)));
        assert!(
            s.m.mds
                .iter()
                .any(|md| matches!(md, MdDef::Value(_, v) if *v == a))
        );
        assert!(
            matches!(s.m.insts[s.m.blocks[join].body[0] as usize].op, Op::Store(_, v) if v == a)
        );
        assert!(!s.m.fold_exact_copies());
        assert_eq!(s.m.ssa_check(), Ok(()));
    }

    #[test]
    fn switch_values_parse_both_polarities() {
        for on in [None, Some(""), Some("1"), Some(" on "), Some("TRUE")] {
            assert!(switch_default_on(on), "{on:?}");
        }
        for off in ["0", "off", "OFF", " false ", "No"] {
            assert!(!switch_default_on(Some(off)), "{off:?}");
            assert!(!switch_opt_in(Some(off)), "{off:?}");
        }
        assert!(!switch_opt_in(None));
        for on in ["1", "on", " Yes ", "true"] {
            assert!(switch_opt_in(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn nested_clamp_keeps_a_tighter_inner_limit() {
        let _on = on();
        let mut s = Shader::new(false);
        let b = s.entry;
        let i32t = s.t.i32;
        let ptr = s.m.global("offset", i32t, 3);
        let x = s.m.load(b, ptr);
        // UMin(UMin(x, 10), 20) is UMin(x, 10): the outer clamp never acts.
        let tight = umin(&mut s, b, x, 10);
        let loose = umin(&mut s, b, tight, 20);
        // UMin(UMin(x, 20), 10) is UMin(x, 10): the inner one never acts.
        let wide = umin(&mut s, b, x, 20);
        let narrow = umin(&mut s, b, wide, 10);
        s.m.terminate(b, Term::Ret);

        let mut changed = false;
        // The outer clamp is redundant: the bound of the inner clamp proves it.
        assert_eq!(s.m.simplify_integer(inst(loose), &mut changed), Some(tight));
        assert!(!changed);
        // A looser outer clamp must never replace a tighter inner one.
        let before = call_args(&s.m, loose);
        assert_eq!(before[1], tight, "UMin(UMin(x, 10), 20) must keep its inner clamp");

        assert_eq!(s.m.simplify_integer(inst(narrow), &mut changed), None);
        assert!(changed);
        assert_eq!(call_args(&s.m, narrow)[1], x, "UMin(UMin(x, 20), 10) reads x");
    }

    #[test]
    fn disabled_switch_leaves_every_pass_inert() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let i32t = s.t.i32;
        let ptr = s.m.global("offset", i32t, 3);
        let x = s.m.load(b, ptr);
        let mask = s.m.i32(255);
        let small = s.m.bin(b, Bin::And, x, mask);
        let clamp = umin(&mut s, b, small, 255);
        s.m.store(b, ptr, clamp);
        s.m.terminate(b, Term::Ret);
        with_bitcode_passes(false, || {
            assert_eq!(s.m.simplify_integer(inst(clamp), &mut false), None);
            assert!(!s.m.strip_redundant_u32_clamps());
            assert!(!s.m.remove_guarded_selects());
            assert!(!s.m.retype_float_joins());
            assert!(!s.m.fold_exact_copies());
        });
        with_bitcode_passes(true, || {
            assert_eq!(s.m.simplify_integer(inst(clamp), &mut false), Some(small));
        });
    }

    /// A chain of selects deeper than `unsigned_max`'s recursion, carried
    /// round a loop: only the whole-function lattice bounds it.
    #[test]
    fn lattice_strips_clamps_of_deep_and_loop_carried_values_only_when_proven() {
        let _on = on();
        let mut s = Shader::new(false);
        let entry = s.entry;
        let header = s.m.new_block();
        let exit = s.m.new_block();
        let i32t = s.t.i32;
        let ptr = s.m.global("offset", i32t, 3);
        let seed = s.m.load(entry, ptr);
        let zero = s.m.i32(0);
        let lane = s.op(entry, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        s.m.terminate(entry, Term::Br(header));

        let i = s.m.phi(header, i32t);
        let one = s.m.i32(1);
        let next = s.m.bin(header, Bin::Add, i, one);
        let k63 = s.m.i32(63);
        let wrapped = s.m.bin(header, Bin::And, next, k63);
        let c = s.m.cmp(header, pred::NE, seed, zero);
        let mut deep = wrapped;
        for n in 0..10 {
            let k = s.m.i32(n);
            deep = s.m.select(header, c, deep, k);
        }
        let deep_kept = umin(&mut s, header, deep, 62);
        let deep_gone = umin(&mut s, header, deep, 63);
        let lane_gone = umin(&mut s, header, lane, 127);
        let lane_kept = umin(&mut s, header, lane, 31);
        let raw_kept = umin(&mut s, header, seed, 0x7fff_ffc0);
        for v in [deep_kept, deep_gone, lane_gone, lane_kept, raw_kept] {
            s.m.store(header, ptr, v);
        }
        let more = s.m.cmp(header, pred::NE, next, k63);
        s.m.terminate(header, Term::CondBr(more, header, exit));
        s.m.set_phi(i, vec![(zero, entry), (wrapped, header)]);
        s.m.terminate(exit, Term::Ret);
        assert!(s.m.unsigned_max(deep, 32, 6) > 63, "fixture must defeat the recursion");

        assert!(s.m.strip_redundant_u32_clamps());
        let stored: Vec<V> = s.m.blocks[header]
            .body
            .iter()
            .filter_map(|&id| match s.m.insts[id as usize].op {
                Op::Store(_, v) => Some(v),
                _ => None,
            })
            .collect();
        assert_eq!(stored, [deep_kept, deep, lane, lane_kept, raw_kept]);
        assert!(s.m.ssa_check().is_ok());
        assert!(!s.m.strip_redundant_u32_clamps());
    }

    #[test]
    fn guarded_select_takes_the_demanded_side_unless_metadata_reads_it() {
        let _on = on();
        for named in [false, true] {
            let mut m = Module::default();
            let b = m.new_block();
            let i32t = m.int(32);
            let ptr = m.global("out", i32t, 3);
            let x = m.load(b, ptr);
            let y = m.load(b, ptr);
            let z = m.load(b, ptr);
            let zero = m.i32(0);
            let c = m.cmp(b, pred::NE, x, zero);
            let inner = m.select(b, c, y, z);
            let outer = m.select(b, c, inner, x);
            m.store(b, ptr, outer);
            m.terminate(b, Term::Ret);
            if named {
                m.md_value(inner);
            }
            assert_eq!(m.remove_guarded_selects(), !named);
            let Op::Select(_, t, _) = m.insts[inst(outer) as usize].op else {
                unreachable!()
            };
            assert_eq!(t, if named { inner } else { y });
            assert!(m.ssa_check().is_ok());
        }
    }

    #[test]
    fn flip_terminal_not_preserves_edge_values_and_other_users() {
        let _on = on();
        for shared in [false, true] {
            let mut m = Module::default();
            let [entry, yes, no] = std::array::from_fn(|_| m.new_block());
            let ty = m.int(1);
            let ptr = m.global("flag", ty, 3);
            let c = m.load(entry, ptr);
            let one = m.bool(true);
            let inv = m.bin(entry, Bin::Xor, one, c);
            m.terminate(entry, Term::CondBr(inv, yes, no));
            if shared {
                m.store(yes, ptr, inv);
            }
            m.terminate(yes, Term::Ret);
            m.terminate(no, Term::Ret);
            assert_eq!(m.fold_exact_copies(), !shared);
            m.drop_dead();
            let expected = if shared { (inv, yes, no) } else { (c, no, yes) };
            assert!(matches!(m.blocks[entry].term, Some(Term::CondBr(v, t, f))
                if (v, t, f) == expected));
            assert_eq!(m.blocks[entry].body.contains(&inst(inv)), shared);
            assert!(!m.fold_exact_copies());
            assert_eq!(m.ssa_check(), Ok(()));
        }
    }

    #[test]
    fn float_joins_retype_and_drop_their_casts() {
        let _on = on();
        let mut m = Module::default();
        let [entry, left, right, join] = std::array::from_fn(|_| m.new_block());
        let f32t = m.float();
        let i32t = m.int(32);
        let fptr = m.global("in", f32t, 3);
        let a = m.load(entry, fptr);
        let b = m.load(entry, fptr);
        let ia = m.cast(entry, Cast::Bitcast, a, i32t);
        let ib = m.cast(entry, Cast::Bitcast, b, i32t);
        let zero = m.f32(0);
        let c = m.cmp(entry, pred::OGT, a, zero);
        m.terminate(entry, Term::CondBr(c, left, right));
        m.terminate(left, Term::Br(join));
        m.terminate(right, Term::Br(join));
        let phi = m.phi(join, i32t);
        m.set_phi(phi, vec![(ia, left), (ib, right)]);
        let back = m.cast(join, Cast::Bitcast, phi, f32t);
        m.store(join, fptr, back);
        m.terminate(join, Term::Ret);

        assert!(m.retype_float_joins());
        assert_eq!(m.insts[inst(phi) as usize].ty, f32t);
        let Op::Phi(incoming) = &m.insts[inst(phi) as usize].op else {
            unreachable!()
        };
        assert_eq!(incoming.as_slice(), [(a, left), (b, right)]);
        assert!(!m.blocks[join].body.contains(&inst(back)), "replaced cast left the body");
        assert!(matches!(
            m.blocks[join].body.iter().find_map(|&i| match m.insts[i as usize].op {
                Op::Store(_, v) => Some(v),
                _ => None,
            }),
            Some(v) if v == phi
        ));
        assert!(m.ssa_check().is_ok());
    }

    #[test]
    fn float_join_with_an_integer_use_keeps_its_type() {
        let _on = on();
        let mut m = Module::default();
        let [entry, left, right, join] = std::array::from_fn(|_| m.new_block());
        let f32t = m.float();
        let i32t = m.int(32);
        let fptr = m.global("in", f32t, 3);
        let iptr = m.global("bits", i32t, 3);
        let a = m.load(entry, fptr);
        let ia = m.cast(entry, Cast::Bitcast, a, i32t);
        let zero = m.f32(0);
        let c = m.cmp(entry, pred::OGT, a, zero);
        m.terminate(entry, Term::CondBr(c, left, right));
        m.terminate(left, Term::Br(join));
        m.terminate(right, Term::Br(join));
        let phi = m.phi(join, i32t);
        let k = m.i32(7);
        m.set_phi(phi, vec![(ia, left), (k, right)]);
        let back = m.cast(join, Cast::Bitcast, phi, f32t);
        m.store(join, fptr, back);
        m.store(join, iptr, phi);
        m.terminate(join, Term::Ret);
        assert!(!m.retype_float_joins());
        assert_eq!(m.insts[inst(phi) as usize].ty, i32t);
    }
}
