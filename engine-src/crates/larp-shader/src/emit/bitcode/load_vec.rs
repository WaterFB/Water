//! Raw byte-address loads. Adapted from larp-more-better v0.6.1
//! W4-LOAD-VECTORIZE-ALIGN (GPL-3.0-or-later).
//!
//! Only combine demanded consecutive dwords. DXIL raw buffer bounds are
//! per component, so a partial read still returns zero for exactly the
//! out-of-view dwords. A status result, structured offset, gap, changing
//! clamp, or possible wrap invalidates that equivalence.
//!
//! Wave 4 audit against larp-more-better v0.6.3 `load_vec.rs`
//! (GPL-3.0-or-later): its `LARP_E3_LOAD_VEC_WIDE` rules (i32 runs, the
//! 192-instruction uniform span, shifted and clamped offsets, table spans)
//! use the per-hash span and pressure budget. Even short runs must keep
//! the block peak neutral by default. Only an explicit wide opt-in allows
//! growth, and then only strictly inside the current occupancy tier.

use std::collections::BTreeMap;

use super::opt::pressure::{HALF_REG, block_register_peaks, keeps_occupancy};
use super::opt::{Effect, LOADS, WidenTrial};
use super::{Bin, Cast, Const, Module, Op, Term, TypeDef, V, for_each_operand, pred, successors};
use crate::emit::shader::{
    ROOT_CBV_SPACE, SHIFT_STRUCTURE, SLOT_SHIFTS, SLOT_STRIDES_COUNT, SLOT_TABLES,
};

const MAX_SPAN: usize = 64;
const UNIFORM_SPAN: usize = 192;
const RAW_LIMIT: u32 = 0x7fff_ffc0;
const TABLE_BYTES: u32 = 1 << 29;

// A span override controls search distance, never the safety checks.
// Older coalescers lack wave uniformity proofs and take only the short span.
pub(super) fn load_span() -> usize {
    crate::emit::by_hash::current_tune()
        .and_then(|tv| tv.load_vec_span)
        .map_or(UNIFORM_SPAN, usize::from)
}

pub(super) fn short_span() -> usize {
    load_span().min(MAX_SPAN)
}

pub(super) fn wide_requested() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_E3_LOAD_VEC_WIDE").is_ok_and(|v| v.trim() == "1"))
}

pub(super) fn widening_fits(before: usize, after: usize, wide: bool) -> bool {
    if after <= before {
        return true;
    }
    // Keep a register of slack at every allocation boundary, including
    // Ada's 40/48/64/80 steps. Count half registers before rounding.
    let limit = before.div_ceil(HALF_REG).max(1).next_multiple_of(8);
    wide && after.div_ceil(HALF_REG) < limit && keeps_occupancy(before, after)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Facts {
    zeros: u32,
    max: u32,
}

impl Facts {
    const UNKNOWN: Self = Self {
        zeros: 0,
        max: u32::MAX,
    };
    const ZERO: Self = Self { zeros: 32, max: 0 };

    fn new(zeros: u32, max: u32) -> Self {
        let zeros = zeros.min(32);
        // Round the upper bound down to the known multiple, including
        // when a multiply/shift may have discarded high bits.
        Self {
            zeros,
            max: max & u32::MAX.checked_shl(zeros).unwrap_or(0),
        }
    }

    fn join(self, rhs: Self) -> Self {
        Self {
            zeros: self.zeros.min(rhs.zeros),
            max: self.max.max(rhs.max),
        }
    }

    fn bin(self, op: Bin, rhs: Self, constant: Option<u32>) -> Self {
        let common = self.zeros.min(rhs.zeros);
        let (a, b) = (self.max, rhs.max);
        match op {
            Bin::Add => Self::new(common, a.saturating_add(b)),
            Bin::Sub => Self::new(common, u32::MAX),
            Bin::And => Self::new(self.zeros.max(rhs.zeros), a.min(b)),
            Bin::Or | Bin::Xor => Self::new(common, a.saturating_add(b)),
            Bin::Mul => Self::new(self.zeros + rhs.zeros, a.saturating_mul(b)),
            Bin::Shl | Bin::LShr => match constant {
                Some(k) if k < 32 && op == Bin::Shl => {
                    Self::new(self.zeros + k, a.saturating_mul(1 << k))
                }
                Some(k) if k < 32 => Self::new(self.zeros.saturating_sub(k), a >> k),
                _ => Self::UNKNOWN,
            },
            Bin::URem if constant.is_some_and(|k| k > 0) => Self::new(0, a.min(b - 1)),
            Bin::UDiv if constant.is_some_and(|k| k > 0) => Self::new(0, a / b),
            _ => Self::UNKNOWN,
        }
    }
}

#[derive(Clone, Copy)]
enum RawBase {
    Heap,
    RootSrv(u32),
    RootUav,
    Other,
}

#[derive(Clone, Copy, Default)]
enum Uses {
    #[default]
    None,
    One(u32),
    Several,
    Invalid,
}

#[derive(Clone, Copy)]
struct Load {
    id: u32,
    pos: usize,
    delta: u32,
}

impl Module {
    #[allow(dead_code)] // Wired into the optimiser by the coordinator.
    pub(crate) fn optimize_raw_loads_and_alignment(&mut self, passes: u32) -> bool {
        if !crate::emit::lower::env_switch_on("LARP_LOAD_VEC_ALIGN") {
            return false;
        }
        let mut changed = false;
        if passes & LOADS != 0 && load_span() != 0 {
            changed = self.join_table_words() != 0;
            changed |= self.fuse_cbuffer_rows(false);
            changed |= self.vectorize_raw_loads();
        }
        changed | (self.propagate_raw_alignment() != 0)
    }

    fn raw_op(&self, v: V) -> Option<&Op> {
        let V::Inst(i) = v else { return None };
        Some(&self.insts[i as usize].op)
    }

    fn raw_k(&self, v: V) -> Option<u32> {
        let (32, k) = self.int_k(v)? else { return None };
        Some(k as u32)
    }

    fn raw_field(&self, v: V, field: usize) -> Option<V> {
        let V::Const(c) = v else { return None };
        let Const::Aggregate(fields) = &self.consts[c as usize].1 else {
            return None;
        };
        Some(V::Const(*fields.get(field)?))
    }

    // Only plain RawBuffer SRVs/UAVs. Structured, coherent and ordered views
    // have different addressing or ordering requirements.
    fn raw_base(&self, handle: V) -> Option<RawBase> {
        let Op::Call(f, args) = self.raw_op(handle)? else {
            return None;
        };
        let &[_, source, props] = args.as_slice() else {
            return None;
        };
        if self.funcs[*f as usize].name != "dx.op.annotateHandle"
            || !matches!(self.raw_k(self.raw_field(props, 0)?), Some(11 | 0x100b))
        {
            return None;
        }
        let Some(Op::Call(f, args)) = self.raw_op(source) else {
            return Some(RawBase::Other);
        };
        match (self.funcs[*f as usize].name.as_str(), args.as_slice()) {
            ("dx.op.createHandleFromHeap", [_, _, sampler, _])
                if self.int_k(*sampler) == Some((1, 0)) =>
            {
                Some(RawBase::Heap)
            }
            ("dx.op.createHandleFromBinding", [_, bind, index, _]) => {
                let slot = self.raw_k(self.raw_field(*bind, 0)?)?;
                if self.raw_k(self.raw_field(*bind, 1)?) != Some(slot)
                    || self.raw_k(*index) != Some(slot)
                    || self.raw_k(self.raw_field(*bind, 2)?) != Some(ROOT_CBV_SPACE)
                {
                    return Some(RawBase::Other);
                }
                match self.int_k(self.raw_field(*bind, 3)?) {
                    Some((8, 0)) => Some(RawBase::RootSrv(slot)),
                    Some((8, 1)) => Some(RawBase::RootUav),
                    _ => None,
                }
            }
            _ => Some(RawBase::Other),
        }
    }

    fn raw_undef(&self, v: V) -> bool {
        matches!(v, V::Const(c) if matches!(self.consts[c as usize].1, Const::Undef))
    }

    fn raw_shift_word(&self, v: V, facts: &[Facts]) -> bool {
        let Some(&Op::Extract(load, lane @ 0..=3)) = self.raw_op(v) else {
            return false;
        };
        let Some(Op::Call(f, args)) = self.raw_op(load) else {
            return false;
        };
        let &[_, h, addr, unused, mask, _] = args.as_slice() else {
            return false;
        };
        // A root SRV has no hardware bounds check. Only use the host's
        // value range for an aligned dword inside the shift table.
        let offset = self.raw_facts(facts, addr);
        if offset.zeros < 2 || offset.max > 4 * (SLOT_STRIDES_COUNT - lane - 1) {
            return false;
        }
        matches!(
            self.funcs[*f as usize].name.as_str(),
            "dx.op.rawBufferLoad.i32" | "dx.op.rawBufferLoad.f32"
        ) && self.raw_undef(unused)
            && self
                .int_k(mask)
                .is_some_and(|(bits, m)| bits == 8 && m & (1 << lane) != 0)
            && matches!(self.raw_base(h), Some(RawBase::RootSrv(r)) if r == u32::from(SLOT_SHIFTS))
    }

    fn raw_facts(&self, facts: &[Facts], v: V) -> Facts {
        if let V::Inst(i) = v {
            facts[i as usize]
        } else if let Some(k) = self.raw_k(v) {
            Facts::new(k.trailing_zeros(), k)
        } else {
            Facts::UNKNOWN
        }
    }

    fn raw_transfer(&self, id: u32, facts: &[Facts], reached: &[bool]) -> Facts {
        let get = |v| self.raw_facts(facts, v);
        match &self.insts[id as usize].op {
            Op::Phi(inc) => inc
                .iter()
                .filter(|(_, b)| reached[*b])
                .map(|&(v, _)| get(v))
                .reduce(Facts::join)
                .unwrap_or(Facts::UNKNOWN),
            Op::Select(_, a, b) => get(*a).join(get(*b)),
            Op::Bin(op, a, b) => get(*a).bin(*op, get(*b), self.raw_k(*b)),
            Op::Cast(Cast::ZExt, v) => match self.types[self.type_of(*v).0 as usize] {
                TypeDef::Int(n) if n < 32 => Facts::new(0, (1 << n) - 1),
                _ => Facts::UNKNOWN,
            },
            // t253 also carries a ray-tracing sentinel. Never infer extra
            // alignment from a runtime view bias.
            Op::Extract(..) if self.raw_shift_word(V::Inst(id), facts) => {
                Facts::new(0, SHIFT_STRUCTURE.max(12))
            }
            Op::Cast(Cast::Bitcast, v) if self.raw_shift_word(*v, facts) => {
                Facts::new(0, SHIFT_STRUCTURE.max(12))
            }
            Op::Call(f, args) => match (self.funcs[*f as usize].name.as_str(), args.as_slice()) {
                ("dx.op.binary.i32", [code, a, b]) => {
                    let (a, b) = (get(*a), get(*b));
                    match self.raw_k(*code) {
                        Some(39) => a.join(b),                                          // UMax
                        Some(40) => Facts::new(a.zeros.min(b.zeros), a.max.min(b.max)), // UMin
                        _ => Facts::UNKNOWN,
                    }
                }
                ("dx.op.tertiary.i32", [code, a, b, c])
                    if matches!(self.raw_k(*code), Some(48 | 49)) =>
                {
                    get(*a)
                        .bin(Bin::Mul, get(*b), None)
                        .bin(Bin::Add, get(*c), None)
                }
                ("dx.op.threadIdInGroup.i32" | "dx.op.flattenedThreadIdInGroup.i32", _) => {
                    Facts::new(0, 1023)
                }
                ("dx.op.waveGetLaneIndex", _) => Facts::new(0, 127),
                _ => Facts::UNKNOWN,
            },
            _ => Facts::UNKNOWN,
        }
    }

    // Optimistic fixed point for loop phis. Widen growing ranges after
    // eight sweeps. No optimistic fact may escape an unfinished analysis.
    fn raw_analysis(&self, reached: &[bool]) -> Vec<Facts> {
        let mut facts = vec![Facts::UNKNOWN; self.insts.len()];
        let mut ids = Vec::new();
        for (b, block) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &id in block.phis.iter().chain(&block.body) {
                if Some(self.insts[id as usize].ty) == self.ty_i32 {
                    facts[id as usize] = Facts::ZERO;
                    ids.push(id);
                }
            }
        }
        for pass in 0..34 {
            let mut changed = false;
            for &id in &ids {
                let next = self.raw_transfer(id, &facts, reached);
                let old = &mut facts[id as usize];
                let mut joined = old.join(next);
                if pass >= 8 && joined.max > old.max {
                    joined.max = u32::MAX;
                }
                if joined != *old {
                    *old = joined;
                    changed = true;
                }
            }
            if !changed {
                return facts;
            }
        }
        facts.fill(Facts::UNKNOWN);
        facts
    }

    /// raw_window and root UAV binding round down to 16 bytes. The system
    /// SRVs are whole host buffers. Keep title SRVs at their original alignment.
    #[allow(dead_code)]
    pub(crate) fn propagate_raw_alignment(&mut self) -> usize {
        let reached = self.reached();
        let mut facts = None;
        let mut upgrades = Vec::new();
        for (b, block) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &id in &block.body {
                let Op::Call(f, args) = &self.insts[id as usize].op else {
                    continue;
                };
                let at = match (self.funcs[*f as usize].name.as_str(), args.len()) {
                    ("dx.op.rawBufferLoad.f32" | "dx.op.rawBufferLoad.i32", 6)
                        if self.raw_k(args[0]) == Some(139) =>
                    {
                        5
                    }
                    ("dx.op.rawBufferStore.f32" | "dx.op.rawBufferStore.i32", 10)
                        if self.raw_k(args[0]) == Some(140) =>
                    {
                        9
                    }
                    _ => continue,
                };
                let cap = match self.int_k(args[at - 1]) {
                    Some((8, 3)) => 3,
                    Some((8, 7 | 15)) => 4,
                    _ => continue,
                };
                if !self.raw_undef(args[3]) {
                    continue;
                }
                match self.raw_base(args[1]) {
                    Some(RawBase::Heap | RawBase::RootUav) => {}
                    Some(RawBase::RootSrv(r)) if (u32::from(SLOT_TABLES)..=255).contains(&r) => {}
                    _ => continue,
                }
                let facts = facts.get_or_insert_with(|| self.raw_analysis(&reached));
                let align = 1 << self.raw_facts(facts, args[2]).zeros.min(cap);
                if self
                    .raw_k(args[at])
                    .is_some_and(|old| old >= 4 && old < align)
                {
                    upgrades.push((id, at, align));
                }
            }
        }
        for &(id, at, align) in &upgrades {
            let value = self.i32(align);
            if let Op::Call(_, args) = &mut self.insts[id as usize].op {
                args[at] = value;
            }
        }
        upgrades.len()
    }

    // A status extraction observes the entire operation. Even a single such
    // use (or passing the aggregate through a phi) rules out changing its mask.
    fn raw_uses(&self) -> Vec<Uses> {
        let mut uses = vec![Uses::None; self.insts.len()];
        for md in &self.mds {
            if let super::MdDef::Value(_, V::Inst(id)) = *md {
                uses[id as usize] = Uses::Invalid;
            }
        }
        for block in &self.blocks {
            for &id in block.phis.iter().chain(&block.body) {
                match &self.insts[id as usize].op {
                    Op::Extract(V::Inst(src), 0) => {
                        let slot = &mut uses[*src as usize];
                        *slot = match slot {
                            Uses::None => Uses::One(id),
                            Uses::Invalid => Uses::Invalid,
                            _ => Uses::Several,
                        };
                    }
                    op => for_each_operand(op, |v| {
                        if let V::Inst(i) = v {
                            uses[i as usize] = Uses::Invalid;
                        }
                    }),
                }
            }
            if let Some(Term::CondBr(V::Inst(i), ..)) = block.term {
                uses[i as usize] = Uses::Invalid;
            }
        }
        uses
    }

    fn raw_scalar(&self, id: u32) -> Option<(u32, V, V)> {
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return None;
        };
        let &[code, h, addr, unused, mask, align] = args.as_slice() else {
            return None;
        };
        if !matches!(
            self.funcs[*f as usize].name.as_str(),
            "dx.op.rawBufferLoad.f32" | "dx.op.rawBufferLoad.i32"
        ) || self.raw_k(code) != Some(139)
            || !self.raw_undef(unused)
            || self.int_k(mask) != Some((8, 1))
            || self.raw_k(align) != Some(4)
        {
            return None;
        }
        Some((*f, h, addr))
    }

    fn raw_binary(&self, v: V, opcode: u32) -> Option<(V, V)> {
        let Op::Call(f, args) = self.raw_op(v)? else {
            return None;
        };
        let &[code, a, b] = args.as_slice() else {
            return None;
        };
        (self.funcs[*f as usize].name == "dx.op.binary.i32" && self.raw_k(code) == Some(opcode))
            .then_some((a, b))
    }

    fn raw_const_side(&self, a: V, b: V) -> Option<(V, u32)> {
        self.raw_k(b)
            .map(|k| (a, k))
            .or_else(|| self.raw_k(a).map(|k| (b, k)))
    }

    // Tequila lowers shifted(off, s) to UMax(off, off+s). Only substitute
    // the sum if it cannot overflow. Likewise only peel an inactive UMin.
    fn raw_unbounded(&self, v: V, facts: &[Facts]) -> V {
        let max = |x| self.raw_facts(facts, x).max;
        if let Some((a, b)) = self.raw_binary(v, 40) {
            for (inner, limit) in [(a, b), (b, a)] {
                // Bindless views also use min(offset, RAW_LIMIT - bias)
                // before adding the bias. Require a lower bound on that
                // particular clamp, even for the last dword of the run.
                let floor = match self.raw_op(limit) {
                    Some(&Op::Bin(Bin::Sub, top, bias)) => {
                        self.raw_k(top).and_then(|k| k.checked_sub(max(bias)))
                    }
                    _ => self.raw_k(limit),
                };
                if floor.is_some_and(|k| max(inner) <= k) {
                    return inner;
                }
            }
        }
        // v0.6.3 match_shifted: the pre-UMax form of the carry guard.
        // The comparison is false only under the same no-wrap proof.
        if let Some(&Op::Select(cond, off, sum)) = self.raw_op(v)
            && let Some(&Op::Cmp(pred::IULT, lhs, bias)) = self.raw_op(cond)
            && lhs == sum
            && let Some(&Op::Bin(Bin::Add, x, y)) = self.raw_op(sum)
            && ((x == off && y == bias) || (x == bias && y == off))
            && max(x).checked_add(max(y)).is_some()
        {
            return sum;
        }
        if let Some((a, b)) = self.raw_binary(v, 39) {
            for (sum, off) in [(a, b), (b, a)] {
                if let Some(&Op::Bin(Bin::Add, x, y)) = self.raw_op(sum)
                    && (x == off || y == off)
                    && max(x).checked_add(max(y)).is_some()
                {
                    return sum;
                }
            }
        }
        v
    }

    // Up to two SSA terms (typically base and view shift) and a displacement.
    // Keep any other expression opaque. The proof below uses the maximum of
    // the *whole sum*, not just the alignment of its unshifted base.
    fn raw_address(&self, v: V, facts: &[Facts]) -> Option<([Option<V>; 2], u32)> {
        let mut terms = [None; 2];
        let mut delta = 0u32;
        let mut pending = vec![v];
        let mut budget = 16;
        while let Some(v) = pending.pop() {
            if budget == 0 {
                return None;
            }
            budget -= 1;
            if let Some(k) = self.raw_k(v) {
                delta = delta.checked_add(k)?;
                continue;
            }
            let inner = self.raw_unbounded(v, facts);
            if inner != v {
                pending.push(inner);
                continue;
            }
            if let Some(&Op::Bin(Bin::Add, a, b)) = self.raw_op(v) {
                pending.extend([a, b]);
            } else if let Some(&Op::Bin(Bin::Or, a, b)) = self.raw_op(v)
                && let Some((base, k)) = self.raw_const_side(a, b)
                && u64::from(k) < (1u64 << self.raw_facts(facts, base).zeros)
            {
                delta = delta.checked_add(k)?;
                pending.push(base);
            } else {
                *terms.iter_mut().find(|x| x.is_none())? = Some(v);
            }
        }
        terms.sort_unstable();
        Some((terms, delta))
    }

    #[allow(dead_code)]
    pub(crate) fn vectorize_raw_loads(&mut self) -> bool {
        self.combine_raw(false) != 0
    }

    /// Discover table reads from the lowered IR, before CSE obscures the
    /// guest address. No state needs to be recorded during lowering.
    #[allow(dead_code)]
    pub(crate) fn join_table_words(&mut self) -> usize {
        self.combine_raw(true)
    }

    fn table_offset(&self, byte: V) -> Option<(Base, u32)> {
        // Static lookups in lower::heap_index add the displacement AFTER
        // compression. Dynamic heap_slot lookups add it BEFORE compression.
        let byte = match self.raw_binary(byte, 40) {
            Some((a, b)) => {
                let (v, limit) = self.raw_const_side(a, b)?;
                if limit != RAW_LIMIT {
                    return None;
                }
                v
            }
            None => byte,
        };
        let (packed, extra) = match self.raw_op(byte) {
            Some(&Op::Bin(Bin::Add, a, b)) => self.raw_const_side(a, b)?,
            _ => (byte, 0),
        };
        let &Op::Bin(Bin::Shl, index, two) = self.raw_op(packed)? else {
            return None;
        };
        let &Op::Bin(Bin::LShr, addr, five) = self.raw_op(index)? else {
            return None;
        };
        // Thus the outer UMin can never change any matching address.
        if self.raw_k(two) != Some(2)
            || self.raw_k(five) != Some(5)
            || extra > RAW_LIMIT - (TABLE_BYTES - 4)
            || extra % 4 != 0
        {
            return None;
        }
        if extra == 0
            && let Some(&Op::Bin(Bin::Add, a, b)) = self.raw_op(addr)
            && let Some((root, k)) = self.raw_const_side(a, b)
            && k % 32 == 0
        {
            return Some((Base::Guest(root), k >> 3));
        }
        Some((Base::Packed(addr), extra))
    }

    fn combine_raw(&mut self, tables: bool) -> usize {
        self.combine_with_span(tables, load_span())
    }

    fn combine_with_span(&mut self, tables: bool, span_limit: usize) -> usize {
        if span_limit == 0 || self.blocks.is_empty() {
            return 0;
        }
        let reached = self.reached();
        let effects = self.effects();
        let mut facts = None;
        let mut uses = None;
        let mut uniform = None;
        let mut runs = Vec::new();
        let mut guarded = Vec::new();
        let mut peaks: Option<Option<Vec<usize>>> = None;
        for (b, block) in self.blocks.iter().enumerate() {
            if !reached[b] || block.body.len() < 2 || (tables && self.whole_quad.contains(&b)) {
                continue;
            }
            let mut epoch = 0;
            let mut groups = BTreeMap::<_, Vec<Load>>::new();
            for (pos, &id) in block.body.iter().enumerate() {
                match self.insts[id as usize].op {
                    Op::Call(f, _) if effects[f as usize] != Effect::Writes => {}
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) | Op::Call(..) => {
                        epoch += 1;
                        continue;
                    }
                    _ => continue,
                }
                let Some((f, handle, addr)) = self.raw_scalar(id) else {
                    continue;
                };
                let Some(source) = self.raw_base(handle) else {
                    continue;
                };
                let (base, delta) = if tables {
                    if !matches!(source, RawBase::RootSrv(r) if r == u32::from(SLOT_TABLES))
                        || self.funcs[f as usize].name != "dx.op.rawBufferLoad.i32"
                    {
                        continue;
                    }
                    let Some(offset) = self.table_offset(addr) else {
                        continue;
                    };
                    offset
                } else {
                    let facts = facts.get_or_insert_with(|| self.raw_analysis(&reached));
                    let Some((terms, delta)) = self.raw_address(addr, facts) else {
                        continue;
                    };
                    // DXIL scalar alignment already guarantees dword alignment
                    // on dynamic views. Reject contradictory constant offsets.
                    if terms == [None, None] && !delta.is_multiple_of(4) {
                        continue;
                    }
                    (Base::Sum(terms), delta)
                };
                let uses = uses.get_or_insert_with(|| self.raw_uses());
                if !matches!(uses[id as usize], Uses::One(_) | Uses::Several) {
                    continue;
                }
                groups
                    .entry((epoch, f, handle, base))
                    .or_default()
                    .push(Load { id, pos, delta });
            }

            let mut branch: Option<(u32, Vec<(u32, u32)>)> = None;
            for ((_, _, _, base), mut loads) in groups {
                if loads.len() < 2 {
                    continue;
                }
                loads.sort_unstable_by_key(|l| (l.delta, l.pos));
                loads.dedup_by_key(|l| l.delta);
                let max = match base {
                    Base::Sum(terms) => terms
                        .into_iter()
                        .flatten()
                        .map(|v| u64::from(self.raw_facts(facts.as_ref().unwrap(), v).max))
                        .sum(),
                    Base::Packed(_) => u64::from(TABLE_BYTES - 4),
                    Base::Guest(_) => 0, // checked at run time below
                };
                let mut used = vec![false; loads.len()];
                for width in [4, 3, 2] {
                    if matches!(base, Base::Guest(_))
                        && (width == 3
                            || branch
                                .as_ref()
                                .is_some_and(|(_, words)| words.len() >= width))
                    {
                        continue;
                    }
                    for (i, run) in loads.windows(width).enumerate() {
                        if used[i..i + width].contains(&true)
                            || !run
                                .windows(2)
                                .all(|p| p[0].delta.checked_add(4) == Some(p[1].delta))
                            || max + u64::from(run[width - 1].delta) + 3 > u64::from(u32::MAX)
                        {
                            continue;
                        }
                        let first = run.iter().min_by_key(|l| l.pos).unwrap();
                        let span = run.iter().map(|l| l.pos).max().unwrap() - first.pos;
                        if span > span_limit {
                            continue;
                        }
                        if span > MAX_SPAN {
                            if tables || span > UNIFORM_SPAN {
                                continue;
                            }
                            let uni = uniform.get_or_insert_with(|| self.wave_uniformity());
                            if !run.iter().all(|l| uni.at(V::Inst(l.id), b)) {
                                continue;
                            }
                            let peaks = peaks.get_or_insert_with(|| block_register_peaks(self));
                            if !long_span_fits(peaks.as_deref(), b, width) {
                                continue;
                            }
                        }
                        if matches!(base, Base::Guest(_)) {
                            if first.id != run[0].id {
                                continue;
                            }
                            let members: Option<Vec<_>> = run
                                .iter()
                                .map(|l| {
                                    let Uses::One(out) = uses.as_ref().unwrap()[l.id as usize]
                                    else {
                                        return None;
                                    };
                                    block.body[l.pos + 1..]
                                        .contains(&out)
                                        .then_some((l.id, out))
                                })
                                .collect();
                            let Some(members) = members else { continue };
                            branch = Some((first.id, members));
                            break;
                        }
                        used[i..i + width].fill(true);
                        runs.push((b, base, *first, run.to_vec()));
                    }
                }
            }
            if let Some((first, words)) = branch {
                guarded.push((b, first, words));
            }
        }
        let count = runs.len() + guarded.len();
        if count == 0 {
            return 0;
        }
        let trial = WidenTrial::new(self);
        // One hot block should not veto unrelated Load2/Load4 runs.
        // Retry once, only for straight-line runs with unchanged CFG IDs.
        if guarded.is_empty() && runs.iter().any(|r| r.0 != runs[0].0) {
            self.apply_raw_runs(&runs);
            let mut rejected = vec![false; self.blocks.len()];
            if trial.finish_reporting(self, |b| rejected[b] = true) {
                return count;
            }
            runs.retain(|r| !rejected[r.0]);
            if runs.is_empty() || runs.len() == count {
                return 0;
            }
            let trial = WidenTrial::new(self);
            self.apply_raw_runs(&runs);
            return if trial.finish(self) { runs.len() } else { 0 };
        }
        if !runs.is_empty() {
            self.apply_raw_runs(&runs);
        }
        for (b, first, members) in guarded {
            let start = self.blocks[b]
                .body
                .iter()
                .position(|&id| id == first)
                .unwrap();
            self.guarded_table_run(b, start, &members);
        }
        if trial.finish(self) { count } else { 0 }
    }

    fn apply_raw_runs(&mut self, runs: &[(usize, Base, Load, Vec<Load>)]) {
        let mut lanes = vec![None; self.insts.len()];
        let mut before = BTreeMap::new();
        for &(b, base, anchor, ref run) in runs {
            let mask = self.i8((1 << run.len()) - 1);
            let diff = anchor.delta - run[0].delta;
            let mut addr = self.raw_scalar(anchor.id).unwrap().2;
            if diff != 0 {
                // The lowest address may be defined after the first load.
                // Derive it from the dominating address, never a forward use.
                addr = match base {
                    Base::Sum([None, None]) => self.i32(run[0].delta),
                    Base::Sum([None, Some(v)]) if run[0].delta == 0 => v,
                    _ => {
                        let k = self.i32(diff);
                        let sub = self.bin(b, Bin::Sub, addr, k);
                        before.insert(anchor.id, self.blocks[b].body.pop().unwrap());
                        sub
                    }
                };
            }
            if let Op::Call(_, args) = &mut self.insts[anchor.id as usize].op {
                args[2] = addr;
                args[4] = mask;
            }
            for (lane, l) in run.iter().enumerate() {
                lanes[l.id as usize] = Some((anchor.id, lane as u32));
            }
        }
        for block in &mut self.blocks {
            let mut body = Vec::with_capacity(block.body.len());
            for &id in &block.body {
                if let Some((anchor, _)) = lanes[id as usize]
                    && anchor != id
                {
                    continue;
                }
                if let Some(&sub) = before.get(&id) {
                    body.push(sub);
                }
                if let Op::Extract(V::Inst(src), 0) = self.insts[id as usize].op
                    && let Some((wide, lane)) = lanes[src as usize]
                {
                    self.insts[id as usize].op = Op::Extract(V::Inst(wide), lane);
                }
                body.push(id);
            }
            block.body = body;
        }
    }

    // At most one diamond per block. Guest addition is modulo 2^32,
    // so compressed addresses advance by four modulo 2^29. On the wrap
    // path keep the scalar reads and reproduce that modulo explicitly.
    fn guarded_table_run(&mut self, b: usize, start: usize, members: &[(u32, u32)]) {
        let Op::Call(f, mut args) = self.insts[members[0].0 as usize].op.clone() else {
            unreachable!()
        };
        let byte = args[2];
        let tail = self.new_block();
        let wide = self.new_block();
        let slow = self.new_block();
        let mut body = self.blocks[b].body.split_off(start);
        body.retain(|id| !members.iter().any(|(r, out)| id == r || id == out));
        self.blocks[tail].body = body;
        self.blocks[tail].term = self.blocks[b].term.take();
        for &succ in successors(self.blocks[tail].term).iter() {
            for &phi in &self.blocks[succ].phis {
                if let Op::Phi(incoming) = &mut self.insts[phi as usize].op {
                    for (_, from) in incoming {
                        if *from == b {
                            *from = tail;
                        }
                    }
                }
            }
        }

        let end = self.i32(TABLE_BYTES - 4 * members.len() as u32);
        let safe = self.cmp(b, pred::IULE, byte, end);
        self.terminate(b, Term::CondBr(safe, wide, slow));
        let mut wide_args = args.clone();
        wide_args[4] = self.i8((1 << members.len()) - 1);
        let load = self.call(wide, V::Func(f), wide_args);
        let mask = self.i32(TABLE_BYTES - 1);
        for (n, &(_, out)) in members.iter().enumerate() {
            let lane = self.extract(wide, load, n as u32);
            if n != 0 {
                let delta = self.i32(4 * n as u32);
                let at = self.bin(slow, Bin::Add, byte, delta);
                args[2] = self.bin(slow, Bin::And, at, mask);
            }
            let single = self.call(slow, V::Func(f), args.clone());
            let scalar = self.extract(slow, single, 0);
            self.set_phi(V::Inst(out), vec![(lane, wide), (scalar, slow)]);
            self.blocks[tail].phis.push(out);
        }
        self.terminate(wide, Term::Br(tail));
        self.terminate(slow, Term::Br(tail));
    }
}

/// Whether a run of `width` dwords spread past [`MAX_SPAN`] in block `b`
/// keeps the block's occupancy: the `width - 1` lanes read early stay live
/// across the span on top of the block's peak.
fn long_span_fits(peaks: Option<&[usize]>, b: usize, width: usize) -> bool {
    let Some(&peak) = peaks.and_then(|p| p.get(b)) else {
        return true;
    };
    keeps_occupancy(peak, peak + (width - 1) * HALF_REG)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Base {
    Sum([Option<V>; 2]),
    Packed(V),
    Guest(V),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::Attr;
    use crate::emit::shader::{SLOT_MEMORY, Shader};

    fn thread(s: &mut Shader) -> V {
        let x = s.m.i32(0);
        s.op(s.entry, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[x])
    }

    fn raw(s: &mut Shader, h: V, at: V, mask: u8, integer: bool) -> V {
        let (name, ret) = if integer {
            (
                "rawBufferLoad.i32",
                s.m.named_struct("dx.types.ResRet.i32", vec![s.t.i32; 5]),
            )
        } else {
            ("rawBufferLoad.f32", s.t.res_ret)
        };
        let unused = s.m.undef(s.t.i32);
        let mask = s.m.i8(mask);
        let align = s.m.i32(4);
        s.op(
            s.entry,
            name,
            Attr::ReadOnly,
            ret,
            139,
            &[h, at, unused, mask, align],
        )
    }

    fn scalar(s: &mut Shader, h: V, at: V) -> V {
        let r = raw(s, h, at, 1, false);
        s.m.extract(s.entry, r, 0)
    }

    fn loads(m: &Module) -> Vec<(u8, u32)> {
        m.blocks
            .iter()
            .flat_map(|blk| &blk.body)
            .filter_map(|&id| {
                let Op::Call(f, args) = &m.insts[id as usize].op else {
                    return None;
                };
                m.funcs[*f as usize]
                    .name
                    .starts_with("dx.op.rawBufferLoad.")
                    .then(|| (m.int_k(args[4]).unwrap().1 as u8, m.raw_k(args[5]).unwrap()))
            })
            .collect()
    }

    #[test]
    fn alignment_accounts_for_low_bits_view_base_and_width() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let x = thread(&mut s);
        let slot = s.m.i32(9);
        let heap = s.heap_handle(b, slot, false, false, (11, 0));
        let sys = s.root_srv_handle(SLOT_MEMORY);
        let title = s.root_srv_handle(3);
        let uav = s.root_uav_handle(0);
        let three = s.m.i32(3);
        let four = s.m.i32(4);
        let eight = s.m.i32(8);
        let stride = s.m.i32(48);
        let mask = s.m.i32(!15);
        let x16 = s.m.bin(b, Bin::Shl, x, four);
        let x8 = s.m.bin(b, Bin::Shl, x, three);
        let masked = s.m.bin(b, Bin::And, x, mask);
        let plus8 = s.m.bin(b, Bin::Add, x16, eight);
        let plus4 = s.m.bin(b, Bin::Add, x16, four);
        let or8 = s.m.bin(b, Bin::Or, x16, eight);
        let mul = s.m.bin(b, Bin::Mul, stride, x);
        let biased = s.m.bin(b, Bin::Add, masked, x);
        for (h, at, lanes) in [
            (heap, x16, 15),
            (sys, x8, 15),
            (sys, masked, 15),
            (sys, plus8, 7),
            (sys, plus4, 15),
            (heap, or8, 15),
            (uav, mul, 15),
            (heap, biased, 15),
            (title, x16, 15),
            (heap, x16, 3),
            (heap, x16, 1),
        ] {
            raw(&mut s, h, at, lanes, false);
        }
        s.m.terminate(b, Term::Ret);
        assert_eq!(s.m.propagate_raw_alignment(), 7);
        assert_eq!(
            loads(&s.m),
            [
                (15, 16),
                (15, 8),
                (15, 16),
                (7, 8),
                (15, 4),
                (15, 8),
                (15, 16),
                (15, 4),
                (15, 4),
                (3, 8),
                (1, 4)
            ]
        );
        assert_eq!(s.m.propagate_raw_alignment(), 0);
    }

    #[test]
    fn exact_width_and_original_extracts_including_reversed_order() {
        for width in 2..=4 {
            for reversed in [false, true] {
                let mut s = Shader::new(false);
                let b = s.entry;
                let h = s.root_srv_handle(SLOT_MEMORY);
                let mut outputs = Vec::new();
                for i in 0..width {
                    let lane = if reversed { width - 1 - i } else { i };
                    let at = s.m.i32(lane * 4);
                    let word = scalar(&mut s, h, at);
                    outputs.push((word, lane));
                }
                s.m.terminate(b, Term::Ret);
                assert!(s.m.vectorize_raw_loads());
                assert_eq!(loads(&s.m), [((1 << width) - 1, 4)]);
                let Some(&Op::Extract(wide, _)) = s.m.raw_op(outputs[0].0) else {
                    panic!()
                };
                for (word, lane) in outputs {
                    assert!(
                        matches!(s.m.raw_op(word), Some(&Op::Extract(src, n)) if src == wide && n == lane)
                    );
                }
                let Some(Op::Call(_, args)) = s.m.raw_op(wide) else {
                    panic!()
                };
                let start = s.m.raw_binary(args[2], 40).map_or(args[2], |(x, _)| x);
                assert_eq!(s.m.raw_k(start), Some(0));
                assert_eq!(s.m.propagate_raw_alignment(), 1);
                assert_eq!(loads(&s.m)[0].1, if width == 2 { 8 } else { 16 });
                assert!(!s.m.vectorize_raw_loads());
                assert!(!s.m.write().is_empty());
            }
        }
    }

    #[test]
    fn stores_barriers_atomics_status_other_views_and_gaps_stop_a_run() {
        for case in 0..7 {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_uav_handle(0);
            let other = s.root_uav_handle(1);
            let zero = s.m.i32(0);
            let four = s.m.i32(4);
            let undef = s.m.undef(s.t.i32);
            let one = s.m.i8(1);
            let a = raw(&mut s, h, zero, 1, false);
            s.m.extract(b, a, 0);
            match case {
                0 => {
                    s.op(
                        b,
                        "rawBufferStore.i32",
                        Attr::NoUnwind,
                        s.t.void,
                        140,
                        &[other, zero, undef, zero, undef, undef, undef, one, four],
                    );
                }
                1 => {
                    s.op(b, "barrier", Attr::NoDuplicate, s.t.void, 80, &[four]);
                }
                2 => {
                    s.op(
                        b,
                        "atomicBinOp.i32",
                        Attr::NoUnwind,
                        s.t.i32,
                        78,
                        &[h, zero, zero, undef, undef, four],
                    );
                }
                3 => {
                    s.m.extract(b, a, 4);
                }
                _ => {}
            }
            let offset = if case == 5 { s.m.i32(8) } else { four };
            scalar(&mut s, if case == 4 { other } else { h }, offset);
            s.m.terminate(b, Term::Ret);
            assert_eq!(s.m.vectorize_raw_loads(), case == 6, "case {case}");
        }
    }

    #[test]
    fn rejects_wrap_changing_clamps_and_overlapping_or() {
        for case in 0..6 {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(SLOT_MEMORY);
            let x = thread(&mut s);
            let four = s.m.i32(4);
            let mask = s.m.i32(0xff);
            let small = s.m.bin(b, Bin::And, x, mask);
            let aligned = s.m.bin(b, Bin::Shl, small, four);
            let base = match case {
                0 => s.m.i32(0xffff_fffc),
                1 => x,
                2 => s.m.i32(RAW_LIMIT),
                3 => small,
                4 => aligned,
                _ => s.m.i32(RAW_LIMIT - 4),
            };
            let next = if case == 0 {
                s.m.i32(0)
            } else {
                s.m.bin(
                    b,
                    if matches!(case, 3 | 4) {
                        Bin::Or
                    } else {
                        Bin::Add
                    },
                    base,
                    four,
                )
            };
            scalar(&mut s, h, base);
            scalar(&mut s, h, next);
            s.m.terminate(b, Term::Ret);
            if case < 2 {
                // Exercise the raw 32-bit proof independently of Shader::op's clamp.
                let ids = s.m.blocks[b]
                    .body
                    .iter()
                    .copied()
                    .filter(|&id| s.m.raw_scalar(id).is_some())
                    .collect::<Vec<_>>();
                for (id, addr) in ids.into_iter().zip([base, next]) {
                    if let Op::Call(_, args) = &mut s.m.insts[id as usize].op {
                        args[2] = addr;
                    }
                }
            }
            assert_eq!(s.m.vectorize_raw_loads(), case >= 4, "case {case}");
        }
    }

    #[test]
    fn dynamic_view_clamp_must_be_inactive_for_every_lane() {
        for (width, top, bounded, expected) in [
            (2, 16, true, &[3][..]),
            (4, 24, true, &[15]),
            (2, 12, true, &[1, 1]),
            // The first three dwords fit. Only the fourth may saturate.
            (4, 20, true, &[7, 1]),
            (2, 8, true, &[1, 1]),
            (2, RAW_LIMIT, false, &[1, 1]),
        ] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(SLOT_MEMORY);
            let x = thread(&mut s);
            let mask = s.m.i32(12);
            let bias = if bounded { s.m.bin(b, Bin::And, x, mask) } else { x };
            let limit = s.m.i32(top);
            let clamp = s.m.bin(b, Bin::Sub, limit, bias);
            for lane in 0..width {
                let at = s.m.i32(lane * 4);
                let args = if lane == 0 { [clamp, at] } else { [at, clamp] };
                let clamped = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &args);
                let addr = s.m.bin(b, Bin::Add, clamped, bias);
                scalar(&mut s, h, addr);
            }
            s.m.terminate(b, Term::Ret);
            s.m.vectorize_raw_loads();
            let masks: Vec<_> = loads(&s.m).into_iter().map(|(mask, _)| mask).collect();
            assert_eq!(masks, expected, "width={width} top={top}");
            assert_eq!(s.m.ssa_check(), Ok(()));
        }
    }

    #[test]
    fn carry_select_requires_matching_sum_and_no_wrap() {
        for (bounded, reversed, merge) in [(true, false, true), (false, false, false), (true, true, false)] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(SLOT_MEMORY);
            let x = thread(&mut s);
            let mask = s.m.i32(12);
            let bias = if bounded { s.m.bin(b, Bin::And, x, mask) } else { x };
            scalar(&mut s, h, bias);
            let off = s.m.i32(4);
            let sum = s.m.bin(b, Bin::Add, bias, off);
            let carry = s.m.cmp(b, pred::IULT, sum, bias);
            let addr = if reversed {
                s.m.select(b, carry, sum, off)
            } else {
                s.m.select(b, carry, off, sum)
            };
            scalar(&mut s, h, addr);
            s.m.terminate(b, Term::Ret);
            assert_eq!(s.m.vectorize_raw_loads(), merge);
            assert_eq!(s.m.ssa_check(), Ok(()));
        }
    }

    #[test]
    fn shifted_umax_needs_a_bounded_bias() {
        for bounded in [false, true] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(SLOT_MEMORY);
            let shifts = s.root_srv_handle(if bounded { SLOT_SHIFTS } else { 2 });
            let zero = s.m.i32(0);
            let table = raw(&mut s, shifts, zero, 1, true);
            let shift = s.m.extract(b, table, 0);
            scalar(&mut s, h, shift); // folded shifted(0, shift)
            for k in [4, 8, 12] {
                let off = s.m.i32(k);
                let biased = s.m.bin(b, Bin::Add, off, shift);
                let at = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 39, &[off, biased]);
                scalar(&mut s, h, at);
            }
            s.m.terminate(b, Term::Ret);
            assert_eq!(s.m.vectorize_raw_loads(), bounded);
            assert_eq!(s.m.propagate_raw_alignment(), 0);
            if bounded {
                assert_eq!(loads(&s.m), [(1, 4), (15, 4)]);
            }
        }
    }

    #[test]
    fn span_limits_depend_on_wave_uniformity() {
        for (varying, span, merge) in [
            (true, 64, true),
            (true, 65, false),
            (false, 192, true),
            (false, 193, false),
        ] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(SLOT_MEMORY);
            let x = thread(&mut s);
            let mask = s.m.i32(0xff0);
            let base = if varying {
                s.m.bin(b, Bin::And, x, mask)
            } else {
                s.m.i32(0)
            };
            let four = s.m.i32(4);
            let next = s.m.bin(b, Bin::Add, base, four);
            scalar(&mut s, h, base);
            for _ in 0..span - 3 {
                s.m.bin(b, Bin::Add, x, four);
            }
            scalar(&mut s, h, next);
            s.m.terminate(b, Term::Ret);
            assert_eq!(
                s.m.vectorize_raw_loads(),
                merge,
                "varying={varying} span={span}"
            );
        }
    }

    #[test]
    fn long_span_budget_follows_the_register_cliffs() {
        let half = |regs: usize| regs * HALF_REG;
        assert!(long_span_fits(None, 0, 4));
        assert!(long_span_fits(Some(&[half(30)]), 0, 4));
        assert!(!long_span_fits(Some(&[half(40)]), 0, 2), "40 -> 41 registers loses warps");
        assert!(long_span_fits(Some(&[half(57)]), 0, 4), "57 -> 60 stays at 64");
        assert!(!long_span_fits(Some(&[half(64)]), 0, 2));
        assert!(long_span_fits(Some(&[half(30), half(64)]), 0, 2), "per block");
    }

    /// A uniform run spread over 100 instructions while `live` other
    /// values span the block: it combines exactly when the budget allows.
    #[test]
    fn long_uniform_spans_respect_block_pressure() {
        let (mut fitting, mut refused) = (0, 0);
        for live in (0..96).step_by(3) {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(SLOT_MEMORY);
            let x = thread(&mut s);
            let ptr = s.m.global("spill", s.t.i32, 3);
            let held: Vec<V> = (0..live).map(|_| s.m.load(b, ptr)).collect();
            let base = s.m.i32(0);
            let four = s.m.i32(4);
            let next = s.m.i32(4);
            scalar(&mut s, h, base);
            for _ in 0..97 {
                s.m.bin(b, Bin::Add, x, four);
            }
            scalar(&mut s, h, next);
            let mut acc = x;
            for v in held {
                acc = s.m.bin(b, Bin::Add, acc, v);
            }
            s.m.store(b, ptr, acc);
            s.m.terminate(b, Term::Ret);
            let fits = long_span_fits(block_register_peaks(&s.m).as_deref(), b, 2);
            assert_eq!(s.m.vectorize_raw_loads(), fits, "live={live}");
            if fits {
                fitting += 1;
            } else {
                refused += 1;
            }
        }
        assert!(fitting > 0 && refused > 0, "fitting={fitting} refused={refused}");
    }

    #[test]
    fn table_scan_preserves_wrapping_guest_words_and_successor_phis() {
        for (dynamic, barrier, expected) in [
            (true, true, 0),
            (false, true, 0),
            (true, false, 1),
            (false, false, 1),
        ] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let exit = s.m.new_block();
            let h = s.root_srv_handle(SLOT_TABLES);
            let root = thread(&mut s);
            let five = s.m.i32(5);
            let two = s.m.i32(2);
            let mut words = Vec::new();
            for n in 0..4 {
                if barrier && n != 0 {
                    s.op(b, "barrier", Attr::NoDuplicate, s.t.void, 80, &[two]);
                }
                let k = s.m.i32(32 * n);
                let addr = if dynamic {
                    s.m.bin(b, Bin::Add, root, k)
                } else {
                    root
                };
                let slot = s.m.bin(b, Bin::LShr, addr, five);
                let mut byte = s.m.bin(b, Bin::Shl, slot, two);
                if !dynamic && n != 0 {
                    let d = s.m.i32(4 * n);
                    byte = s.m.bin(b, Bin::Add, byte, d);
                }
                let r = raw(&mut s, h, byte, 1, true);
                words.push(s.m.extract(b, r, 0));
            }
            s.m.terminate(b, Term::Br(exit));
            let phi = s.m.phi(exit, s.t.i32);
            s.m.set_phi(phi, vec![(words[0], b)]);
            s.m.terminate(exit, Term::Ret);
            assert_eq!(s.m.join_table_words(), expected);
            if !barrier && dynamic {
                let Some(Term::CondBr(safe, wide, slow)) = s.m.term(b) else {
                    panic!()
                };
                let Some(&Op::Cmp(pred::IULE, byte, end)) = s.m.raw_op(safe) else {
                    panic!()
                };
                assert_eq!(s.m.raw_k(end), Some(TABLE_BYTES - 16));
                let Some(Term::Br(tail)) = s.m.term(wide) else {
                    panic!()
                };
                assert!(matches!(s.m.raw_op(phi),Some(Op::Phi(inc)) if inc == &[(words[0],tail)]));
                assert_eq!(s.m.blocks[tail].phis.len(), 4);
                assert_eq!(loads(&s.m), [(15, 4), (1, 4), (1, 4), (1, 4), (1, 4)]);
                let offsets: Vec<_> = s.m.blocks[slow]
                    .body
                    .iter()
                    .filter_map(|&id| s.m.raw_scalar(id).map(|r| r.2))
                    .collect();
                assert_eq!(offsets[0], byte);
                for (n, &off) in offsets.iter().enumerate().skip(1) {
                    let Some(&Op::Bin(Bin::And, sum, mask)) = s.m.raw_op(off) else {
                        panic!()
                    };
                    let Some(&Op::Bin(Bin::Add, base, d)) = s.m.raw_op(sum) else {
                        panic!()
                    };
                    assert_eq!(base, byte);
                    assert_eq!(s.m.raw_k(mask), Some(TABLE_BYTES - 1));
                    assert_eq!(s.m.raw_k(d), Some(4 * n as u32));
                }
            } else if !barrier {
                assert_eq!(s.m.blocks.len(), 2);
                assert_eq!(loads(&s.m), [(15, 4)]);
            }
            assert!(!s.m.write().is_empty());
        }
    }

    #[test]
    fn reverse_phi_chain_never_leaks_optimistic_alignment() {
        for length in [4, 40] {
            let mut s = Shader::new(false);
            let h = s.root_srv_handle(SLOT_MEMORY);
            let seed = s.m.i32(4);
            let chain: Vec<_> = (0..length)
                .map(|_| {
                    let block = s.m.new_block();
                    (block, s.m.phi(block, s.t.i32))
                })
                .collect();
            let mut prev = (s.entry, seed);
            for &(block, phi) in chain.iter().rev() {
                s.m.terminate(prev.0, Term::Br(block));
                s.m.set_phi(phi, vec![(prev.1, prev.0)]);
                prev = (block, phi);
            }
            let (last, at) = prev;
            let unused = s.m.undef(s.t.i32);
            let mask = s.m.i8(15);
            s.op(
                last,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h, at, unused, mask, seed],
            );
            s.m.terminate(last, Term::Ret);
            let facts = s.m.raw_analysis(&s.m.reached());
            assert_eq!(
                s.m.raw_facts(&facts, at).zeros,
                if length == 4 { 2 } else { 0 }
            );
            assert_eq!(s.m.propagate_raw_alignment(), 0);
        }
    }

    #[test]
    fn unbounded_shift_table_index_cannot_prove_a_view_bias() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let shifts = s.root_srv_handle(SLOT_SHIFTS);
        let h = s.root_srv_handle(SLOT_MEMORY);
        let index = s.m.i32(4 * SLOT_STRIDES_COUNT);
        let r = raw(&mut s, shifts, index, 1, true);
        let bias = s.m.extract(b, r, 0);
        let four = s.m.i32(4);
        let next = s.m.bin(b, Bin::Add, bias, four);
        scalar(&mut s, h, bias);
        scalar(&mut s, h, next);
        s.m.terminate(b, Term::Ret);
        assert!(!s.m.vectorize_raw_loads());
    }

    #[test]
    fn does_not_cross_blocks_or_reinterpret_structured_offsets() {
        for structured in [false, true] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(3);
            let zero = s.m.i32(0);
            let four = s.m.i32(4);
            scalar(&mut s, h, zero);
            let next = if structured {
                b
            } else {
                let next = s.m.new_block();
                s.m.terminate(b, Term::Br(next));
                next
            };
            let mask = s.m.i8(1);
            let offset = if structured { zero } else { s.m.undef(s.t.i32) };
            let r = s.op(
                next,
                "rawBufferLoad.f32",
                Attr::ReadOnly,
                s.t.res_ret,
                139,
                &[h, four, offset, mask, four],
            );
            s.m.extract(next, r, 0);
            s.m.terminate(next, Term::Ret);
            assert!(!s.m.vectorize_raw_loads());
        }
    }

    #[test]
    fn tune_span_caps_even_short_runs_and_zero_vetoes_earlier_passes() {
        for (limit, merges) in [(0, false), (32, false), (64, true), (192, true)] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let h = s.root_srv_handle(SLOT_MEMORY);
            let zero = s.m.i32(0);
            let four = s.m.i32(4);
            scalar(&mut s, h, zero);
            for _ in 0..36 {
                s.m.bin(b, Bin::Add, zero, four);
            }
            scalar(&mut s, h, four);
            s.m.terminate(b, Term::Ret);
            assert_eq!(s.m.combine_with_span(false, limit) != 0, merges);
            assert_eq!(s.m.ssa_check(), Ok(()));
        }

        let _hash = crate::emit::by_hash::enter_hash(0x5e19_7ce9_5da2_d6ad);
        if crate::emit::by_hash::current_tune().is_some() {
            assert_eq!(load_span(), 0);
            let mut s = Shader::new(false);
            let h = s.root_srv_handle(SLOT_MEMORY);
            for off in [0, 4] {
                let at = s.m.i32(off);
                scalar(&mut s, h, at);
            }
            s.m.terminate(s.entry, Term::Ret);
            s.m.optimise(LOADS | super::super::opt::WIDE);
            assert_eq!(loads(&s.m), [(1, 4), (1, 4)]);
        }
    }

    #[test]
    fn cbv_loads_share_only_the_exact_typed_row() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let h = s.root_cbv_handle(0);
        let mut values = Vec::new();
        for (row, lane) in [(2, 0), (2, 1), (2, 2), (2, 3), (3, 0)] {
            let index = s.m.i32(row);
            let call = s.op(
                b,
                "cbufferLoadLegacy.i32",
                Attr::ReadOnly,
                s.t.cbuf_ret,
                59,
                &[h, index],
            );
            values.push((call, s.m.extract(b, call, lane)));
        }
        let ptr = s.m.private_global("out", s.t.i32);
        for &(_, v) in &values {
            s.m.store(b, ptr, v);
        }
        s.m.terminate(b, Term::Ret);
        assert!(s.m.fuse_cbuffer_rows(false));
        for (n, &(_, v)) in values.iter().enumerate() {
            let row = if n < 4 { values[0].0 } else { values[4].0 };
            assert!(
                matches!(s.m.raw_op(v), Some(&Op::Extract(r, lane)) if r == row && lane == n as u32 % 4)
            );
        }
        assert!(!s.m.fuse_cbuffer_rows(false));
        assert_eq!(s.m.ssa_check(), Ok(()));
    }

    #[test]
    fn only_opt_in_growth_strictly_inside_an_occupancy_tier_fits() {
        for cliff in [32, 40, 48, 64, 80, 96, 128] {
            let k = cliff * HALF_REG;
            assert!(widening_fits(k, k, false));
            assert!(!widening_fits(k - 4, k - 2, false));
            assert!(widening_fits(k - 4, k - 2, true));
            assert!(!widening_fits(k - 4, k - 1, true));
            assert!(!widening_fits(k, k + 1, true));
        }
    }

    fn overlapping_run(held_count: usize) -> Module {
        let mut s = Shader::new(false);
        let b = s.entry;
        let h = s.root_srv_handle(SLOT_MEMORY);
        let zero = s.m.i32(0);
        let four = s.m.i32(4);
        let far = s.m.i32(128);
        let ptr = s.m.private_global("held", s.t.f32);
        let first = scalar(&mut s, h, zero);
        let held: Vec<_> = (0..held_count).map(|_| s.m.load(b, ptr)).collect();
        let sum = held
            .into_iter()
            .fold(first, |a, v| s.m.bin(b, Bin::Add, a, v));
        let last = scalar(&mut s, h, four);
        let keep_handle = scalar(&mut s, h, far);
        let total = s.m.bin(b, Bin::Add, sum, last);
        let total = s.m.bin(b, Bin::Add, total, keep_handle);
        s.m.store(b, ptr, total);
        s.m.terminate(b, Term::Ret);
        s.m
    }

    #[test]
    fn a_hot_block_does_not_veto_an_independent_cold_run() {
        let mut m = overlapping_run(38);
        let b = m.new_block();
        m.blocks[0].term = Some(Term::Br(b));
        // Reuse the first scalar read's view and overload, with both
        // components demanded at once in the successor.
        let id = m.blocks[0].body.iter().copied().find(|&i| m.raw_scalar(i).is_some()).unwrap();
        let Op::Call(f, mut args) = m.insts[id as usize].op.clone() else { unreachable!() };
        let a = m.call(b, V::Func(f), args.clone());
        let x = m.extract(b, a, 0);
        args[2] = m.i32(4);
        let z = m.call(b, V::Func(f), args);
        let y = m.extract(b, z, 0);
        let sum = m.bin(b, Bin::Add, x, y);
        let ty = m.float();
        let out = m.private_global("sum", ty);
        m.store(b, out, sum);
        m.terminate(b, Term::Ret);
        let before = super::super::opt::pressure::widening_peaks(&m).unwrap();
        assert!(m.vectorize_raw_loads());
        assert_eq!(loads(&m), [(1, 4), (1, 4), (1, 4), (3, 4)]);
        let after = super::super::opt::pressure::widening_peaks(&m).unwrap();
        assert!(after.iter().zip(before).all(|(&new, old)| new <= old));
        assert_eq!(m.ssa_check(), Ok(()));
    }

    #[test]
    fn short_run_is_rolled_back_when_a_later_lane_would_cross_a_cliff() {
        let mut m = overlapping_run(38);
        let peak = |m: &Module| super::super::opt::pressure::widening_peaks(m).unwrap()[0];
        assert_eq!(peak(&m), 40 * HALF_REG);
        assert!(!m.vectorize_raw_loads());
        assert_eq!(loads(&m), [(1, 4); 3]);
        assert_eq!(peak(&m), 40 * HALF_REG);
        assert_eq!(m.ssa_check(), Ok(()));
    }

    #[test]
    fn wide_switch_allows_only_bounded_pressure_growth() {
        const CHILD: &str = "LARP_TEST_WIDE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let test = std::thread::current().name().unwrap().to_owned();
            for setting in ["0", "1", "off"] {
                let out = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", &test])
                    .env(CHILD, setting)
                    .env("LARP_E3_LOAD_VEC_WIDE", setting)
                    .output()
                    .unwrap();
                assert!(
                    out.status.success()
                        && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                    "{}",
                    String::from_utf8_lossy(&out.stdout)
                );
            }
            return;
        }
        let enabled = std::env::var(CHILD).unwrap() == "1";
        assert_eq!(overlapping_run(35).vectorize_raw_loads(), enabled);
        assert!(!overlapping_run(37).vectorize_raw_loads());
        assert!(!overlapping_run(38).vectorize_raw_loads());
    }

    #[test]
    fn environment_gate() {
        // Test the real process switch without changing other tests' environment.
        let name = "LARP_LOAD_VEC_ALIGN";
        if std::env::var_os("LARP_TEST_RAW_CHILD").is_none() {
            let test = std::thread::current().name().unwrap().to_owned();
            for setting in [None, Some("0"), Some("off"), Some("FALSE")] {
                let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
                cmd.args(["--exact", &test])
                    .env("LARP_TEST_RAW_CHILD", "1")
                    .env_remove(name);
                if let Some(value) = setting {
                    cmd.env(name, value);
                }
                let out = cmd.output().unwrap();
                assert!(
                    out.status.success()
                        && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
                    "setting {setting:?}: {} {}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            return;
        }
        let mut s = Shader::new(false);
        let h = s.root_srv_handle(SLOT_MEMORY);
        for k in [0, 4] {
            let at = s.m.i32(k);
            scalar(&mut s, h, at);
        }
        s.m.terminate(s.entry, Term::Ret);
        let enabled = std::env::var_os(name).is_none();
        assert_eq!(s.m.optimize_raw_loads_and_alignment(LOADS), enabled);
        if enabled {
            assert_eq!(loads(&s.m), [(3, 8)]);
        } else {
            assert_eq!(loads(&s.m), [(1, 4), (1, 4)]);
        }
    }
}
