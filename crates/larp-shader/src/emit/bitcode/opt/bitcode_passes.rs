// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Exact DXIL optimization passes (GPL-3.0-or-later):
//! - `simplify_integer`: unsigned address range analysis (`unsigned_max`,
//!   `add_cannot_wrap`, `low_bits_zero`) eliminating redundant `UMin`/`UMax`,
//!   wrap compares, redundant bitmasks, and cast chains.
//! - `remove_guarded_selects`: backward demand propagation across pure lane-local
//!   ALU to eliminate redundant per-lane register `Op::Select`s.
//! - `retype_float_joins` & `retype_half_joins`: retypes connected components of
//!   `i32` `Op::Phi` and `Op::Select` whose inputs are float/half bits and external
//!   uses bitcast back to `f32`/`half`.

use super::{
    Bin, Cast, Const, MdDef, Module, Op, Term, TypeDef, V, for_each_operand, map_operands, mask,
    pred, resolve,
};

const MAX_GROUP_THREAD_INDEX: u64 = 1023;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Demand {
    #[default]
    Unused,
    When(V, bool),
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
    fn op_of_v(&self, v: V) -> Option<&Op> {
        match v {
            V::Inst(i) => Some(&self.insts[i as usize].op),
            _ => None,
        }
    }

    fn binary_i32_args(&self, op: &Op, code: u64) -> Option<(V, V)> {
        let Op::Call(f, args) = op else {
            return None;
        };
        if self.funcs[*f as usize].name == "dx.op.binary.i32"
            && let &[c, a, b] = args.as_slice()
            && self.int_k(c) == Some((32, code))
        {
            Some((a, b))
        } else {
            None
        }
    }

    fn umin_limit_of(&self, op: &Op) -> Option<(V, u64)> {
        let (a, b) = self.binary_i32_args(op, 40)?;
        if let Some((_, k)) = self.int_k(b) {
            Some((a, k))
        } else if let Some((_, k)) = self.int_k(a) {
            Some((b, k))
        } else {
            None
        }
    }

    /// A conservative unsigned upper bound for integer address expressions.
    pub(super) fn unsigned_max(&self, v: V, bits: u32, depth: u32) -> u64 {
        self.bounded_max(v, bits, depth, false)
    }

    fn bounded_max(&self, v: V, bits: u32, depth: u32, group_threads: bool) -> u64 {
        if let Some((_, k)) = self.int_k(v) {
            return k;
        }
        let full = mask(bits);
        let V::Inst(i) = v else { return full };
        if depth == 0 {
            return full;
        }
        let bound = |x| self.bounded_max(x, bits, depth - 1, group_threads);
        let constant = |x| self.int_k(x).map(|(_, k)| k);
        let op = &self.insts[i as usize].op;
        match *op {
            Op::Bin(Bin::And, a, b) => {
                let a = bound(a);
                if a == 0 { 0 } else { a.min(bound(b)) }
            }
            Op::Bin(Bin::Or | Bin::Xor, a, b) => {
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
                self.bounded_max(x, from, depth - 1, group_threads)
            }
            Op::Select(_, a, b) => {
                let a_max = bound(a);
                if a_max == full {
                    full
                } else {
                    a_max.max(bound(b))
                }
            }
            Op::Phi(ref incoming) if !incoming.is_empty() => {
                let mut max = 0;
                for &(x, _) in incoming {
                    max = max.max(bound(x));
                    if max == full {
                        break;
                    }
                }
                max
            }
            Op::Call(f, ref args) => {
                let name = self.funcs[f as usize].name.as_str();
                if group_threads
                    && matches!(
                        name,
                        "dx.op.threadIdInGroup.i32" | "dx.op.flattenedThreadIdInGroup.i32"
                    )
                {
                    MAX_GROUP_THREAD_INDEX.min(full)
                } else if name == "dx.op.legacyF32ToF16"
                    && args.first().and_then(|&op| self.int_k(op)) == Some((32, 130))
                {
                    0xFFFF
                } else if name == "dx.op.tertiary.i32"
                    && args.len() == 4
                    && self.int_k(args[0]) == Some((32, 52))
                    && let Some((_, w)) = self.int_k(args[1])
                {
                    let w = (w as u32) & 31;
                    (1u64 << w) - 1
                } else if name == "dx.op.tertiary.i32"
                    && let &[opcode, a, b, c] = args.as_slice()
                    && self.int_k(opcode) == Some((32, 49))
                {
                    bound(a)
                        .saturating_mul(bound(b))
                        .saturating_add(bound(c))
                        .min(full)
                } else if let Some((a, b)) = self.binary_i32_args(op, 40) {
                    bound(a).min(bound(b))
                } else if let Some((a, b)) = self.binary_i32_args(op, 39) {
                    bound(a).max(bound(b))
                } else {
                    full
                }
            }
            _ => full,
        }
    }

    fn add_cannot_wrap(&self, a: V, b: V, bits: u32, depth: u32) -> bool {
        self.unsigned_max(a, bits, depth)
            .checked_add(self.unsigned_max(b, bits, depth))
            .is_some_and(|max| max <= mask(bits))
    }

    fn low_bits_zero(&self, v: V, count: u32, depth: u32) -> bool {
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
        match self.op_of_v(v) {
            Some(&Op::Bin(Bin::Shl, x, s)) => self.int_k(s).is_some_and(|(bits, s)| {
                s < u64::from(bits)
                    && self.low_bits_zero(x, count.saturating_sub(s as u32), depth - 1)
            }),
            Some(&Op::Bin(Bin::Add | Bin::Sub | Bin::Or | Bin::Xor, a, b))
            | Some(&Op::Select(_, a, b)) => aligned(a) && aligned(b),
            Some(&Op::Bin(Bin::And, a, b)) => aligned(a) || aligned(b),
            _ => false,
        }
    }

    fn nonwrapping_max_sum(&self, op: &Op) -> Option<V> {
        let (a, b) = self.binary_i32_args(op, 39)?;
        for (sum, term) in [(a, b), (b, a)] {
            if let Some(&Op::Bin(Bin::Add, x, y)) = self.op_of_v(sum)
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
        let inst = &self.insts[i as usize];
        match inst.op {
            Op::Cmp(pred::IULT, sum, base) => {
                let &Op::Bin(Bin::Add, a, b) = self.op_of_v(sum)? else {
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
                let (x, limit) = self.umin_limit_of(&inst.op)?;
                if self.unsigned_max(x, 32, 6) <= limit {
                    return Some(x);
                }
                if self.int_k(x).is_some() {
                    return Some(self.k(inst.ty, 32, limit));
                }
                if let V::Inst(inner) = x
                    && let Some((input, inner_limit)) =
                        self.umin_limit_of(&self.insts[inner as usize].op)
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
            Op::Cast(Cast::FpToUi, V::Inst(inner)) => {
                let Op::Cast(Cast::UiToFp, x) = self.insts[inner as usize].op else {
                    return None;
                };
                let exact = matches!(
                    self.types[self.insts[inner as usize].ty.0 as usize],
                    TypeDef::Float
                ) && self.type_of(x) == inst.ty
                    && self.int_bits(inst.ty) == Some(32)
                    && self.bounded_max(x, 32, 6, true) <= 0x00FF_FFFF;
                exact.then_some(x)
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

    fn propagates_demand(&self, op: &Op) -> bool {
        match op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) => true,
            Op::Call(f, args) => {
                let Some(name) = self.funcs[*f as usize].name.strip_prefix("dx.op.") else {
                    return false;
                };
                match name.split('.').next().unwrap_or("") {
                    "unary" => args
                        .first()
                        .and_then(|&v| self.int_k(v))
                        .is_some_and(|(_, code)| matches!(code, 6..=29)),
                    "binary"
                    | "tertiary"
                    | "unaryBits"
                    | "isSpecialFloat"
                    | "legacyF16ToF32"
                    | "legacyF32ToF16" => true,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn rewrite_inst_values(&mut self, repl: &[Option<V>]) {
        for blk in &mut self.blocks {
            for &id in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut self.insts[id as usize].op, |v| resolve(repl, v));
            }
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(repl, c), t, f));
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = resolve(repl, *v);
            }
        }
    }

    /// Trace use conditions backward from register selects through pure lane-local ALU.
    pub(super) fn remove_guarded_selects(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let effects = self.effects();
        let mut demands = vec![Demand::Unused; self.insts.len()];
        let mut repl = vec![None; self.insts.len()];
        for &b in &tree.order {
            if let Some(Term::CondBr(c, ..)) = self.blocks[b].term {
                Demand::Always.record(&mut demands, c);
            }
            for &p in &self.blocks[b].phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    Demand::Always.record(&mut demands, v);
                });
            }
        }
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
                if let Op::Select(c, t, f) = *op {
                    if let Demand::When(guard, holds) = demand
                        && guard == c
                    {
                        let chosen = if holds { t } else { f };
                        demand.record(&mut demands, chosen);
                        repl[i as usize] = Some(chosen);
                        changed = true;
                    } else {
                        Demand::Always.record(&mut demands, c);
                        Demand::When(c, true).record(&mut demands, t);
                        Demand::When(c, false).record(&mut demands, f);
                    }
                } else {
                    let operands = if self.propagates_demand(op) {
                        demand
                    } else {
                        Demand::Always
                    };
                    for_each_operand(op, |v| operands.record(&mut demands, v));
                }
            }
        }
        if changed {
            for blk in &mut self.blocks {
                blk.body.retain(|&i| repl[i as usize].is_none());
            }
            self.rewrite_inst_values(&repl);
        }
        changed
    }

    /// Retype connected components of `i32` `Op::Phi` and `Op::Select` whose
    /// inputs are float bitcasts/constants and whose external uses bitcast to `f32`.
    pub(super) fn retype_float_joins(&mut self) -> bool {
        let Some(float) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Float)
            .map(|i| super::Ty(i as u32))
        else {
            return false;
        };
        let Some(i32t) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Int(32))
            .map(|i| super::Ty(i as u32))
        else {
            return false;
        };
        let joins: Vec<u32> = self
            .blocks
            .iter()
            .flat_map(|b| b.phis.iter().chain(&b.body).copied())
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
            let mut input = |v: V| {
                if let Some(m) = join_index(v) {
                    if n != m {
                        neighbors[n].push(m);
                        neighbors[m].push(n);
                    }
                } else if matches!(
                    v,
                    V::Const(ci) if matches!(self.consts[ci as usize].1, Const::Int(_) | Const::Undef)
                ) {
                    // Constant bits or undef convert losslessly to float.
                } else if matches!(
                    self.op_of_v(v),
                    Some(&Op::Cast(Cast::Bitcast, f)) if self.type_of(f) == float
                ) {
                    // Already a bitcast from float.
                } else {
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
        let mut block_use = |v: V| {
            if let Some(n) = join_index(v) {
                blocked[n] = true;
            }
        };
        for b in &self.blocks {
            for &i in b.phis.iter().chain(&b.body) {
                let inst = &self.insts[i as usize];
                if let Op::Cast(Cast::Bitcast, v) = inst.op
                    && inst.ty == float
                    && let Some(n) = join_index(v)
                {
                    casts.push((i, n));
                } else if index[i as usize].is_none() {
                    for_each_operand(&inst.op, &mut block_use);
                } else if let Op::Select(c, _, _) = inst.op {
                    block_use(c);
                }
            }
            if let Some(Term::CondBr(c, ..)) = b.term {
                block_use(c);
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
        let mut any = false;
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
                any = true;
            }
        }
        if !any {
            return false;
        }
        for (n, &i) in joins.iter().enumerate() {
            if !convert[n] {
                continue;
            }
            let mut op = self.insts[i as usize].op.clone();
            let mut input = |v: V| -> V {
                if join_index(v).is_some() {
                    v
                } else if let V::Const(ci) = v {
                    match self.consts[ci as usize].1 {
                        Const::Undef => self.undef(float),
                        Const::Int(bits) => self.f32(bits as u32),
                        _ => unreachable!("proved const int or undef"),
                    }
                } else if let Some(&Op::Cast(Cast::Bitcast, f)) = self.op_of_v(v) {
                    f
                } else {
                    unreachable!("proved float bits")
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
            self.insts[i as usize] = super::Inst { ty: float, op };
        }
        self.rewrite_inst_values(&repl);
        for blk in &mut self.blocks {
            blk.body.retain(|&i| repl[i as usize].is_none());
        }
        true
    }

    /// Retypes connected components of `i32` `Op::Phi` and `Op::Select` whose
    /// inputs are low-16-bit half patterns (`zext(bitcast(h: half to i16) to i32)`
    /// or `u16` constants/undef) and whose external uses unpack back to `half`.
    pub(super) fn retype_half_joins(&mut self) -> bool {
        let Some(half_ty) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Half)
            .map(|i| super::Ty(i as u32))
        else {
            return false;
        };
        let Some(i16t) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Int(16))
            .map(|i| super::Ty(i as u32))
        else {
            return false;
        };
        let Some(i32t) = self
            .types
            .iter()
            .position(|t| *t == TypeDef::Int(32))
            .map(|i| super::Ty(i as u32))
        else {
            return false;
        };
        let joins: Vec<u32> = self
            .blocks
            .iter()
            .flat_map(|b| b.phis.iter().chain(&b.body).copied())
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
        let extract_half_in = |v: V| -> Option<V> {
            let V::Inst(zi) = v else { return None };
            let Op::Cast(Cast::ZExt, bits_v) = self.insts[zi as usize].op else {
                return None;
            };
            let V::Inst(bi) = bits_v else { return None };
            let Op::Cast(Cast::Bitcast, h_v) = self.insts[bi as usize].op else {
                return None;
            };
            (self.type_of(h_v) == half_ty).then_some(h_v)
        };
        let mut neighbors = vec![Vec::new(); joins.len()];
        let mut blocked = vec![false; joins.len()];
        for (n, &i) in joins.iter().enumerate() {
            let mut input = |v: V| {
                if let Some(m) = join_index(v) {
                    if n != m {
                        neighbors[n].push(m);
                        neighbors[m].push(n);
                    }
                } else if matches!(
                    v,
                    V::Const(ci) if matches!(self.consts[ci as usize].1, Const::Undef)
                        || matches!(self.consts[ci as usize].1, Const::Int(k) if (k as u64 & !0xFFFF) == 0)
                ) {
                    // Constant u16 bits or undef convert losslessly to half.
                } else if extract_half_in(v).is_some() {
                    // Already `zext(bitcast(h: half -> i16) -> i32)`.
                } else {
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
        let mut trunc_casts: Vec<(u32, usize)> = Vec::new();
        let mut and_set = vec![None; self.insts.len()];
        for b in &self.blocks {
            for &i in &b.body {
                let inst = &self.insts[i as usize];
                if let Op::Bin(Bin::And, a, b_op) = inst.op
                    && inst.ty == i32t
                {
                    if self.int_k(b_op) == Some((32, 0xFFFF))
                        && let Some(n) = join_index(a)
                    {
                        and_set[i as usize] = Some(n);
                    } else if self.int_k(a) == Some((32, 0xFFFF))
                        && let Some(n) = join_index(b_op)
                    {
                        and_set[i as usize] = Some(n);
                    }
                }
            }
        }
        let mut block_use = |v: V| {
            if let Some(n) = join_index(v) {
                blocked[n] = true;
            }
            if let V::Inst(ai) = v
                && let Some(n) = and_set[ai as usize]
            {
                blocked[n] = true;
            }
        };
        let mut trunc_to_join = vec![None; self.insts.len()];
        for b in &self.blocks {
            for &i in b.phis.iter().chain(&b.body) {
                let inst = &self.insts[i as usize];
                if let Op::Cast(Cast::Trunc, v) = inst.op
                    && inst.ty == i16t
                {
                    if let Some(n) = join_index(v) {
                        trunc_to_join[i as usize] = Some(n);
                        trunc_casts.push((i, n));
                        continue;
                    }
                    if let V::Inst(ai) = v
                        && let Some(n) = and_set[ai as usize]
                    {
                        trunc_to_join[i as usize] = Some(n);
                        trunc_casts.push((i, n));
                        continue;
                    }
                }
                if and_set[i as usize].is_some() {
                    continue;
                }
                if index[i as usize].is_none() {
                    for_each_operand(&inst.op, &mut block_use);
                } else {
                    for_each_operand(&inst.op, |v| {
                        if let V::Inst(ai) = v
                            && and_set[ai as usize].is_some()
                        {
                            block_use(v);
                        }
                    });
                    if let Op::Select(c, _, _) = inst.op {
                        block_use(c);
                    }
                }
            }
            if let Some(Term::CondBr(c, ..)) = b.term {
                block_use(c);
            }
        }
        let mut seen = vec![false; joins.len()];
        let mut retype = vec![false; joins.len()];
        let mut any = false;
        for start in 0..joins.len() {
            if seen[start] {
                continue;
            }
            let mut comp = Vec::new();
            let mut stack = vec![start];
            seen[start] = true;
            let mut ok = true;
            while let Some(u) = stack.pop() {
                comp.push(u);
                if blocked[u] {
                    ok = false;
                }
                for &w in &neighbors[u] {
                    if !seen[w] {
                        seen[w] = true;
                        stack.push(w);
                    }
                }
            }
            if ok && comp.iter().any(|&u| trunc_casts.iter().any(|&(_, n)| n == u)) {
                for u in comp {
                    retype[u] = true;
                    any = true;
                }
            }
        }
        if !any {
            return false;
        }
        let convert_in = |m: &mut Self, v: V| -> V {
            if let Some(m_idx) = match v {
                V::Inst(id) => index[id as usize],
                _ => None,
            } && retype[m_idx]
            {
                return v;
            }
            if let V::Const(ci) = v {
                return match m.consts[ci as usize].1 {
                    Const::Undef => m.undef(half_ty),
                    Const::Int(k) => m.f16((k as u64 & 0xFFFF) as u16),
                    _ => unreachable!(),
                };
            }
            let V::Inst(zi) = v else { unreachable!() };
            let Op::Cast(Cast::ZExt, V::Inst(bi)) = m.insts[zi as usize].op else {
                unreachable!()
            };
            let Op::Cast(Cast::Bitcast, h_v) = m.insts[bi as usize].op else {
                unreachable!()
            };
            h_v
        };
        for (n, &i) in joins.iter().enumerate() {
            if !retype[n] {
                continue;
            }
            self.insts[i as usize].ty = half_ty;
            match self.insts[i as usize].op.clone() {
                Op::Phi(inc) => {
                    let new_inc: Vec<(V, usize)> = inc
                        .into_iter()
                        .map(|(v, b)| (convert_in(self, v), b))
                        .collect();
                    self.insts[i as usize].op = Op::Phi(new_inc);
                }
                Op::Select(c, a, b) => {
                    let na = convert_in(self, a);
                    let nb = convert_in(self, b);
                    self.insts[i as usize].op = Op::Select(c, na, nb);
                }
                _ => unreachable!(),
            }
        }
        for (ti, n) in trunc_casts {
            if retype[n] {
                let join_v = V::Inst(joins[n]);
                self.insts[ti as usize].op = Op::Cast(Cast::Bitcast, join_v);
            }
        }
        for block in &mut self.blocks {
            block
                .body
                .retain(|&i| !and_set[i as usize].is_some_and(|n| retype[n]));
        }
        true
    }
}
