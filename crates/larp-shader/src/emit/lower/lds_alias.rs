// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
//! Sound static LDS address/footprint alias analysis for Wave64-to-Wave32 lowering
//! (`lower::lds_meetings` and `lower::lds_left_out`).
//!
//! When a console Wave64 compute shader runs on a Wave32 host (NVIDIA), two host waves execute
//! one console wave. A group barrier is only required between two LDS accesses from opposite
//! halves if they can touch an overlapping LDS dword (and at least one writes, excluding same-op
//! non-`_rtn` commutative atomics).
//!
//! This module extracts a provably sound static [`LdsFootprint`] for every LDS instruction in the
//! GFX10 SSA IR and computes pairwise conflict predicates across:
//! - Exact constant dword sets (`addr = const`).
//! - Bounded dword ranges (e.g. `v0 * stride + c` where `v0 = ThreadIdInGroup.x < threads_x`).
//! - Non-negative array lower bounds (`addr = unsigned_index`, static `offset >= 4`).
//! - Same-root injective stride windows (`r * stride + [a, b)` where `r` is strictly injective
//!   across lanes: `ThreadIdInGroup.x` or same-block `ds_add_rtn_u32(..., ±1)`).

use std::collections::HashMap;

use crate::gfx10::{Fields, Operand};
use crate::ir::{Inst, Program, Reg, Value};

use super::LdsUse;

/// A single byte range `[off, off + len)` relative to the `addr` VGPR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ByteSpan {
    off: u32,
    len: u32,
}

/// Returns the static `(offset, byte_len)` spans relative to `addr` for a `Fields::Ds` op,
/// or `None` for any unrecognized or non-standard LDS instruction (conservative `Any`).
fn ds_byte_spans(inst: &Inst) -> Option<(ByteSpan, Option<ByteSpan>)> {
    let Fields::Ds {
        gds: false,
        offset0,
        offset1,
        ..
    } = &inst.fields
    else {
        return None;
    };
    let name = inst.name();
    let o0 = u32::from(*offset0);
    let o1 = u32::from(*offset1);
    match name {
        "ds_read2_b32" | "ds_write2_b32" => Some((
            ByteSpan { off: o0 * 4, len: 4 },
            Some(ByteSpan { off: o1 * 4, len: 4 }),
        )),
        "ds_read2st64_b32" | "ds_write2st64_b32" => Some((
            ByteSpan { off: o0 * 256, len: 4 },
            Some(ByteSpan { off: o1 * 256, len: 4 }),
        )),
        "ds_read2_b64" | "ds_write2_b64" => Some((
            ByteSpan { off: o0 * 8, len: 8 },
            Some(ByteSpan { off: o1 * 8, len: 8 }),
        )),
        "ds_read2st64_b64" | "ds_write2st64_b64" => Some((
            ByteSpan { off: o0 * 512, len: 8 },
            Some(ByteSpan { off: o1 * 512, len: 8 }),
        )),
        _ => {
            if name.starts_with("ds_read2")
                || name.starts_with("ds_write2")
                || name.contains("src2")
                || name == "ds_append"
                || name == "ds_consume"
                || name == "ds_ordered_count"
                || name.starts_with("ds_gws")
            {
                return None;
            }
            let off = o0 | (o1 << 8);
            let len = if name.ends_with("_b128") {
                16
            } else if name.ends_with("_b96") {
                12
            } else if name.ends_with("_b64")
                || name.ends_with("_u64")
                || name.ends_with("_i64")
                || name.ends_with("_f64")
            {
                8
            } else if name.ends_with("_b32")
                || name.ends_with("_u32")
                || name.ends_with("_i32")
                || name.ends_with("_f32")
                || name.ends_with("_u8")
                || name.ends_with("_i8")
                || name.ends_with("_b8")
                || name.ends_with("_u16")
                || name.ends_with("_i16")
                || name.ends_with("_b16")
                || name.contains("_d16")
            {
                // Round sub-dword accesses up to the covering dword.
                4
            } else {
                return None;
            };
            Some((ByteSpan { off, len }, None))
        }
    }
}

/// Classification of the VGPR `addr` expression of a `Fields::Ds` instruction.
#[derive(Clone, Copy, Debug)]
enum AddrForm {
    /// Exact 32-bit byte constant `k`.
    Const(u32),
    /// Affine function `root * stride + base` of a lane-injective value `root`.
    /// If `same_block` is `Some(b)`, injectivity is only relied on between accesses in block `b`
    /// (for `ds_add_rtn_u32` slots). If `None`, `root` is shader-invariant (`ThreadIdInGroup.x`).
    Affine {
        root: Value,
        stride: u32,
        base: u32,
        max_elem: Option<u32>,
        same_block: Option<usize>,
    },
    /// Provably non-negative bounded unsigned offset: `base <= addr <= hi <= 0x0FFF_FFFF`
    /// (cannot wrap modulo 2^32 when adding small offsets).
    NonNeg { base: u32, hi: u32 },
    /// Arbitrary / unknown address.
    Unknown,
}

fn operand_const(op: &Operand) -> Option<u32> {
    match *op {
        Operand::Const(c) => crate::resource::inline(c),
        Operand::Literal(x) => Some(x),
        _ => None,
    }
}

fn read_operand_val(inst: &Inst, op: &Operand) -> Option<Value> {
    match *op {
        Operand::Vector { reg, .. } => inst.read(Reg::V(reg)),
        Operand::Scalar { code, .. } => inst.read(Reg::S(code)),
        _ => None,
    }
}

const MAX_SAFE_NONNEG: u32 = 0x0FFF_FFFF;

fn is_injective_atomic_slot(ctx: &AddrCtx<'_>, inst: &Inst, depth: u8) -> bool {
    let Fields::Ds {
        gds: false,
        addr,
        data,
        ..
    } = &inst.fields
    else {
        return false;
    };
    let name = inst.name();
    if !matches!(name, "ds_add_rtn_u32" | "ds_sub_rtn_u32") {
        return false;
    }
    // Every lane must increment the exact same constant LDS counter address;
    // otherwise two lanes hitting different counters can both receive slot 0.
    let counter_const = match addr {
        Some(op) => {
            if operand_const(op).is_some() {
                true
            } else if depth > 0
                && let Some(av) = read_operand_val(inst, op)
            {
                matches!(ctx.classify(av, depth - 1), AddrForm::Const(_))
            } else {
                false
            }
        }
        None => false,
    };
    if !counter_const {
        return false;
    }
    // Constant addend `1` (or `-1` / `0xFFFF_FFFF`): every active lane gets a strictly unique slot.
    data.first()
        .and_then(operand_const)
        .is_some_and(|k| k == 1 || k == u32::MAX)
}

struct AddrCtx<'a> {
    p: &'a Program,
    defs: HashMap<Value, (usize, usize)>,
    tid_x: Option<(Value, u32)>,
}

impl<'a> AddrCtx<'a> {
    fn new(p: &'a Program, tid_x: Option<(Value, u32)>) -> Self {
        let mut defs = HashMap::new();
        for (b, blk) in p.blocks.iter().enumerate() {
            for (i, inst) in blk.insts.iter().enumerate() {
                for &(_, v) in &inst.writes {
                    defs.insert(v, (b, i));
                }
            }
        }
        Self { p, defs, tid_x }
    }

    fn classify(&self, v: Value, depth: u8) -> AddrForm {
        if let Some((tid, max_x)) = self.tid_x
            && v == tid
        {
            return AddrForm::Affine {
                root: tid,
                stride: 1,
                base: 0,
                max_elem: Some(max_x.saturating_sub(1)),
                same_block: None,
            };
        }
        if depth == 0 {
            return AddrForm::Unknown;
        }
        let Some(&(b, i)) = self.defs.get(&v) else {
            return AddrForm::Unknown;
        };
        let inst = &self.p.blocks[b].insts[i];
        let name = inst.name();

        if is_injective_atomic_slot(self, inst, depth) {
            return AddrForm::Affine {
                root: v,
                stride: 1,
                base: 0,
                max_elem: None,
                same_block: Some(b),
            };
        }

        // Check simple scalar/vector moves, shifts, adds, multiplies.
        let (src, has_mods) = match &inst.fields {
            Fields::Valu(val) => (
                val.src.as_slice(),
                val.dpp.is_some() || val.sdwa.is_some() || val.neg != 0 || val.abs != 0,
            ),
            Fields::Sop { src, .. } => (src.as_slice(), false),
            _ => return AddrForm::Unknown,
        };
        if has_mods {
            return AddrForm::Unknown;
        }

        let eval_op = |op: &Operand| -> AddrForm {
            if let Some(k) = operand_const(op) {
                return AddrForm::Const(k);
            }
            match read_operand_val(inst, op) {
                Some(rv) => self.classify(rv, depth - 1),
                None => AddrForm::Unknown,
            }
        };

        match name {
            "v_mov_b32" | "s_mov_b32" if !src.is_empty() => eval_op(&src[0]),
            "v_xor_b32" | "s_xor_b32" if src.len() >= 2 => {
                if let (Some(a), Some(b_v)) = (read_operand_val(inst, &src[0]), read_operand_val(inst, &src[1]))
                    && a == b_v
                {
                    return AddrForm::Const(0);
                }
                AddrForm::Unknown
            }
            "v_and_b32" | "s_and_b32" if src.len() >= 2 => {
                match (eval_op(&src[0]), eval_op(&src[1])) {
                    (AddrForm::Const(a), AddrForm::Const(b_c)) => AddrForm::Const(a & b_c),
                    (AddrForm::Const(m), _) | (_, AddrForm::Const(m)) if m <= 0xFFFF => {
                        AddrForm::NonNeg { base: 0, hi: m }
                    }
                    _ => AddrForm::Unknown,
                }
            }
            "v_lshrrev_b32" | "s_lshr_b32" if src.len() >= 2 => {
                let (sh_op, val_op) = if name == "v_lshrrev_b32" {
                    (&src[0], &src[1])
                } else {
                    (&src[1], &src[0])
                };
                match (eval_op(sh_op), eval_op(val_op)) {
                    (AddrForm::Const(s), AddrForm::Const(x)) => AddrForm::Const(x >> (s & 31)),
                    (AddrForm::Const(s), _) if (16..32).contains(&s) => AddrForm::NonNeg {
                        base: 0,
                        hi: u32::MAX >> s,
                    },
                    _ => AddrForm::Unknown,
                }
            }
            "v_lshlrev_b32" | "s_lshl_b32" if src.len() >= 2 => {
                let (sh_op, val_op) = if name == "v_lshlrev_b32" {
                    (&src[0], &src[1])
                } else {
                    (&src[1], &src[0])
                };
                let AddrForm::Const(s) = eval_op(sh_op) else {
                    return AddrForm::Unknown;
                };
                if s > 8 {
                    return AddrForm::Unknown;
                }
                let mul = 1u32 << s;
                match eval_op(val_op) {
                    AddrForm::Const(x) => AddrForm::Const(x.wrapping_shl(s)),
                    AddrForm::Affine {
                        root,
                        stride,
                        base,
                        max_elem,
                        same_block,
                    } => {
                        let Some(new_stride) = stride.checked_mul(mul) else {
                            return AddrForm::Unknown;
                        };
                        let Some(new_base) = base.checked_mul(mul) else {
                            return AddrForm::Unknown;
                        };
                        if new_stride <= 1024 && new_base < 65536 {
                            AddrForm::Affine {
                                root,
                                stride: new_stride,
                                base: new_base,
                                max_elem,
                                same_block,
                            }
                        } else {
                            AddrForm::Unknown
                        }
                    }
                    AddrForm::NonNeg { base, hi } => {
                        match (base.checked_mul(mul), hi.checked_mul(mul)) {
                            (Some(nb), Some(nh)) if nh <= MAX_SAFE_NONNEG => {
                                AddrForm::NonNeg { base: nb, hi: nh }
                            }
                            _ => AddrForm::Unknown,
                        }
                    }
                    AddrForm::Unknown => AddrForm::Unknown,
                }
            }
            "v_add_nc_u32" | "v_add_co_u32" | "s_add_u32" | "s_add_i32" if src.len() >= 2 => {
                combine_add(eval_op(&src[0]), eval_op(&src[1]))
            }
            "v_lshl_add_u32" if src.len() >= 3 => {
                // `dst = (src0 << (src1 & 31)) + src2`
                let AddrForm::Const(s) = eval_op(&src[1]) else {
                    return AddrForm::Unknown;
                };
                if s > 8 {
                    return AddrForm::Unknown;
                }
                let mul = 1u32 << s;
                let lhs = match eval_op(&src[0]) {
                    AddrForm::Const(x) => AddrForm::Const(x.wrapping_shl(s)),
                    AddrForm::Affine {
                        root,
                        stride,
                        base,
                        max_elem,
                        same_block,
                    } => match (stride.checked_mul(mul), base.checked_mul(mul)) {
                        (Some(ns), Some(nb)) if ns <= 1024 && nb < 65536 => AddrForm::Affine {
                            root,
                            stride: ns,
                            base: nb,
                            max_elem,
                            same_block,
                        },
                        _ => AddrForm::Unknown,
                    },
                    AddrForm::NonNeg { base, hi } => {
                        match (base.checked_mul(mul), hi.checked_mul(mul)) {
                            (Some(nb), Some(nh)) if nh <= MAX_SAFE_NONNEG => {
                                AddrForm::NonNeg { base: nb, hi: nh }
                            }
                            _ => AddrForm::Unknown,
                        }
                    }
                    AddrForm::Unknown => AddrForm::Unknown,
                };
                combine_add(lhs, eval_op(&src[2]))
            }
            "v_mul_lo_u32" | "v_mul_u32_u24" | "s_mul_i32" if src.len() >= 2 => {
                combine_mul(eval_op(&src[0]), eval_op(&src[1]))
            }
            "v_mad_u32_u24" if src.len() >= 3 => {
                let prod = combine_mul(eval_op(&src[0]), eval_op(&src[1]));
                combine_add(prod, eval_op(&src[2]))
            }
            _ => AddrForm::Unknown,
        }
    }
}

fn combine_add(a: AddrForm, b: AddrForm) -> AddrForm {
    match (a, b) {
        (AddrForm::Const(x), AddrForm::Const(y)) => AddrForm::Const(x.wrapping_add(y)),
        (
            AddrForm::Affine {
                root,
                stride,
                base,
                max_elem,
                same_block,
            },
            AddrForm::Const(k),
        )
        | (
            AddrForm::Const(k),
            AddrForm::Affine {
                root,
                stride,
                base,
                max_elem,
                same_block,
            },
        ) if k < 65536 => match base.checked_add(k) {
            Some(nb) if nb < 65536 => AddrForm::Affine {
                root,
                stride,
                base: nb,
                max_elem,
                same_block,
            },
            _ => AddrForm::Unknown,
        },
        (
            AddrForm::Affine {
                root: r1,
                stride: s1,
                base: b1,
                max_elem: m1,
                same_block: sb1,
            },
            AddrForm::Affine {
                root: r2,
                stride: s2,
                base: b2,
                max_elem: m2,
                same_block: sb2,
            },
        ) if r1 == r2 && sb1 == sb2 => match (s1.checked_add(s2), b1.checked_add(b2)) {
            (Some(ns), Some(nb)) if ns <= 1024 && nb < 65536 => AddrForm::Affine {
                root: r1,
                stride: ns,
                base: nb,
                max_elem: m1.or(m2),
                same_block: sb1,
            },
            _ => AddrForm::Unknown,
        },
        (AddrForm::NonNeg { base, hi }, AddrForm::Const(k))
        | (AddrForm::Const(k), AddrForm::NonNeg { base, hi })
            if k < 65536 =>
        {
            match (base.checked_add(k), hi.checked_add(k)) {
                (Some(nb), Some(nh)) if nh <= MAX_SAFE_NONNEG => AddrForm::NonNeg { base: nb, hi: nh },
                _ => AddrForm::Unknown,
            }
        }
        (AddrForm::NonNeg { base: b1, hi: h1 }, AddrForm::NonNeg { base: b2, hi: h2 }) => {
            match (b1.checked_add(b2), h1.checked_add(h2)) {
                (Some(nb), Some(nh)) if nh <= MAX_SAFE_NONNEG => AddrForm::NonNeg { base: nb, hi: nh },
                _ => AddrForm::Unknown,
            }
        }
        (
            AddrForm::Affine {
                base: b1,
                stride,
                max_elem: Some(m),
                ..
            },
            AddrForm::NonNeg { base: b2, hi: h2 },
        )
        | (
            AddrForm::NonNeg { base: b2, hi: h2 },
            AddrForm::Affine {
                base: b1,
                stride,
                max_elem: Some(m),
                ..
            },
        ) => {
            let max_a = u64::from(m) * u64::from(stride) + u64::from(b1);
            let max_tot = max_a + u64::from(h2);
            if max_tot <= u64::from(MAX_SAFE_NONNEG) {
                AddrForm::NonNeg {
                    base: b1.saturating_add(b2).min(65535),
                    hi: max_tot as u32,
                }
            } else {
                AddrForm::Unknown
            }
        }
        _ => AddrForm::Unknown,
    }
}

fn combine_mul(a: AddrForm, b: AddrForm) -> AddrForm {
    match (a, b) {
        (AddrForm::Const(x), AddrForm::Const(y)) => AddrForm::Const(x.wrapping_mul(y)),
        (
            AddrForm::Affine {
                root,
                stride,
                base,
                max_elem,
                same_block,
            },
            AddrForm::Const(k),
        )
        | (
            AddrForm::Const(k),
            AddrForm::Affine {
                root,
                stride,
                base,
                max_elem,
                same_block,
            },
        ) if (1..=256).contains(&k) => match (stride.checked_mul(k), base.checked_mul(k)) {
            (Some(ns), Some(nb)) if ns <= 1024 && nb < 65536 => AddrForm::Affine {
                root,
                stride: ns,
                base: nb,
                max_elem,
                same_block,
            },
            _ => AddrForm::Unknown,
        },
        (AddrForm::NonNeg { base, hi }, AddrForm::Const(k))
        | (AddrForm::Const(k), AddrForm::NonNeg { base, hi })
            if (1..=256).contains(&k) =>
        {
            match (base.checked_mul(k), hi.checked_mul(k)) {
                (Some(nb), Some(nh)) if nh <= MAX_SAFE_NONNEG => AddrForm::NonNeg { base: nb, hi: nh },
                _ => AddrForm::Unknown,
            }
        }
        _ => AddrForm::Unknown,
    }
}

/// A single contiguous byte access `[lo, hi)` (relative to `root * stride` if `Injective`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InjectiveSpan {
    root: Value,
    stride: u32,
    byte_lo: u32,
    byte_hi: u32,
    max_elem: Option<u32>,
    same_block: Option<usize>,
}

/// Sound static footprint of a single LDS instruction.
#[derive(Clone, Debug)]
enum LdsFootprint {
    /// Exact dword indices touched (at most 8 dwords: e.g. `ds_read2_b64` = 4 dwords).
    Exact { dwords: [u16; 8], len: u8 },
    /// Dwords in `[lo, hi)` (half-open), optionally with injective stride spans for cross-lane proofs.
    Bounded {
        dw_lo: u16,
        dw_hi: u16,
        inj: [Option<InjectiveSpan>; 2],
    },
    /// Every touched dword is `>= min_dw`, optionally with injective stride spans.
    LowerBound {
        min_dw: u16,
        inj: [Option<InjectiveSpan>; 2],
    },
    /// Unknown / conservative (may touch any LDS dword).
    Any,
}

/// Returns true iff there exists an integer `k != 0` (with `|k| <= max_k` if bounded)
/// such that `lo_excl < k * s < hi_excl`.
fn contains_nonzero_multiple(lo_excl: i64, hi_excl: i64, s: i64, max_k: Option<i64>) -> bool {
    debug_assert!(s > 0);
    let num_lo = lo_excl + 1;
    let mut first = num_lo.div_euclid(s) + i64::from(num_lo.rem_euclid(s) != 0);
    let mut last = (hi_excl - 1).div_euclid(s);
    if let Some(m) = max_k {
        first = first.max(-m);
        last = last.min(m);
    }
    if first > last {
        return false;
    }
    !(first == 0 && last == 0)
}

/// Returns true iff two `InjectiveSpan`s can collide across DIFFERENT lanes (`lane_i != lane_j`).
/// Returns `None` if they do not share a compatible injective root+stride.
fn injective_spans_may_collide(a: InjectiveSpan, b: InjectiveSpan, block_a: usize, block_b: usize) -> Option<bool> {
    if a.root != b.root || a.stride != b.stride || a.stride == 0 {
        return None;
    }
    if let Some(sb) = a.same_block
        && (sb != block_a || sb != block_b)
    {
        return None;
    }
    if let Some(sb) = b.same_block
        && (sb != block_a || sb != block_b)
    {
        return None;
    }
    let max_k = a.max_elem.or(b.max_elem).map(i64::from);
    // Align byte spans to dword granularity to stay conservative with dword LDS memory.
    let a0 = i64::from(a.byte_lo & !3);
    let a1 = i64::from((a.byte_hi + 3) & !3);
    let b0 = i64::from(b.byte_lo & !3);
    let b1 = i64::from((b.byte_hi + 3) & !3);
    Some(contains_nonzero_multiple(b0 - a1, b1 - a0, i64::from(a.stride), max_k))
}

fn footprints_may_overlap(
    fa: &LdsFootprint,
    ba: usize,
    fb: &LdsFootprint,
    bb: usize,
) -> bool {
    // 1. Check same-root injective disjointness first (applies to Bounded & LowerBound alike!).
    let inj_a = match fa {
        LdsFootprint::Bounded { inj, .. } | LdsFootprint::LowerBound { inj, .. } => Some(inj),
        _ => None,
    };
    let inj_b = match fb {
        LdsFootprint::Bounded { inj, .. } | LdsFootprint::LowerBound { inj, .. } => Some(inj),
        _ => None,
    };
    if let (Some(ia), Some(ib)) = (inj_a, inj_b) {
        let mut pairs = 0usize;
        let mut all_checked = true;
        let mut any_collide = false;
        for sa in ia.iter().flatten() {
            for sb in ib.iter().flatten() {
                pairs += 1;
                match injective_spans_may_collide(*sa, *sb, ba, bb) {
                    Some(true) => any_collide = true,
                    Some(false) => {}
                    None => all_checked = false,
                }
            }
        }
        if pairs > 0 && all_checked && !any_collide {
            return false;
        }
    }

    // 2. Dword-set / interval / lower-bound overlap test.
    match (fa, fb) {
        (LdsFootprint::Any, _) | (_, LdsFootprint::Any) => true,
        (LdsFootprint::Exact { dwords: da, len: la }, LdsFootprint::Exact { dwords: db, len: lb }) => {
            da[..*la as usize].iter().any(|x| db[..*lb as usize].contains(x))
        }
        (LdsFootprint::Exact { dwords, len }, LdsFootprint::Bounded { dw_lo, dw_hi, .. })
        | (LdsFootprint::Bounded { dw_lo, dw_hi, .. }, LdsFootprint::Exact { dwords, len }) => {
            dwords[..*len as usize].iter().any(|&d| d >= *dw_lo && d < *dw_hi)
        }
        (LdsFootprint::Exact { dwords, len }, LdsFootprint::LowerBound { min_dw, .. })
        | (LdsFootprint::LowerBound { min_dw, .. }, LdsFootprint::Exact { dwords, len }) => {
            dwords[..*len as usize].iter().any(|&d| d >= *min_dw)
        }
        (
            LdsFootprint::Bounded { dw_lo: a0, dw_hi: a1, .. },
            LdsFootprint::Bounded { dw_lo: b0, dw_hi: b1, .. },
        ) => a0 < b1 && b0 < a1,
        (
            LdsFootprint::Bounded { dw_hi, .. },
            LdsFootprint::LowerBound { min_dw, .. },
        )
        | (
            LdsFootprint::LowerBound { min_dw, .. },
            LdsFootprint::Bounded { dw_hi, .. },
        ) => dw_hi > min_dw,
        (LdsFootprint::LowerBound { .. }, LdsFootprint::LowerBound { .. }) => true,
    }
}

/// Summary of every LDS access in a Wave64+LDS shader, with precomputed pairwise conflict masks
/// for O(1) lookup in `lds_meetings` and `lds_left_out`.
pub(super) struct LdsAliasTable {
    /// Map `(block, inst) -> access_id` (0..N).
    pub(super) ids: HashMap<(usize, usize), usize>,
    /// Per access: its `LdsUse` classification.
    pub(super) uses: Vec<LdsUse>,
    /// Per access: bitmask of all accesses `0..min(N, 128)` that MAY conflict with it
    /// when executed in opposite 32-lane halves.
    pub(super) conflict_mask: Vec<u128>,
    /// Per access (for `lds_meetings` even when N > 128): raw footprints + blocks.
    blocks: Vec<usize>,
    footprints: Vec<LdsFootprint>,
}

impl LdsAliasTable {
    pub(super) fn build(
        p: &Program,
        tid_x: Option<(Value, u32)>,
        lds_use_fn: impl Fn(&Inst) -> LdsUse,
    ) -> Self {
        let ctx = AddrCtx::new(p, tid_x);
        let mut ids = HashMap::new();
        let mut uses = Vec::new();
        let mut blocks = Vec::new();
        let mut footprints = Vec::new();

        for (b, blk) in p.blocks.iter().enumerate() {
            for (i, inst) in blk.insts.iter().enumerate() {
                let u = lds_use_fn(inst);
                if !matches!(u, LdsUse::Read | LdsUse::CommAtomic(_) | LdsUse::Write) {
                    continue;
                }
                let fp = compute_footprint(&ctx, inst);
                let id = uses.len();
                ids.insert((b, i), id);
                uses.push(u);
                blocks.push(b);
                footprints.push(fp);
            }
        }

        let n = uses.len();
        let tracked = n.min(128);
        let mut conflict_mask = vec![0u128; tracked];
        for a in 0..tracked {
            let mut mask = 0u128;
            for b_id in 0..tracked {
                if Self::pair_conflicts_raw(
                    uses[a],
                    &footprints[a],
                    blocks[a],
                    uses[b_id],
                    &footprints[b_id],
                    blocks[b_id],
                ) {
                    mask |= 1u128 << b_id;
                }
            }
            conflict_mask[a] = mask;
        }

        Self {
            ids,
            uses,
            conflict_mask,
            blocks,
            footprints,
        }
    }

    fn pair_conflicts_raw(
        ua: LdsUse,
        fa: &LdsFootprint,
        ba: usize,
        ub: LdsUse,
        fb: &LdsFootprint,
        bb: usize,
    ) -> bool {
        match (ua, ub) {
            (LdsUse::Read, LdsUse::Read) => false,
            (LdsUse::CommAtomic(x), LdsUse::CommAtomic(y)) if x == y => false,
            _ => footprints_may_overlap(fa, ba, fb, bb),
        }
    }

    /// True iff access `a` and access `b` may conflict when executed in opposite halves.
    pub(super) fn pair_conflicts(&self, a: usize, b: usize) -> bool {
        if a < self.conflict_mask.len() && b < 128 {
            return (self.conflict_mask[a] & (1u128 << b)) != 0;
        }
        Self::pair_conflicts_raw(
            self.uses[a],
            &self.footprints[a],
            self.blocks[a],
            self.uses[b],
            &self.footprints[b],
            self.blocks[b],
        )
    }
}

fn compute_footprint(ctx: &AddrCtx<'_>, inst: &Inst) -> LdsFootprint {
    let Some((s0, s1_opt)) = ds_byte_spans(inst) else {
        return LdsFootprint::Any;
    };
    let Fields::Ds { addr, .. } = &inst.fields else {
        return LdsFootprint::Any;
    };
    let addr_form = match addr {
        Some(op) => {
            if let Some(k) = operand_const(op) {
                AddrForm::Const(k)
            } else if let Some(v) = read_operand_val(inst, op) {
                ctx.classify(v, 10)
            } else {
                AddrForm::Unknown
            }
        }
        None => AddrForm::Unknown,
    };

    let spans: [Option<ByteSpan>; 2] = [Some(s0), s1_opt];
    match addr_form {
        AddrForm::Const(k) => {
            let mut dwords = [0u16; 8];
            let mut len = 0usize;
            for sp in spans.iter().flatten() {
                let start_b = k.wrapping_add(sp.off);
                let end_b = start_b.wrapping_add(sp.len.saturating_sub(1));
                let d0 = start_b / 4;
                let d1 = end_b / 4;
                if d1 < d0 || d1 >= u16::MAX as u32 {
                    return LdsFootprint::Any;
                }
                for d in d0..=d1 {
                    let dw = d as u16;
                    if !dwords[..len].contains(&dw) {
                        if len >= dwords.len() {
                            return LdsFootprint::Any;
                        }
                        dwords[len] = dw;
                        len += 1;
                    }
                }
            }
            LdsFootprint::Exact { dwords, len: len as u8 }
        }
        AddrForm::Affine {
            root,
            stride,
            base,
            max_elem,
            same_block,
        } => {
            let mut inj = [None; 2];
            let mut min_b = u32::MAX;
            let mut max_end_b = 0u32;
            for (idx, sp) in spans.iter().flatten().enumerate() {
                let Some(b_lo) = base.checked_add(sp.off) else {
                    return LdsFootprint::Any;
                };
                let Some(b_hi) = b_lo.checked_add(sp.len) else {
                    return LdsFootprint::Any;
                };
                if b_hi > 65536 {
                    return LdsFootprint::Any;
                }
                min_b = min_b.min(b_lo);
                max_end_b = max_end_b.max(b_hi);
                inj[idx] = Some(InjectiveSpan {
                    root,
                    stride,
                    byte_lo: b_lo,
                    byte_hi: b_hi,
                    max_elem,
                    same_block,
                });
            }
            if let Some(m) = max_elem {
                let hi_bytes = u64::from(m) * u64::from(stride) + u64::from(max_end_b);
                if hi_bytes <= 65536 {
                    let dw_lo = (min_b / 4) as u16;
                    let dw_hi = hi_bytes.div_ceil(4).min(u16::MAX as u64) as u16;
                    return LdsFootprint::Bounded { dw_lo, dw_hi, inj };
                }
            }
            let min_dw = (min_b / 4).min(u16::MAX as u32) as u16;
            LdsFootprint::LowerBound { min_dw, inj }
        }
        AddrForm::NonNeg { base, .. } => {
            let mut min_b = u32::MAX;
            for sp in spans.iter().flatten() {
                let Some(b_lo) = base.checked_add(sp.off) else {
                    return LdsFootprint::Any;
                };
                if b_lo >= 65536 {
                    return LdsFootprint::Any;
                }
                min_b = min_b.min(b_lo);
            }
            if min_b >= 4 {
                LdsFootprint::LowerBound {
                    min_dw: (min_b / 4) as u16,
                    inj: [None; 2],
                }
            } else {
                LdsFootprint::Any
            }
        }
        AddrForm::Unknown => LdsFootprint::Any,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonzero_multiple_exact_boundaries() {
        // Same 36-byte struct window [1956..1964) vs [1980..1984): no non-zero multiple of 36 in (16, 28).
        assert!(!contains_nonzero_multiple(16, 28, 36, None));
        // Adjacent fields [412..420) vs [420..424) with stride 12: no non-zero multiple of 12 in (0, 12).
        assert!(!contains_nonzero_multiple(0, 12, 12, None));
        // Identical field across DIFFERENT lanes (-8, 8) stride 12: only k=0 is inside -> disjoint across lanes!
        assert!(!contains_nonzero_multiple(-8, 8, 12, None));
        // 16-element-apart array collision [28..36) vs [220..228) stride 12: k=16 is in (184, 200) -> COLLIDES!
        assert!(contains_nonzero_multiple(184, 200, 12, Some(63)));
        // Far-apart arrays [28..36) vs [924..932) stride 12 with max_k=63: k=75 > 63 -> DISJOINT!
        assert!(!contains_nonzero_multiple(888, 904, 12, Some(63)));
        // Same far-apart arrays WITHOUT upper bound -> conservatively collides!
        assert!(contains_nonzero_multiple(888, 904, 12, None));
    }

    #[test]
    fn nonneg_empty_injective_never_vacuously_disjoint() {
        // Regression for HDR glass rainbow TGSM race: two `LowerBound` accesses with
        // `inj = [None, None]` (from `AddrForm::NonNeg`) MUST conservatively overlap,
        // never returning vacuous `false` when `ia.iter().flatten()` is empty!
        let a = LdsFootprint::LowerBound { min_dw: 16, inj: [None, None] };
        let b = LdsFootprint::LowerBound { min_dw: 16, inj: [None, None] };
        assert!(footprints_may_overlap(&a, 0, &b, 0));

        // Overlapping Bounded (with injective span) vs LowerBound (with empty inj) MUST overlap.
        let span = InjectiveSpan {
            root: Value(1),
            stride: 4,
            byte_lo: 64,
            byte_hi: 68,
            max_elem: Some(63),
            same_block: None,
        };
        let bounded = LdsFootprint::Bounded {
            dw_lo: 16,
            dw_hi: 80,
            inj: [Some(span), None],
        };
        assert!(footprints_may_overlap(&bounded, 0, &b, 0));
        assert!(footprints_may_overlap(&b, 0, &bounded, 0));

        // Disjoint Bounded [0..16) vs LowerBound >= 16 still proves disjoint via dword range!
        let low_bounded = LdsFootprint::Bounded {
            dw_lo: 0,
            dw_hi: 16,
            inj: [None, None],
        };
        assert!(!footprints_may_overlap(&low_bounded, 0, &b, 0));
    }
}
