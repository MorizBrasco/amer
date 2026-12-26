// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! A DXIL module and its LLVM 3.7 bitcode, written with compact
//! `DEFINE_ABBREV` abbreviations (codes from LLVM's `LLVMBitCodes.h`).
//!
//! Values are symbolic while the module is built ([`V`]) and numbered when
//! it is written: functions, then constants (all at module level), then the
//! instructions of `main` in block order.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

pub mod opt;
mod pairs;
pub(crate) mod verify;

/// Fast, deterministic non-cryptographic hasher (FxHash) for internal lookup
/// tables that are never iterated (so output ordering never depends on hashes).
#[derive(Default)]
pub(super) struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    pub(super) fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let w = u64::from_ne_bytes(bytes[..8].try_into().expect("8 bytes"));
            self.add(w);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let w = u32::from_ne_bytes(bytes[..4].try_into().expect("4 bytes"));
            self.add(u64::from(w));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let w = u16::from_ne_bytes(bytes[..2].try_into().expect("2 bytes"));
            self.add(u64::from(w));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add(u64::from(b));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }
    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(u64::from(i));
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
    #[inline]
    fn write_i64(&mut self, i: i64) {
        self.add(i as u64);
    }
}

pub(super) type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Ty(u32);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TypeDef {
    Void,
    Int(u32),
    Half,
    Float,
    Double,
    /// Pointee and address space.
    Ptr(Ty, u32),
    Struct(Option<String>, Vec<Ty>),
    Array(u32, Ty),
    Func(Ty, Vec<Ty>),
}

/// A value: a global variable, a function, a module constant, or an
/// instruction result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum V {
    Global(u32),
    Func(u32),
    Const(u32),
    Inst(u32),
}

/// A global variable declaration (thread-group shared memory).
struct Global {
    name: String,
    ty: Ty,
    /// Its pointer type.
    ptr: Ty,
    space: u32,
    /// An internal constant with this initialiser (a constant table).
    init: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Const {
    Int(i64),
    Half(u16),
    Float(u32),
    Undef,
    Aggregate(Vec<u32>),
}

/// LLVM binary opcodes (the same codes serve the float forms).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bin {
    Add = 0,
    Sub = 1,
    Mul = 2,
    UDiv = 3,
    SDiv = 4,
    URem = 5,
    Shl = 7,
    LShr = 8,
    AShr = 9,
    And = 10,
    Or = 11,
    Xor = 12,
}

/// `atomicrmw` operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rmw {
    Xchg = 0,
    Add = 1,
    Sub = 2,
    And = 3,
    Or = 5,
    Xor = 6,
    Max = 7,
    Min = 8,
    UMax = 9,
    UMin = 10,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cast {
    Trunc = 0,
    ZExt = 1,
    SExt = 2,
    FpToUi = 3,
    FpToSi = 4,
    UiToFp = 5,
    SiToFp = 6,
    FpTrunc = 7,
    FpExt = 8,
    Bitcast = 11,
}

/// Compare predicates: floats 0-15, integers 32-41.
pub(crate) mod pred {
    // FALSE and TRUE are not emitted: WARP removes its device on them (and
    // DXC folds them away), so constant compares lower as constants.
    #[allow(dead_code)]
    pub const FALSE: u8 = 0;
    pub const OEQ: u8 = 1;
    pub const OGT: u8 = 2;
    pub const OGE: u8 = 3;
    pub const OLT: u8 = 4;
    pub const OLE: u8 = 5;
    // Not emitted: the AMD D3D12 driver treats it as UNE, so `v_cmp_lg`
    // lowers as OLT | OGT instead.
    #[allow(dead_code)]
    pub const ONE: u8 = 6;
    pub const ORD: u8 = 7;
    pub const UNO: u8 = 8;
    pub const UEQ: u8 = 9;
    pub const UGT: u8 = 10;
    pub const UGE: u8 = 11;
    pub const ULT: u8 = 12;
    pub const ULE: u8 = 13;
    pub const UNE: u8 = 14;
    #[allow(dead_code)]
    pub const TRUE: u8 = 15;
    pub const EQ: u8 = 32;
    pub const NE: u8 = 33;
    pub const IUGT: u8 = 34;
    pub const IUGE: u8 = 35;
    pub const IULT: u8 = 36;
    pub const IULE: u8 = 37;
    pub const SGT: u8 = 38;
    pub const SGE: u8 = 39;
    pub const SLT: u8 = 40;
    pub const SLE: u8 = 41;
}

#[derive(Debug, Clone)]
pub(crate) enum Op {
    Bin(Bin, V, V),
    Cast(Cast, V),
    Cmp(u8, V, V),
    Select(V, V, V),
    Extract(V, u32),
    Call(u32, Vec<V>),
    /// Filled in later: (value, block).
    Phi(Vec<(V, usize)>),
    /// `getelementptr` over the pointee type, from a pointer.
    Gep(Ty, V, Vec<V>),
    Load(V),
    /// Pointer, value.
    Store(V, V),
    AtomicRmw(Rmw, V, V),
    /// Pointer, expected, new; returns `{i32, i1}`.
    CmpXchg(V, V, V),
}

#[derive(Debug, Clone)]
struct Inst {
    ty: Ty,
    op: Op,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Term {
    Br(usize),
    CondBr(V, usize, usize),
    Ret,
}

#[derive(Debug, Clone, Default)]
struct Block {
    phis: Vec<u32>,
    body: Vec<u32>,
    term: Option<Term>,
}

/// Function attributes of a `dx.op` declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attr {
    ReadNone = 1,
    NoUnwind = 2,
    ReadOnly = 3,
    /// Barriers.
    NoDuplicate = 4,
}

struct Func {
    name: String,
    ty: Ty,
    attr: Option<Attr>,
    body: bool,
}

/// A metadata node operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Md(u32);

enum MdDef {
    Str(String),
    Value(Ty, V),
    Node(Vec<Option<Md>>),
}

#[derive(Default)]
pub(crate) struct Module {
    types: Vec<TypeDef>,
    type_ids: FxHashMap<TypeDef, u32>,
    /// Cached primitive type ids, populated on first insertion so `types` order
    /// is unchanged while hot queries (`i32`, `bool`, `void`, `f32`) avoid hashing.
    ty_void: Option<Ty>,
    ty_i1: Option<Ty>,
    ty_i8: Option<Ty>,
    ty_i16: Option<Ty>,
    ty_i32: Option<Ty>,
    ty_f16: Option<Ty>,
    ty_f32: Option<Ty>,
    /// Whether the module declares SM 6.2 native 16-bit types (`i8:8-i16:16-f16:16`
    /// data layout instead of `i8:32-i16:32-f16:32`).
    pub(crate) native_low_precision: bool,
    consts: Vec<(Ty, Const)>,
    const_ids: FxHashMap<(Ty, Const), u32>,
    globals: Vec<Global>,
    funcs: Vec<Func>,
    func_ids: FxHashMap<String, u32>,
    insts: Vec<Inst>,
    blocks: Vec<Block>,
    mds: Vec<MdDef>,
    named: Vec<(String, Vec<Md>)>,
}

impl Module {
    fn ty(&mut self, def: TypeDef) -> Ty {
        if let Some(&t) = self.type_ids.get(&def) {
            return Ty(t);
        }
        let t = Ty(self.types.len() as u32);
        match def {
            TypeDef::Void => self.ty_void = Some(t),
            TypeDef::Int(1) => self.ty_i1 = Some(t),
            TypeDef::Int(8) => self.ty_i8 = Some(t),
            TypeDef::Int(16) => self.ty_i16 = Some(t),
            TypeDef::Int(32) => self.ty_i32 = Some(t),
            TypeDef::Half => self.ty_f16 = Some(t),
            TypeDef::Float => self.ty_f32 = Some(t),
            _ => {}
        }
        self.types.push(def.clone());
        self.type_ids.insert(def, t.0);
        t
    }

    pub fn void(&mut self) -> Ty {
        if let Some(t) = self.ty_void {
            return t;
        }
        self.ty(TypeDef::Void)
    }
    pub fn int(&mut self, bits: u32) -> Ty {
        match bits {
            1 => {
                if let Some(t) = self.ty_i1 {
                    return t;
                }
            }
            8 => {
                if let Some(t) = self.ty_i8 {
                    return t;
                }
            }
            16 => {
                if let Some(t) = self.ty_i16 {
                    return t;
                }
            }
            32 => {
                if let Some(t) = self.ty_i32 {
                    return t;
                }
            }
            _ => {}
        }
        self.ty(TypeDef::Int(bits))
    }
    pub fn half(&mut self) -> Ty {
        if let Some(t) = self.ty_f16 {
            return t;
        }
        self.ty(TypeDef::Half)
    }
    /// If `x` is `rad * (1/2pi)` or `FMad(rad, 1/2pi, ±0.0)`, returns `Some(rad)`
    /// so `trig_turns` can collapse the Xbox radian->turns->radian roundtrip.
    pub(crate) fn scaled_by_inv_2pi(&self, x: V) -> Option<V> {
        self.scaled_by_inv_2pi_phase(x).and_then(|(rad, q)| (q == 0).then_some(rad))
    }

    pub(crate) fn remap_user_at(&mut self, load_id: u32, row_v: V, ext_id: u32, new_idx: u32) {
        let new_row_k = self.i32(new_idx / 4);
        let new_row = match row_v {
            V::Inst(ri) => {
                if let Op::Bin(Bin::Add, _, zero) = self.insts[ri as usize].op {
                    self.insts[ri as usize].op = Op::Bin(Bin::Add, new_row_k, zero);
                    row_v
                } else {
                    new_row_k
                }
            }
            _ => new_row_k,
        };
        if let Op::Call(_, ref mut args) = self.insts[load_id as usize].op
            && args.len() >= 3
        {
            args[2] = new_row;
        }
        if let Op::Extract(src, _) = self.insts[ext_id as usize].op {
            self.insts[ext_id as usize].op = Op::Extract(src, new_idx % 4);
        }
    }

    /// Recognizes `rad * (1/2pi) [+ k]` where `k ∈ {0, ±0.25, ±0.5, ±0.75, ±1.0}`, returning
    /// `(rad, quarter_turns_mod_4)`.
    pub(crate) fn scaled_by_inv_2pi_phase(&self, x: V) -> Option<(V, u8)> {
        let V::Inst(id) = x else { return None };
        let fbits = |v: V| -> Option<u32> {
            let V::Const(c) = v else { return None };
            match self.consts.get(c as usize)?.1 {
                Const::Float(b) => Some(b),
                _ => None,
            }
        };
        let is_inv_2pi = |v: V| -> bool {
            fbits(v).is_some_and(|b| (0x3e22_f982..=0x3e22_f984).contains(&b))
        };
        let phase_q = |v: V| -> Option<u8> {
            let b = fbits(v)?;
            match b {
                0 | 0x8000_0000 | 0x3f80_0000 | 0xbf80_0000 => Some(0),
                0x3e80_0000 | 0xbf40_0000 => Some(1),
                0x3f00_0000 | 0xbf00_0000 => Some(2),
                0xbe80_0000 | 0x3f40_0000 => Some(3),
                _ => None,
            }
        };
        let mul_rad = |a: V, b: V| -> Option<V> {
            if is_inv_2pi(b) {
                Some(a)
            } else if is_inv_2pi(a) {
                Some(b)
            } else {
                None
            }
        };
        match &self.insts[id as usize].op {
            Op::Bin(Bin::Mul, a, b) => mul_rad(*a, *b).map(|r| (r, 0)),
            Op::Bin(Bin::Add, a, b) => {
                if let Some(q) = phase_q(*b)
                    && let Some(r) = self.scaled_by_inv_2pi(*a)
                {
                    return Some((r, q));
                }
                if let Some(q) = phase_q(*a)
                    && let Some(r) = self.scaled_by_inv_2pi(*b)
                {
                    return Some((r, q));
                }
                None
            }
            Op::Bin(Bin::Sub, a, b) => {
                if let Some(q) = phase_q(*b)
                    && let Some(r) = self.scaled_by_inv_2pi(*a)
                {
                    return Some((r, (4 - q) & 3));
                }
                None
            }
            Op::Call(f, args)
                if args.len() == 4
                    && self.funcs[*f as usize].name == "dx.op.tertiary.f32"
                    && self.int_k(args[0]) == Some((32, 46)) =>
            {
                let q = phase_q(args[3])?;
                mul_rad(args[1], args[2]).map(|r| (r, q))
            }
            _ => None,
        }
    }

    /// Peels any `Cast::Bitcast` wrappers around `v`.
    pub(crate) fn strip_bitcasts(&self, mut v: V) -> V {
        for _ in 0..8 {
            if let V::Inst(id) = v
                && let Op::Cast(Cast::Bitcast, inner) = self.insts[id as usize].op
            {
                v = inner;
                continue;
            }
            break;
        }
        v
    }

    /// Extracts the `u32` value of a 32-bit integer constant `v`.
    pub(crate) fn i32_k(&self, v: V) -> Option<u32> {
        match v {
            V::Const(i) => {
                let (ty, c) = &self.consts[i as usize];
                match (&self.types[ty.0 as usize], c) {
                    (TypeDef::Int(32), Const::Int(x)) => Some(*x as u32),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Evaluates a small tree of constant 32-bit integer arithmetic (e.g. `1 & 31`
    /// emitted by un-folded shift masks prior to `opt.rs` constant folding).
    fn eval_i32_k(&self, v: V, depth: u8) -> Option<u32> {
        if let Some(k) = self.i32_k(v) {
            return Some(k);
        }
        if depth == 0 {
            return None;
        }
        let V::Inst(id) = v else { return None };
        match self.insts[id as usize].op {
            Op::Bin(op, a, b) => {
                let (ka, kb) = (self.eval_i32_k(a, depth - 1)?, self.eval_i32_k(b, depth - 1)?);
                match op {
                    Bin::Add => Some(ka.wrapping_add(kb)),
                    Bin::Sub => Some(ka.wrapping_sub(kb)),
                    Bin::Mul => Some(ka.wrapping_mul(kb)),
                    Bin::And => Some(ka & kb),
                    Bin::Or => Some(ka | kb),
                    Bin::Xor => Some(ka ^ kb),
                    Bin::Shl if kb < 32 => Some(ka.wrapping_shl(kb)),
                    Bin::LShr if kb < 32 => Some(ka.wrapping_shr(kb)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Conservative 4-bit residue mask of `v % 4`: bit `r` (`0..=3`) is set when
    /// `v % 4 == r` is possible. Values in `zero_mod4` are known multiples of 4
    /// (such as raw-buffer `SLOT_SHIFTS` dwords, always `0 | 4 | 8 | 12`).
    pub(crate) fn mod4_mask(&self, v: V, zero_mod4: &std::collections::HashSet<V>) -> u8 {
        self.mod4_mask_depth(v, zero_mod4, 10)
    }

    fn mod4_mask_depth(&self, v: V, zero_mod4: &std::collections::HashSet<V>, depth: u8) -> u8 {
        if let Some(k) = self.i32_k(v) {
            return 1u8 << (k & 3);
        }
        if zero_mod4.contains(&v) {
            return 0b0001;
        }
        if depth == 0 {
            return 0b1111;
        }
        let V::Inst(id) = v else {
            return 0b1111;
        };
        let convolve = |ma: u8, mb: u8, f: fn(u8, u8) -> u8| -> u8 {
            let mut out = 0u8;
            for ra in 0..4u8 {
                if ma & (1 << ra) == 0 {
                    continue;
                }
                for rb in 0..4u8 {
                    if mb & (1 << rb) == 0 {
                        continue;
                    }
                    out |= 1 << (f(ra, rb) & 3);
                }
            }
            out
        };
        match &self.insts[id as usize].op {
            Op::Bin(op, a, b) => match op {
                Bin::Add => {
                    let (ma, mb) = (
                        self.mod4_mask_depth(*a, zero_mod4, depth - 1),
                        self.mod4_mask_depth(*b, zero_mod4, depth - 1),
                    );
                    convolve(ma, mb, |x, y| x.wrapping_add(y))
                }
                Bin::Sub => {
                    let (ma, mb) = (
                        self.mod4_mask_depth(*a, zero_mod4, depth - 1),
                        self.mod4_mask_depth(*b, zero_mod4, depth - 1),
                    );
                    convolve(ma, mb, |x, y| x.wrapping_add(4 - y))
                }
                Bin::Mul => {
                    let (ma, mb) = (
                        self.mod4_mask_depth(*a, zero_mod4, depth - 1),
                        self.mod4_mask_depth(*b, zero_mod4, depth - 1),
                    );
                    convolve(ma, mb, |x, y| x * y)
                }
                Bin::And => {
                    let (ma, mb) = (
                        self.mod4_mask_depth(*a, zero_mod4, depth - 1),
                        self.mod4_mask_depth(*b, zero_mod4, depth - 1),
                    );
                    convolve(ma, mb, |x, y| x & y)
                }
                Bin::Or => {
                    let (ma, mb) = (
                        self.mod4_mask_depth(*a, zero_mod4, depth - 1),
                        self.mod4_mask_depth(*b, zero_mod4, depth - 1),
                    );
                    convolve(ma, mb, |x, y| x | y)
                }
                Bin::Xor => {
                    let (ma, mb) = (
                        self.mod4_mask_depth(*a, zero_mod4, depth - 1),
                        self.mod4_mask_depth(*b, zero_mod4, depth - 1),
                    );
                    convolve(ma, mb, |x, y| x ^ y)
                }
                Bin::Shl => match self.eval_i32_k(*b, 4) {
                    Some(0) => self.mod4_mask_depth(*a, zero_mod4, depth - 1),
                    Some(1) => {
                        let ma = self.mod4_mask_depth(*a, zero_mod4, depth - 1);
                        let mut out = 0u8;
                        if ma & 0b0101 != 0 {
                            out |= 0b0001;
                        }
                        if ma & 0b1010 != 0 {
                            out |= 0b0100;
                        }
                        out
                    }
                    Some(sh) if sh < 32 => 0b0001,
                    _ => 0b1111,
                },
                _ => 0b1111,
            },
            Op::Select(_, t, f) => {
                self.mod4_mask_depth(*t, zero_mod4, depth - 1)
                    | self.mod4_mask_depth(*f, zero_mod4, depth - 1)
            }
            Op::Call(fid, args) => {
                if self.funcs[*fid as usize].name == "dx.op.binary.i32"
                    && args.len() == 3
                    && matches!(self.i32_k(args[0]), Some(37..=40))
                {
                    self.mod4_mask_depth(args[1], zero_mod4, depth - 1)
                        | self.mod4_mask_depth(args[2], zero_mod4, depth - 1)
                } else {
                    0b1111
                }
            }
            _ => 0b1111,
        }
    }

    /// Matches the Xbox cubemap coordinate formula `fma(v_cubesc/tc(x,y,z), rcp(|v_cubema(x,y,z)|), 1.5)`
    /// (including `FAdd(FMul/legacy_mul, 1.5)` variants) so `cube_direction` can pass `[x, y, z]`
    /// directly to D3D12 `TEX.CUBE` (`~91 -> 0` ops per cubemap sample).
    pub(crate) fn match_cube_coord(
        &self,
        coord: V,
        want_part: u8,
        xyz: [V; 3],
        parts: &std::collections::HashMap<V, (u8, [V; 3])>,
    ) -> bool {
        let fbits = |v: V| -> Option<u32> {
            let V::Const(c) = v else { return None };
            match self.consts.get(c as usize)?.1 {
                Const::Float(b) => Some(b),
                _ => None,
            }
        };
        let is_1_5 = |v: V| fbits(v) == Some(1.5f32.to_bits());
        let is_1_0 = |v: V| fbits(v) == Some(1.0f32.to_bits());
        let is_part = |v: V, p: u8| -> bool {
            let u = self.strip_bitcasts(v);
            parts.get(&u).is_some_and(|&(k, arr)| k == p && arr == xyz)
        };
        let is_abs_ma = |v: V| -> bool {
            let u = self.strip_bitcasts(v);
            if let V::Inst(id) = u {
                match &self.insts[id as usize].op {
                    Op::Call(f, args)
                        if self.funcs[*f as usize].name == "dx.op.unary.f32"
                            && args.len() == 2
                            && self.int_k(args[0]) == Some((32, 6)) =>
                    {
                        return is_part(args[1], 3);
                    }
                    Op::Bin(Bin::And, a, b) => {
                        if self.int_k(*b) == Some((32, 0x7FFF_FFFF)) && is_part(*a, 3) {
                            return true;
                        }
                        if self.int_k(*a) == Some((32, 0x7FFF_FFFF)) && is_part(*b, 3) {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            false
        };
        let is_rcp_abs_ma = |v: V| -> bool {
            let u = self.strip_bitcasts(v);
            if let V::Inst(id) = u
                && let Op::Bin(Bin::SDiv, num, den) = self.insts[id as usize].op
            {
                return is_1_0(num) && is_abs_ma(den);
            }
            false
        };
        let pair_matches = |a: V, b: V| -> bool {
            (is_part(a, want_part) && is_rcp_abs_ma(b))
                || (is_part(b, want_part) && is_rcp_abs_ma(a))
        };
        let u = self.strip_bitcasts(coord);
        let V::Inst(id) = u else { return false };
        match &self.insts[id as usize].op {
            Op::Call(f, args)
                if args.len() == 4
                    && self.funcs[*f as usize].name == "dx.op.tertiary.f32"
                    && self.int_k(args[0]) == Some((32, 46))
                    && is_1_5(args[3]) =>
            {
                pair_matches(args[1], args[2])
            }
            Op::Bin(Bin::Add, a, b) => {
                let prod = if is_1_5(*b) {
                    *a
                } else if is_1_5(*a) {
                    *b
                } else {
                    return false;
                };
                let prod = self.strip_bitcasts(prod);
                let V::Inst(pid) = prod else { return false };
                let mul_v = match self.insts[pid as usize].op {
                    Op::Select(_, t, f) => {
                        if fbits(t) == Some(0) {
                            f
                        } else if fbits(f) == Some(0) {
                            t
                        } else {
                            return false;
                        }
                    }
                    _ => prod,
                };
                let V::Inst(mid) = self.strip_bitcasts(mul_v) else {
                    return false;
                };
                matches!(self.insts[mid as usize].op, Op::Bin(Bin::Mul, x, y) if pair_matches(x, y))
            }
            _ => false,
        }
    }

    pub fn float(&mut self) -> Ty {
        if let Some(t) = self.ty_f32 {
            return t;
        }
        self.ty(TypeDef::Float)
    }
    pub fn double(&mut self) -> Ty {
        self.ty(TypeDef::Double)
    }
    pub fn ptr(&mut self, to: Ty) -> Ty {
        self.ty(TypeDef::Ptr(to, 0))
    }
    pub fn ptr_in(&mut self, to: Ty, space: u32) -> Ty {
        self.ty(TypeDef::Ptr(to, space))
    }
    pub fn array(&mut self, n: u32, of: Ty) -> Ty {
        self.ty(TypeDef::Array(n, of))
    }
    pub fn named_struct(&mut self, name: &str, fields: Vec<Ty>) -> Ty {
        self.ty(TypeDef::Struct(Some(name.into()), fields))
    }
    pub fn func_ty(&mut self, ret: Ty, params: Vec<Ty>) -> Ty {
        self.ty(TypeDef::Func(ret, params))
    }

    fn is_void(&self, t: Ty) -> bool {
        self.types[t.0 as usize] == TypeDef::Void
    }

    fn constant(&mut self, ty: Ty, c: Const) -> V {
        let key = (ty, c);
        if let Some(&i) = self.const_ids.get(&key) {
            return V::Const(i);
        }
        let i = self.consts.len() as u32;
        self.consts.push(key.clone());
        self.const_ids.insert(key, i);
        V::Const(i)
    }

    pub fn int_const(&mut self, ty: Ty, v: i64) -> V {
        self.constant(ty, Const::Int(v))
    }
    pub fn i32(&mut self, v: u32) -> V {
        let t = self.int(32);
        self.int_const(t, i64::from(v as i32))
    }
    pub fn i8(&mut self, v: u8) -> V {
        let t = self.int(8);
        self.int_const(t, i64::from(v as i8))
    }
    pub fn bool(&mut self, v: bool) -> V {
        let t = self.int(1);
        self.int_const(t, -i64::from(v))
    }
    pub fn f16(&mut self, bits: u16) -> V {
        let t = self.half();
        self.constant(t, Const::Half(bits))
    }
    pub fn f32(&mut self, bits: u32) -> V {
        let t = self.float();
        self.constant(t, Const::Float(bits))
    }
    pub fn undef(&mut self, ty: Ty) -> V {
        self.constant(ty, Const::Undef)
    }
    /// A constant struct or array of constants.
    pub fn aggregate(&mut self, ty: Ty, fields: &[V]) -> V {
        let ids = fields
            .iter()
            .map(|f| match f {
                V::Const(i) => *i,
                _ => panic!("aggregate of a non-constant"),
            })
            .collect();
        self.constant(ty, Const::Aggregate(ids))
    }

    /// The value of an integer constant; `None` for anything else.
    pub fn int_value(&self, v: V) -> Option<i64> {
        match v {
            V::Const(i) => match self.consts[i as usize].1 {
                Const::Int(x) => Some(x),
                _ => None,
            },
            _ => None,
        }
    }

    /// Remaps the signature element ID (`args[1]`) of every `dx.op.storeOutput.*`
    /// and `dx.op.storeVertexOutput.*` call after dead output elements are dropped.
    pub(crate) fn remap_output_ids(&mut self, remap: &[Option<u32>]) {
        let new_consts: Vec<Option<V>> = remap
            .iter()
            .map(|o| o.map(|new_id| self.i32(new_id)))
            .collect();
        for inst in &mut self.insts {
            if let Op::Call(f, ref mut args) = inst.op {
                let name = self.funcs[f as usize].name.as_str();
                if (name.starts_with("dx.op.storeOutput.")
                    || name.starts_with("dx.op.storeVertexOutput."))
                    && let Some(&out_id_v) = args.get(1)
                    && let V::Const(ci) = out_id_v
                    && let Const::Int(old_id) = self.consts[ci as usize].1
                    && old_id >= 0
                {
                    let mapped = new_consts
                        .get(old_id as usize)
                        .copied()
                        .flatten()
                        .expect("surviving storeOutput references a compacted-out element");
                    args[1] = mapped;
                }
            }
        }
    }

    /// Per-input-element column usage bitmask (relative to each element's `col`)
    /// observed across surviving `dx.op.loadInput.*` and `dx.op.attributeAtVertex.*`
    /// calls after dead-code elimination.
    pub(crate) fn input_usage(&self, count: usize) -> Vec<u8> {
        let mut usage = vec![0u8; count];
        for blk in &self.blocks {
            for &id in &blk.body {
                if let Op::Call(f, ref args) = self.insts[id as usize].op {
                    let name = self.funcs[f as usize].name.as_str();
                    if (name.starts_with("dx.op.loadInput.")
                        || name.starts_with("dx.op.attributeAtVertex."))
                        && let Some(&in_id_v) = args.get(1)
                        && let Some(in_id) = self.int_value(in_id_v)
                        && in_id >= 0
                        && (in_id as usize) < count
                    {
                        let slot = &mut usage[in_id as usize];
                        if let Some(&col_v) = args.get(3)
                            && let Some(col) = self.int_value(col_v)
                            && (0..4).contains(&col)
                        {
                            *slot |= 1u8 << (col as u8);
                        } else {
                            *slot = 0xF;
                        }
                    }
                }
            }
        }
        usage
    }

    /// The value of an f32 constant (unwrapping `bitcast` from `i32`); `None` for anything else.
    pub fn float_k(&self, mut v: V) -> Option<f32> {
        loop {
            match v {
                V::Const(i) => {
                    return match self.consts[i as usize].1 {
                        Const::Float(bits) => Some(f32::from_bits(bits)),
                        Const::Int(bits)
                            if matches!(self.types[self.consts[i as usize].0.0 as usize], TypeDef::Int(32)) =>
                        {
                            Some(f32::from_bits(bits as u32))
                        }
                        _ => None,
                    };
                }
                V::Inst(i) => match self.insts[i as usize].op {
                    Op::Cast(Cast::Bitcast, inner) => v = inner,
                    _ => return None,
                },
                _ => return None,
            }
        }
    }

    /// The raw IEEE-754 bits of an f16 constant (unwrapping `bitcast` and `trunc` from
    /// `i32`/`i16`); `None` for anything else.
    pub fn half_k(&self, mut v: V) -> Option<u16> {
        loop {
            match v {
                V::Const(i) => {
                    return match self.consts[i as usize].1 {
                        Const::Half(bits) => Some(bits),
                        Const::Int(bits)
                            if matches!(
                                self.types[self.consts[i as usize].0.0 as usize],
                                TypeDef::Int(16 | 32)
                            ) =>
                        {
                            Some(bits as u16)
                        }
                        _ => None,
                    };
                }
                V::Inst(i) => match self.insts[i as usize].op {
                    Op::Cast(Cast::Bitcast | Cast::Trunc, inner) => v = inner,
                    _ => return None,
                },
                _ => return None,
            }
        }
    }

    #[cfg(all(test, windows))]
    pub(super) fn typed_buffer_accesses(&self) -> impl Iterator<Item = (&str, [i64; 2], Option<i64>)> {
        self.insts.iter().filter_map(move |inst| {
            let Op::Call(func, args) = &inst.op else { return None };
            let name = self.funcs[*func as usize].name.as_str();
            let store = name.starts_with("dx.op.bufferStore.");
            if !store && !name.starts_with("dx.op.bufferLoad.") {
                return None;
            }
            let V::Inst(handle) = *args.get(1)? else { return None };
            let Op::Call(annotate, props) = &self.insts[handle as usize].op else { return None };
            if self.funcs[*annotate as usize].name != "dx.op.annotateHandle" {
                return None;
            }
            let V::Const(props) = *props.get(2)? else { return None };
            let Const::Aggregate(values) = &self.consts[props as usize].1 else { return None };
            let [kind, format] = values.as_slice() else { return None };
            let props = [self.int_value(V::Const(*kind))?, self.int_value(V::Const(*format))?];
            let mask = if store { self.int_value(*args.last()?) } else { None };
            Some((name, props, mask))
        })
    }

    /// Each `cbufferLoadLegacy` on `handle`, before any clean-up: its constant row, and the
    /// value added to that row if the row is `row + value` (`None` for a constant row).
    #[cfg(test)]
    pub(super) fn cbuffer_rows(&self, handle: V) -> Vec<(i64, Option<V>)> {
        self.insts.iter().filter_map(|inst| {
            let Op::Call(func, args) = &inst.op else { return None };
            if !self.funcs[*func as usize].name.starts_with("dx.op.cbufferLoadLegacy.") || args.get(1) != Some(&handle) {
                return None;
            }
            let row = *args.get(2)?;
            if let Some(r) = self.int_value(row) {
                return Some((r, None));
            }
            let V::Inst(i) = row else { return None };
            let Op::Bin(Bin::Add, a, b) = self.insts[i as usize].op else { return None };
            Some((self.int_value(a)?, Some(b)))
        }).collect()
    }

    /// Gives constant `old` the content of `new` (both stay valid).
    pub fn replace_const(&mut self, old: V, new: V) {
        if let (V::Const(o), V::Const(n)) = (old, new) {
            self.consts[o as usize] = self.consts[n as usize].clone();
        }
    }

    /// Looks up an already-declared `dx.op.<name>` function without allocating
    /// a `String` or parameter `Vec<Ty>` on hit, verifying its stored signature
    /// matches `(ret, [opcode_ty, args...])` so no type-table side effect is
    /// ever bypassed on a mismatch.
    pub(crate) fn existing_dx_op(
        &self,
        name: &str,
        ret: Ty,
        opcode_ty: Ty,
        args: &[V],
    ) -> Option<V> {
        let mut buf = [0u8; 64];
        let id = if 6 + name.len() <= buf.len() {
            buf[..6].copy_from_slice(b"dx.op.");
            buf[6..6 + name.len()].copy_from_slice(name.as_bytes());
            let key = std::str::from_utf8(&buf[..6 + name.len()]).ok()?;
            *self.func_ids.get(key)?
        } else {
            let full = format!("dx.op.{name}");
            *self.func_ids.get(&full)?
        };
        let fty = self.funcs[id as usize].ty;
        let TypeDef::Func(f_ret, ref f_params) = self.types[fty.0 as usize] else {
            return None;
        };
        if f_ret != ret || f_params.len() != 1 + args.len() || f_params[0] != opcode_ty {
            return None;
        }
        for (&p, &a) in f_params[1..].iter().zip(args) {
            if p != self.type_of(a) {
                return None;
            }
        }
        Some(V::Func(id))
    }

    /// A function declaration (or `main` with `body`), found by name.
    pub fn function(&mut self, name: &str, ty: Ty, attr: Option<Attr>, body: bool) -> V {
        if let Some(&i) = self.func_ids.get(name) {
            return V::Func(i);
        }
        let i = self.funcs.len() as u32;
        self.funcs.push(Func {
            name: name.into(),
            ty,
            attr,
            body,
        });
        self.func_ids.insert(name.into(), i);
        V::Func(i)
    }

    /// An external global of type `ty` in address space `space` (DXIL
    /// declares thread-group shared memory this way).
    pub fn global(&mut self, name: &str, ty: Ty, space: u32) -> V {
        let ptr = self.ptr_in(ty, space);
        self.globals.push(Global {
            name: name.into(),
            ty,
            ptr,
            space,
            init: None,
        });
        V::Global(self.globals.len() as u32 - 1)
    }

    /// An internal constant global initialised with the constant `init`.
    pub fn constant_global(&mut self, name: &str, init: V) -> V {
        let V::Const(i) = init else {
            panic!("a global initialised with a non-constant")
        };
        let ty = self.consts[i as usize].0;
        let g = self.global(name, ty, 0);
        if let V::Global(n) = g {
            self.globals[n as usize].init = Some(i);
        }
        g
    }

    /// Resizes an array global (e.g. `@exch` in `addrspace(3)`) to `[new_len x elem]`
    /// and updates its pointer type and every `Op::Gep` instruction indexing it.
    pub(crate) fn resize_global_array(&mut self, global: V, new_len: u32) {
        let V::Global(gid) = global else {
            panic!("resize_global_array of non-global")
        };
        let (old_ty, space) = {
            let g = &self.globals[gid as usize];
            (g.ty, g.space)
        };
        let TypeDef::Array(old_len, elem) = self.types[old_ty.0 as usize] else {
            panic!("resize_global_array of non-array global")
        };
        if old_len == new_len {
            return;
        }
        let new_arr = self.array(new_len, elem);
        let new_ptr = self.ptr_in(new_arr, space);
        {
            let g = &mut self.globals[gid as usize];
            g.ty = new_arr;
            g.ptr = new_ptr;
        }
        for inst in &mut self.insts {
            if let Op::Gep(ty, ptr, _) = &mut inst.op
                && *ptr == global
            {
                *ty = new_arr;
            }
        }
    }

    /// Provable power-of-2 byte alignment of an integer value `v`, capped at 16
    /// (returns one of `1, 2, 4, 8, 16`).
    pub(crate) fn known_align(&self, v: V, depth: u32) -> u32 {
        self.known_align_inner(v, depth, &mut Vec::new()).min(16)
    }

    /// A naturally aligned span of up to sixteen dwords cannot cross
    /// a 64 KiB directory page, even at the end of the address space.
    pub(crate) fn single_page(&self, lo: V, words: u8) -> bool {
        let bytes = 4 * u32::from(words);
        if let Some((32, address)) = self.int_k(lo) {
            return (address & 0xffff) + u64::from(bytes) <= 65536;
        }
        self.known_align_inner(lo, 12, &mut Vec::new()) >= bytes
    }

    fn known_align_inner(&self, v: V, depth: u32, visiting: &mut Vec<u32>) -> u32 {
        if let Some((_, k)) = self.int_k(v) {
            return if k == 0 {
                64
            } else {
                1u32 << k.trailing_zeros().min(6)
            };
        }
        if depth == 0 {
            return 1;
        }
        let V::Inst(idx) = v else {
            return 1;
        };
        let next = depth - 1;
        match &self.insts[idx as usize].op {
            Op::Bin(Bin::Shl, x, y) => match self.int_k(*y) {
                Some((_, s)) => {
                    let s = (s.min(6)) as u32;
                    let base = self.known_align_inner(*x, next, visiting);
                    (base << s).min(64)
                }
                None => self.known_align_inner(*x, next, visiting),
            },
            Op::Bin(Bin::And, x, y) => self
                .known_align_inner(*x, next, visiting)
                .max(self.known_align_inner(*y, next, visiting)),
            Op::Bin(Bin::Add | Bin::Sub | Bin::Or | Bin::Xor, x, y) => self
                .known_align_inner(*x, next, visiting)
                .min(self.known_align_inner(*y, next, visiting)),
            Op::Bin(Bin::Mul, x, y) => {
                let a = self.known_align_inner(*x, next, visiting);
                let b = self.known_align_inner(*y, next, visiting);
                a.saturating_mul(b).min(64)
            }
            Op::Select(_, x, y) => self
                .known_align_inner(*x, next, visiting)
                .min(self.known_align_inner(*y, next, visiting)),
            Op::Phi(inc) => {
                if inc.is_empty() || visiting.contains(&idx) {
                    return 1;
                }
                visiting.push(idx);
                let mut best = 64u32;
                for &(val, _) in inc {
                    best = best.min(self.known_align_inner(val, next, visiting));
                    if best <= 1 {
                        break;
                    }
                }
                visiting.pop();
                best
            }
            Op::Call(f, args)
                if self.funcs[*f as usize].name == "dx.op.binary.i32"
                    && args.len() == 3
                    && matches!(self.int_value(args[0]), Some(39 | 40)) =>
            {
                self.known_align_inner(args[1], next, visiting)
                    .min(self.known_align_inner(args[2], next, visiting))
            }
            _ => 1,
        }
    }

    /// Split the completed entry prologue only after all entry values have
    /// been emitted. The original atomic's users now see the reconverged phi.
    pub fn guard_wave_counter(&mut self, ptr: V, old: V, reserve: V) -> Result<(), &'static str> {
        let V::Inst(id) = old else {
            return Err("wave counter reservation is not an instruction");
        };
        let Some(entry) = self.blocks.first() else {
            return Err("module has no entry block");
        };
        let Some(init) = entry.body.iter().position(|&i| {
            matches!(self.insts[i as usize].op, Op::Store(p, _) if p == ptr)
        }) else {
            return Err("wave counter initialization missing from entry block");
        };
        let Some(rel_at) = entry.body[init + 1..].iter().position(|&i| i == id) else {
            return Err("wave counter reservation missing after initialization");
        };
        let at = init + 1 + rel_at;
        let body = &mut self.blocks[0].body;
        let mut rest = body.split_off(init);
        let tail = rest.split_off(at - init + 1);
        rest.pop();
        let store = rest.remove(0);
        let clear = self.new_block();
        let sync = self.new_block();
        let take = self.new_block();
        let join = self.new_block();
        let zero = self.i32(0);
        let ty = self.int(32);
        let ft = self.func_ty(ty, vec![ty]);
        self.ptr(ft);
        let f = self.function("dx.op.flattenedThreadIdInGroup.i32", ft, Some(Attr::ReadNone), false);
        let code = self.i32(96);
        let thread = self.call(0, f, vec![code]);
        let leader = self.cmp(0, pred::EQ, thread, zero);
        self.blocks[join].term = self.blocks[0].term.take();
        self.terminate(0, Term::CondBr(leader, clear, sync));
        self.blocks[clear].body.push(store);
        self.terminate(clear, Term::Br(sync));
        self.blocks[sync].body = rest;
        self.terminate(sync, Term::CondBr(reserve, take, join));
        let op = self.insts[id as usize].op.clone();
        let ticket = self.push(take, ty, op);
        self.terminate(take, Term::Br(join));
        for &next in successors(self.blocks[join].term).iter() {
            for &i in &self.blocks[next].phis {
                if let Op::Phi(edges) = &mut self.insts[i as usize].op {
                    for (_, from) in edges {
                        if *from == 0 {
                            *from = join;
                        }
                    }
                }
            }
        }
        self.insts[id as usize].op = Op::Phi(vec![(zero, sync), (ticket, take)]);
        self.blocks[join].phis.push(id);
        self.blocks[join].body = tail;
        Ok(())
    }

    pub fn new_block(&mut self) -> usize {
        self.blocks.push(Block::default());
        self.blocks.len() - 1
    }

    pub fn type_of(&self, v: V) -> Ty {
        match v {
            V::Global(i) => self.globals[i as usize].ptr,
            V::Const(i) => self.consts[i as usize].0,
            V::Inst(i) => self.insts[i as usize].ty,
            V::Func(i) => {
                let t = self.funcs[i as usize].ty;
                *self
                    .type_ids
                    .get(&TypeDef::Ptr(t, 0))
                    .map(|t| Ty(*t))
                    .as_ref()
                    .expect("function pointer type")
            }
        }
    }

    fn push(&mut self, block: usize, ty: Ty, op: Op) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst { ty, op });
        // Terminators are kept apart, so a block can still grow at its end.
        self.blocks[block].body.push(i);
        V::Inst(i)
    }

    pub fn bin(&mut self, block: usize, op: Bin, a: V, b: V) -> V {
        let ty = self.type_of(a);
        self.push(block, ty, Op::Bin(op, a, b))
    }
    pub fn cast(&mut self, block: usize, op: Cast, v: V, to: Ty) -> V {
        self.push(block, to, Op::Cast(op, v))
    }
    pub fn cmp(&mut self, block: usize, pred: u8, a: V, b: V) -> V {
        let t = self.int(1);
        self.push(block, t, Op::Cmp(pred, a, b))
    }
    pub fn select(&mut self, block: usize, c: V, t: V, f: V) -> V {
        let ty = self.type_of(t);
        self.push(block, ty, Op::Select(c, t, f))
    }
    pub fn extract(&mut self, block: usize, agg: V, index: u32) -> V {
        let ty = match &self.types[self.type_of(agg).0 as usize] {
            TypeDef::Struct(_, f) => f[index as usize],
            TypeDef::Array(_, t) => *t,
            t => panic!("extractvalue from {t:?}"),
        };
        self.push(block, ty, Op::Extract(agg, index))
    }
    pub fn call(&mut self, block: usize, f: V, args: Vec<V>) -> V {
        let V::Func(i) = f else {
            panic!("call of a non-function")
        };
        let TypeDef::Func(ret, _) = self.types[self.funcs[i as usize].ty.0 as usize] else {
            unreachable!()
        };
        self.push(block, ret, Op::Call(i, args))
    }
    /// A phi at the top of `block`; incoming values come with [`Module::set_phi`].
    pub fn phi(&mut self, block: usize, ty: Ty) -> V {
        let i = self.insts.len() as u32;
        self.insts.push(Inst {
            ty,
            op: Op::Phi(Vec::new()),
        });
        self.blocks[block].phis.push(i);
        V::Inst(i)
    }
    /// The address of element `index` of the array `ptr` points to.
    pub fn element(&mut self, block: usize, ptr: V, index: V) -> V {
        let TypeDef::Ptr(arr, space) = self.types[self.type_of(ptr).0 as usize] else {
            panic!("element of a non-pointer")
        };
        let TypeDef::Array(_, elem) = self.types[arr.0 as usize] else {
            panic!("element of a non-array")
        };
        let ty = self.ptr_in(elem, space);
        let zero = self.i32(0);
        self.push(block, ty, Op::Gep(arr, ptr, vec![zero, index]))
    }
    pub fn load(&mut self, block: usize, ptr: V) -> V {
        let TypeDef::Ptr(ty, _) = self.types[self.type_of(ptr).0 as usize] else {
            panic!("load from a non-pointer")
        };
        self.push(block, ty, Op::Load(ptr))
    }
    pub fn store(&mut self, block: usize, ptr: V, value: V) {
        let void = self.void();
        self.push(block, void, Op::Store(ptr, value));
    }
    pub fn atomic(&mut self, block: usize, op: Rmw, ptr: V, value: V) -> V {
        let ty = self.type_of(value);
        self.push(block, ty, Op::AtomicRmw(op, ptr, value))
    }
    /// The old value of a compare-exchange.
    pub fn cmpxchg(&mut self, block: usize, ptr: V, expected: V, new: V) -> V {
        let (i32t, i1) = (self.type_of(new), self.int(1));
        let pair = self.ty(TypeDef::Struct(None, vec![i32t, i1]));
        let r = self.push(block, pair, Op::CmpXchg(ptr, expected, new));
        self.extract(block, r, 0)
    }

    pub fn set_phi(&mut self, phi: V, incoming: Vec<(V, usize)>) {
        let V::Inst(i) = phi else { panic!() };
        self.insts[i as usize].op = Op::Phi(incoming);
    }
    pub fn terminate(&mut self, block: usize, t: Term) {
        self.blocks[block].term = Some(t);
    }

    /// How `block` ends, once it does.
    pub fn term(&self, block: usize) -> Option<Term> {
        self.blocks[block].term
    }

    pub fn md_str(&mut self, s: &str) -> Md {
        self.mds.push(MdDef::Str(s.into()));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_value(&mut self, v: V) -> Md {
        let ty = self.type_of(v);
        self.mds.push(MdDef::Value(ty, v));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn md_node(&mut self, ops: Vec<Option<Md>>) -> Md {
        self.mds.push(MdDef::Node(ops));
        Md(self.mds.len() as u32 - 1)
    }
    pub fn named_md(&mut self, name: &str, nodes: Vec<Md>) {
        self.named.push((name.into(), nodes));
    }

    /// The module as bitcode.
    /// Which instructions are written: every body instruction, the branch
    /// conditions, and whatever they read, transitively (a phi nothing reads
    /// is dropped). A worklist visits each instruction once, so a long chain
    /// of merges costs one pass, not one pass per merge.
    fn live(&self) -> Vec<bool> {
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for b in &self.blocks {
            for &i in &b.body {
                mark(&mut live, &mut work, V::Inst(i));
            }
            if let Some(Term::CondBr(c, ..)) = b.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        live
    }

    /// Gives every loop one latch ([`Self::split_shared_latches`],
    /// [`Self::unify_latches`]) and changes nothing else: no value is
    /// rerouted or left undefined. dxil-spirv's structurizer (vkd3d-proton
    /// v3.1-83 and later) converts programs with several returns and loops
    /// of several exits as they are, but never finishes on a header with two
    /// back edges. Its legacy structurizer, in older vkd3d-proton builds, got
    /// loops leaving both to a return and to the code after them wrong, and
    /// the NVIDIA Linux driver crashed compiling what it made of them; the
    /// module is not reshaped for those builds.
    pub fn single_latches(&mut self) {
        let analysis = self.analyze();
        let split = self.split_shared_latches(&analysis.0, &analysis.2);
        if split {
            let analysis = self.analyze();
            self.unify_latches(&analysis.0, &analysis.1, &analysis.2);
        } else {
            self.unify_latches(&analysis.0, &analysis.1, &analysis.2);
        }
    }

    /// A block that branches back to two loop headers (the inner loop's,
    /// and the outer's: "continue the outer loop" from inside the inner one)
    /// gets a latch block of its own for the outer loop, so each loop has
    /// one. dxil-spirv's structurizer never finished on a compute program
    /// with such a block. Returns whether any latch was split.
    fn split_shared_latches(&mut self, rpo: &[usize], idom: &[usize]) -> bool {
        let mut changed = false;
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        for &u in rpo {
            let Some(Term::CondBr(c, t, f)) = self.blocks[u].term else { continue };
            if t == f || !dominates(t, u) || !dominates(f, u) {
                continue;
            }
            // The outer header dominates the inner one.
            let outer_is_t = dominates(t, f);
            let outer = if outer_is_t { t } else { f };
            let latch = self.new_block();
            self.terminate(latch, Term::Br(outer));
            for p in self.blocks[outer].phis.clone() {
                if let Op::Phi(inc) = &mut self.insts[p as usize].op {
                    for x in inc.iter_mut().filter(|x| x.1 == u) {
                        x.1 = latch;
                    }
                }
            }
            self.blocks[u].term = Some(if outer_is_t {
                Term::CondBr(c, latch, f)
            } else {
                Term::CondBr(c, t, latch)
            });
            changed = true;
        }
        changed
    }

    /// A loop header reached by two or more back edges ("continue" from
    /// two places) gets one latch block they all go through, as DXC's loops
    /// have (LLVM's loop-simplify). dxil-spirv's structurizer never finished
    /// on compute programs with such a header (the title's
    /// irradiance cache shading).
    fn unify_latches(&mut self, rpo: &[usize], preds: &[Vec<usize>], idom: &[usize]) {
        let dominates = |a: usize, mut b: usize| loop {
            if a == b {
                return true;
            }
            if b == 0 || idom[b] == usize::MAX {
                return false;
            }
            b = idom[b];
        };
        for &h in rpo {
            let mut back: Vec<usize> = preds[h].iter().copied().filter(|&u| dominates(h, u)).collect();
            back.sort_unstable();
            back.dedup();
            if back.len() < 2 {
                continue;
            }
            let latch = self.new_block();
            self.terminate(latch, Term::Br(h));
            for p in self.blocks[h].phis.clone() {
                let ty = self.insts[p as usize].ty;
                let Op::Phi(incoming) = self.insts[p as usize].op.clone() else { continue };
                let (round, mut kept): (Vec<_>, Vec<_>) = incoming.into_iter().partition(|x| back.contains(&x.1));
                let Some(&(first, _)) = round.first() else { continue };
                let v = if round.iter().all(|x| x.0 == first) {
                    first
                } else {
                    let q = self.phi(latch, ty);
                    self.set_phi(q, round);
                    q
                };
                kept.push((v, latch));
                self.set_phi(V::Inst(p), kept);
            }
            let to = |b: usize| if b == h { latch } else { b };
            for &u in &back {
                self.blocks[u].term = match self.blocks[u].term {
                    Some(Term::Br(t)) => Some(Term::Br(to(t))),
                    Some(Term::CondBr(c, t, f)) => Some(Term::CondBr(c, to(t), to(f))),
                    other => other,
                };
            }
        }
    }

    /// Reverse postorder from the entry, predecessors, immediate dominators
    /// (Cooper, Harvey and Kennedy; `usize::MAX` for unreachable blocks).
    fn analyze(&self) -> (Vec<usize>, Vec<Vec<usize>>, Vec<usize>) {
        let n = self.blocks.len();
        let succs = |b: usize| successors(self.blocks[b].term);
        let mut seen = vec![false; n];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let rpo = post;
        let mut order = vec![usize::MAX; n];
        for (i, &b) in rpo.iter().enumerate() {
            order[b] = i;
        }
        let mut preds = vec![Vec::new(); n];
        for &b in &rpo {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in rpo.iter().skip(1) {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    new = if new == usize::MAX {
                        p
                    } else {
                        let (mut x, mut y) = (p, new);
                        while x != y {
                            while order[x] > order[y] {
                                x = idom[x];
                            }
                            while order[y] > order[x] {
                                y = idom[y];
                            }
                        }
                        x
                    };
                }
                if new != idom[b] {
                    idom[b] = new;
                    changed = true;
                }
            }
        }
        (rpo, preds, idom)
    }

    /// Waves of 32 (`Shader::try_fold_mesh_wave32`, upstream `#5449`): folds a
    /// `32 * passes`-thread mesh shader (`passes in 2..=4`) into a single 32-lane
    /// warp (`[32, 1, 1]`) executing `passes` iterations (`flat = lane + iter * 32`),
    /// hoisting `setMeshOutputCounts`, `lane`, and loop-invariant pure setup/handles
    /// out of the loop into block `0`.
    pub(crate) fn fold_mesh_wave32(&mut self, passes: u32, i32t: Ty) -> bool {
        use std::collections::HashSet;

        if !(2..=4).contains(&passes) || self.blocks.is_empty() {
            return false;
        }
        // Zero LDS / uninitialized globals.
        if self.globals.iter().any(|g| g.init.is_none()) {
            return false;
        }
        if !self.blocks[0].phis.is_empty() {
            return false;
        }
        let old_n = self.blocks.len();
        let reached = self.reached();
        // Entry block 0 must have no predecessors.
        for b in (0..old_n).filter(|&b| reached[b]) {
            if successors(self.blocks[b].term).contains(&0) {
                return false;
            }
        }

        let effects = self.effects();
        let mut counts_inst: Option<u32> = None;
        let mut tid_insts: HashSet<u32> = HashSet::new();
        let mut ret_blocks: Vec<usize> = Vec::new();
        let mut rfl_blocks: Vec<usize> = Vec::new();

        for b in (0..old_n).filter(|&b| reached[b]) {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                ret_blocks.push(b);
            }
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                match &self.insts[i as usize].op {
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => return false,
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        let short = name.strip_prefix("dx.op.").unwrap_or(name);
                        let code = args.first().and_then(|&a| self.int_value(a));
                        // Disallow barriers, UAV stores/atomics, discard.
                        if code == Some(80)
                            || short == "barrier"
                            || short == "discard"
                            || short.starts_with("bufferStore")
                            || short.starts_with("rawBufferStore")
                            || short.starts_with("textureStore")
                            || short.starts_with("atomic")
                        {
                            return false;
                        }
                        // Disallow all quad ops and any wave op other than waveReadLaneFirst (118).
                        if short.starts_with("quad")
                            || (short.starts_with("wave") && code != Some(118))
                        {
                            return false;
                        }
                        if code == Some(118) && rfl_blocks.last() != Some(&b) {
                            rfl_blocks.push(b);
                        }
                        // Strict Effect::Writes whitelist: only standard mesh output intrinsics
                        // (setMeshOutputCounts, emitIndices, storeVertexOutput*, storePrimitiveOutput*)
                        // and internal `__amer.meshCountsHint` are permitted; rejects allocateRayQuery (178),
                        // rayQuery_* (179/180/182), UAV stores/atomics, barriers, discard, or any other stateful intrinsic.
                        if self.class(&effects, i) == opt::Effect::Writes {
                            let allowed_mesh_write = code == Some(168)
                                || code == Some(169)
                                || short.starts_with("storeVertexOutput")
                                || short.starts_with("storePrimitiveOutput")
                                || name == "__amer.meshCountsHint";
                            if !allowed_mesh_write {
                                return false;
                            }
                        }
                        // Disallow threadId (93) and non-x threadIdInGroup (95).
                        if code == Some(93) {
                            return false;
                        }
                        if code == Some(95) {
                            let comp = args.get(1).and_then(|&a| self.int_value(a));
                            if comp != Some(0) {
                                return false;
                            }
                            tid_insts.insert(i);
                        } else if code == Some(96) {
                            tid_insts.insert(i);
                        } else if code == Some(168) {
                            // setMeshOutputCounts must appear once in entry block 0 with constant counts.
                            if b != 0 || counts_inst.is_some() {
                                return false;
                            }
                            let v_const = args.get(1).is_some_and(|a| matches!(a, V::Const(_)));
                            let p_const = args.get(2).is_some_and(|a| matches!(a, V::Const(_)));
                            if !v_const || !p_const {
                                return false;
                            }
                            counts_inst = Some(i);
                        }
                    }
                    _ => {}
                }
            }
        }

        let Some(counts_inst) = counts_inst else {
            return false;
        };
        if ret_blocks.is_empty() || tid_insts.is_empty() {
            return false;
        }
        // When `ret_blocks.len() > 1` and the shader uses `waveReadLaneFirst` (118),
        // folding `[128,1,1] -> [32,1,1]` is 100% bit-exact if and only if every
        // `waveReadLaneFirst` block:
        //   (a) strictly dominates every `Ret` block (no lane can ever exit early
        //       before every `waveReadLaneFirst` has executed), and
        //   (b) lies outside any loop (cannot re-execute after a divergent exit).
        // This unlocks the ~231 GTA VI forest foliage `.Ms` shaders (e.g. `adc5c689`,
        // `89a62261`) whose second `Ret` is merely a downstream loop-limit escape.
        if !rfl_blocks.is_empty() && ret_blocks.len() > 1 {
            let mut vis = vec![false; old_n];
            let mut stack = Vec::new();
            for &w in &rfl_blocks {
                // (a) `w` must dominate every `Ret` block: none of `ret_blocks` may be
                // reachable from entry `0` when `w` is removed.
                vis.fill(false);
                stack.clear();
                if w != 0 {
                    vis[0] = true;
                    stack.push(0usize);
                    while let Some(u) = stack.pop() {
                        for &s in successors(self.blocks[u].term).iter() {
                            if s != w && !vis[s] {
                                vis[s] = true;
                                stack.push(s);
                            }
                        }
                    }
                    if ret_blocks.iter().any(|&r| vis[r]) {
                        return false;
                    }
                }
                // (b) `w` must not lie inside any cycle/loop.
                vis.fill(false);
                stack.clear();
                for &s in successors(self.blocks[w].term).iter() {
                    if s == w {
                        return false;
                    }
                    if !vis[s] {
                        vis[s] = true;
                        stack.push(s);
                    }
                }
                while let Some(u) = stack.pop() {
                    for &s in successors(self.blocks[u].term).iter() {
                        if s == w {
                            return false;
                        }
                        if !vis[s] {
                            vis[s] = true;
                            stack.push(s);
                        }
                    }
                }
            }
        }

        // --- OVAT 2B-2: Detect optional zero-LDS `__amer.meshCountsHint(v, p)` for
        //     single-warp `[32,1,1]` dynamic `SetMeshOutputCounts` + dynamic loop bound. ---
        let mut hint_site: Option<(usize, u32, V, V)> = None;
        let mut hint_multi = false;
        if let Some(hint_fn) = self.find_func("__amer.meshCountsHint") {
            for b in (0..old_n).filter(|&b| reached[b]) {
                for &id in &self.blocks[b].body {
                    if let Op::Call(f, ref args) = self.insts[id as usize].op
                        && f == hint_fn
                        && args.len() == 2
                    {
                        if hint_site.is_some() {
                            hint_multi = true;
                        } else {
                            hint_site = Some((b, id, args[0], args[1]));
                        }
                    }
                }
            }
        }
        // Always strip `__amer.meshCountsHint` from the body so it never lingers.
        if let Some(hint_fn) = self.find_func("__amer.meshCountsHint") {
            for b in 0..old_n {
                self.blocks[b].body.retain(|&id| {
                    !matches!(self.insts[id as usize].op, Op::Call(f, _) if f == hint_fn)
                });
            }
        }

        // Attempt to build a sound acyclic lane-0 preamble plan from `hint_site`.
        struct DynMeshPlan {
            v_hint: V,
            p_hint: V,
            alloc_cond: Option<(V, bool)>,
            /// Acyclic blocks reachable from `0` up to and including `phi_root` in topo order.
            anc_topo: Vec<usize>,
            phi_root: usize,
            /// Cloned instruction IDs inside `anc_set` (excluding `tid_insts` and `rfl`).
            need_vals: HashSet<u32>,
            /// Pure/read-only tail instructions outside `anc_set`, in topological order.
            tail_topo: Vec<u32>,
            /// Transparent `waveReadLaneFirst(x)` -> `x` redirections for lane-0 evaluation.
            rfl_unwrap: HashMap<u32, V>,
        }

        let dyn_plan: Option<DynMeshPlan> = if !hint_multi
            && let Some((hb, _hid, v_hint, p_hint)) = hint_site
        {
            let post_dom_0 = |target: usize| -> bool {
                if target == 0 {
                    return true;
                }
                let mut vis = vec![false; old_n];
                let mut st = vec![0usize];
                vis[0] = true;
                while let Some(u) = st.pop() {
                    if matches!(self.blocks[u].term, Some(Term::Ret)) {
                        return false;
                    }
                    for &s in successors(self.blocks[u].term).iter() {
                        if s != target && s < old_n && !vis[s] {
                            vis[s] = true;
                            st.push(s);
                        }
                    }
                }
                true
            };
            // Determine `alloc_cond`: either `hb` post-dominates `0`, or `hb` has a unique
            // reachable predecessor `p` that post-dominates `0` and branches to `hb`.
            let alloc_cond_res: Option<Option<(V, bool)>> = if post_dom_0(hb) {
                Some(None)
            } else {
                let mut preds: Vec<usize> = Vec::new();
                for u in (0..old_n).filter(|&u| reached[u]) {
                    if successors(self.blocks[u].term).contains(&hb) {
                        preds.push(u);
                    }
                }
                if preds.len() == 1
                    && post_dom_0(preds[0])
                    && let Some(Term::CondBr(c_p, t_p, f_p)) = self.blocks[preds[0]].term
                    && t_p != f_p
                    && (t_p == hb || f_p == hb)
                {
                    Some(Some((c_p, f_p == hb)))
                } else {
                    None
                }
            };

            if let Some(alloc_cond) = alloc_cond_res {
                let mut def_blk = vec![usize::MAX; self.insts.len()];
                let mut is_phi = vec![false; self.insts.len()];
                for b in (0..old_n).filter(|&b| reached[b]) {
                    for &p in &self.blocks[b].phis {
                        def_blk[p as usize] = b;
                        is_phi[p as usize] = true;
                    }
                    for &id in &self.blocks[b].body {
                        def_blk[id as usize] = b;
                    }
                }

                let mut need_vals: HashSet<u32> = HashSet::new();
                let mut phi_blks: HashSet<usize> = HashSet::new();
                let mut rfl_unwrap: HashMap<u32, V> = HashMap::new();
                let mut slice_ok = true;

                let close_slice = |seeds: &[V],
                                   need_vals: &mut HashSet<u32>,
                                   phi_blks: &mut HashSet<usize>,
                                   rfl_unwrap: &mut HashMap<u32, V>|
                 -> bool {
                    let mut work: Vec<V> = seeds.to_vec();
                    while let Some(v) = work.pop() {
                        let V::Inst(id) = v else { continue };
                        if tid_insts.contains(&id) || need_vals.contains(&id) || rfl_unwrap.contains_key(&id) {
                            continue;
                        }
                        if def_blk.get(id as usize).copied().unwrap_or(usize::MAX) >= old_n {
                            return false;
                        }
                        match &self.insts[id as usize].op {
                            Op::Call(f, args) => {
                                let name = self.funcs[*f as usize].name.as_str();
                                let short = name.strip_prefix("dx.op.").unwrap_or(name);
                                let code = args.first().and_then(|&a| self.int_value(a));
                                if short.starts_with("waveReadLaneFirst.")
                                    && code == Some(118)
                                    && let Some(&arg) = args.get(1)
                                {
                                    rfl_unwrap.insert(id, arg);
                                    work.push(arg);
                                    continue;
                                }
                                let allowed = short.starts_with("cbufferLoadLegacy.")
                                    || short.starts_with("rawBufferLoad.")
                                    || short.starts_with("bufferLoad.")
                                    || short.starts_with("createHandle")
                                    || short == "annotateHandle"
                                    || short.starts_with("unary.")
                                    || short.starts_with("unaryBits.")
                                    || short.starts_with("binary.")
                                    || short.starts_with("binaryWithTwoOuts.")
                                    || short.starts_with("tertiary.")
                                    || short.starts_with("groupId.");
                                if !allowed {
                                    return false;
                                }
                                need_vals.insert(id);
                                for &a in args {
                                    work.push(a);
                                }
                            }
                            Op::Bin(_, a, b) | Op::Cmp(_, a, b) => {
                                need_vals.insert(id);
                                work.push(*a);
                                work.push(*b);
                            }
                            Op::Cast(_, a) | Op::Extract(a, _) => {
                                need_vals.insert(id);
                                work.push(*a);
                            }
                            Op::Select(c, t, f) => {
                                need_vals.insert(id);
                                work.push(*c);
                                work.push(*t);
                                work.push(*f);
                            }
                            Op::Phi(inc) => {
                                need_vals.insert(id);
                                phi_blks.insert(def_blk[id as usize]);
                                for &(iv, from) in inc {
                                    if from < old_n && reached[from] {
                                        work.push(iv);
                                    }
                                }
                            }
                            _ => return false,
                        }
                        if need_vals.len() > 350 {
                            return false;
                        }
                    }
                    true
                };

                let mut seeds = vec![v_hint, p_hint];
                if let Some((c, _)) = alloc_cond {
                    seeds.push(c);
                }
                slice_ok &= close_slice(&seeds, &mut need_vals, &mut phi_blks, &mut rfl_unwrap);

                // Compute RPO order from `0` so we can pick the tightest post-dominating `phi_root`.
                let mut rpo = Vec::with_capacity(old_n);
                {
                    let mut vis = vec![false; old_n];
                    let mut st: Vec<(usize, usize)> = vec![(0, 0)];
                    vis[0] = true;
                    while let Some(top) = st.last_mut() {
                        let (u, k) = *top;
                        let ss = successors(self.blocks[u].term);
                        if k < ss.len() {
                            top.1 += 1;
                            let nxt = ss[k];
                            if nxt < old_n && !vis[nxt] {
                                vis[nxt] = true;
                                st.push((nxt, 0));
                            }
                        } else {
                            rpo.push(u);
                            st.pop();
                        }
                    }
                    rpo.reverse();
                }
                let mut rpo_idx = vec![usize::MAX; old_n];
                for (i, &b) in rpo.iter().enumerate() {
                    rpo_idx[b] = i;
                }

                // Expand `anc_set` to cover all `phi_blks` and branch conditions inside `anc_set`.
                let mut chosen_root = 0usize;
                let mut anc_set: HashSet<usize> = HashSet::new();
                let mut anc_topo: Vec<usize> = Vec::new();
                if slice_ok {
                    for _round in 0..4 {
                        if phi_blks.is_empty() {
                            chosen_root = 0;
                            anc_set.clear();
                            anc_set.insert(0);
                            anc_topo.clear();
                            anc_topo.push(0);
                            break;
                        }
                        let max_phi_rpo = phi_blks
                            .iter()
                            .map(|&b| rpo_idx[b])
                            .max()
                            .unwrap_or(usize::MAX);
                        if max_phi_rpo == usize::MAX {
                            slice_ok = false;
                            break;
                        }
                        let Some(&root) = rpo[max_phi_rpo..].iter().find(|&&b| post_dom_0(b)) else {
                            slice_ok = false;
                            break;
                        };
                        chosen_root = root;
                        // Collect all blocks reachable from `0` stopping at `root`.
                        anc_set.clear();
                        let mut st = vec![0usize];
                        anc_set.insert(0);
                        while let Some(u) = st.pop() {
                            if u == root {
                                continue;
                            }
                            for &s in successors(self.blocks[u].term).iter() {
                                if s < old_n && anc_set.insert(s) {
                                    st.push(s);
                                }
                            }
                        }
                        if anc_set.len() > 40 || !phi_blks.iter().all(|pb| anc_set.contains(pb)) {
                            slice_ok = false;
                            break;
                        }
                        // Verify `anc_set` is acyclic (stopping at `root`) and compute topo order.
                        let mut color = vec![0u8; old_n];
                        anc_topo.clear();
                        let mut has_cycle = false;
                        fn dfs_anc(
                            m: &Module,
                            u: usize,
                            root: usize,
                            anc: &HashSet<usize>,
                            color: &mut [u8],
                            out: &mut Vec<usize>,
                            has_cycle: &mut bool,
                        ) {
                            color[u] = 1;
                            if u != root {
                                for &s in successors(m.blocks[u].term).iter() {
                                    if !anc.contains(&s) {
                                        continue;
                                    }
                                    if color[s] == 1 {
                                        *has_cycle = true;
                                        return;
                                    }
                                    if color[s] == 0 {
                                        dfs_anc(m, s, root, anc, color, out, has_cycle);
                                        if *has_cycle {
                                            return;
                                        }
                                    }
                                }
                            }
                            color[u] = 2;
                            out.push(u);
                        }
                        dfs_anc(self, 0, root, &anc_set, &mut color, &mut anc_topo, &mut has_cycle);
                        if has_cycle {
                            slice_ok = false;
                            break;
                        }
                        anc_topo.reverse();

                        // Close branch conditions of all `u != root` in `anc_set`.
                        let prev_phis = phi_blks.len();
                        let mut br_seeds = Vec::new();
                        for &u in &anc_topo {
                            if u != root
                                && let Some(Term::CondBr(c, _, _)) = self.blocks[u].term
                            {
                                br_seeds.push(c);
                            }
                        }
                        if !close_slice(&br_seeds, &mut need_vals, &mut phi_blks, &mut rfl_unwrap) {
                            slice_ok = false;
                            break;
                        }
                        if phi_blks.len() == prev_phis && phi_blks.iter().all(|pb| anc_set.contains(pb)) {
                            break;
                        }
                    }
                }

                // Topologically order tail `need_vals` defined outside `anc_set`.
                let mut tail_topo: Vec<u32> = Vec::new();
                if slice_ok {
                    let mut tail_state: HashMap<u32, u8> = HashMap::new();
                    let mut tail_ids: Vec<u32> = need_vals
                        .iter()
                        .copied()
                        .filter(|&id| !anc_set.contains(&def_blk[id as usize]))
                        .collect();
                    tail_ids.sort_unstable();
                    for &id in &tail_ids {
                        if is_phi[id as usize] {
                            slice_ok = false;
                            break;
                        }
                    }
                    if slice_ok {
                        fn visit_tail(
                            m: &Module,
                            id: u32,
                            anc_set: &HashSet<usize>,
                            def_blk: &[usize],
                            tid_insts: &HashSet<u32>,
                            rfl_unwrap: &HashMap<u32, V>,
                            state: &mut HashMap<u32, u8>,
                            out: &mut Vec<u32>,
                        ) -> bool {
                            if tid_insts.contains(&id) {
                                return true;
                            }
                            if let Some(&inner) = rfl_unwrap.get(&id) {
                                if let V::Inst(i) = inner {
                                    return visit_tail(m, i, anc_set, def_blk, tid_insts, rfl_unwrap, state, out);
                                }
                                return true;
                            }
                            if anc_set.contains(&def_blk[id as usize]) {
                                return true;
                            }
                            match state.get(&id).copied() {
                                Some(2) => return true,
                                Some(1) => return false,
                                _ => {}
                            }
                            state.insert(id, 1);
                            let mut deps = Vec::new();
                            for_each_operand(&m.insts[id as usize].op, |v| {
                                if let V::Inst(d) = v {
                                    deps.push(d);
                                }
                            });
                            for d in deps {
                                if !visit_tail(m, d, anc_set, def_blk, tid_insts, rfl_unwrap, state, out) {
                                    return false;
                                }
                            }
                            state.insert(id, 2);
                            out.push(id);
                            true
                        }
                        for &id in &tail_ids {
                            if !visit_tail(
                                self,
                                id,
                                &anc_set,
                                &def_blk,
                                &tid_insts,
                                &rfl_unwrap,
                                &mut tail_state,
                                &mut tail_topo,
                            ) {
                                slice_ok = false;
                                break;
                            }
                        }
                    }
                }

                if slice_ok {
                    Some(DynMeshPlan {
                        v_hint,
                        p_hint,
                        alloc_cond,
                        anc_topo,
                        phi_root: chosen_root,
                        need_vals,
                        tail_topo,
                        rfl_unwrap,
                    })
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        // --- All preconditions verified. Perform exact SSA/CFG transform. ---
        let old_body = std::mem::take(&mut self.blocks[0].body);
        let old_term = self.blocks[0].term.take();
        let old_entry = self.new_block();

        for b in (1..old_n).filter(|&b| reached[b]) {
            for &pid in &self.blocks[b].phis {
                if let Op::Phi(inc) = &mut self.insts[pid as usize].op {
                    for (_, from) in inc.iter_mut() {
                        if *from == 0 {
                            *from = old_entry;
                        }
                    }
                }
            }
        }

        let zero = self.i32(0);
        let fty = self.func_ty(i32t, vec![i32t]);
        self.ptr(fty);
        let flat_fn = self.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            fty,
            Some(Attr::ReadNone),
            false,
        );
        let op96 = self.i32(96);

        let (preheader_blk, dyn_bounds, reusable, reusable_new_ids): (
            usize,
            Option<(V, V, V, usize)>,
            HashMap<u32, V>,
            HashSet<u32>,
        ) = if let Some(plan) = dyn_plan {
            // Clone the tiny acyclic preamble DAG into block 0 .. `preamble_exit` with `tid -> 0`.
            let mut clone_blk: HashMap<usize, usize> = HashMap::with_capacity(plan.anc_topo.len());
            clone_blk.insert(0, 0);
            for &u in &plan.anc_topo {
                if u != 0 {
                    clone_blk.insert(u, self.new_block());
                }
            }
            let mut val_map: HashMap<u32, V> = HashMap::with_capacity(plan.need_vals.len());
            let resolve_v = |v: V, val_map: &HashMap<u32, V>| -> V {
                let mut cur = v;
                for _ in 0..8 {
                    let V::Inst(id) = cur else { return cur };
                    if tid_insts.contains(&id) {
                        return zero;
                    }
                    if let Some(&inner) = plan.rfl_unwrap.get(&id) {
                        cur = inner;
                        continue;
                    }
                    if let Some(&mapped) = val_map.get(&id) {
                        return mapped;
                    }
                    return cur;
                }
                cur
            };

            let clone_inst_at = |m: &mut Module, dst_blk: usize, orig_id: u32, val_map: &mut HashMap<u32, V>| {
                let ty = m.insts[orig_id as usize].ty;
                let mut op = m.insts[orig_id as usize].op.clone();
                map_operands(&mut op, |v| {
                    let mut cur = *v;
                    for _ in 0..8 {
                        let V::Inst(id) = cur else { break };
                        if tid_insts.contains(&id) {
                            cur = zero;
                            break;
                        }
                        if let Some(&inner) = plan.rfl_unwrap.get(&id) {
                            cur = inner;
                            continue;
                        }
                        if let Some(&mapped) = val_map.get(&id) {
                            cur = mapped;
                        }
                        break;
                    }
                    *v = cur;
                });
                let new_id = m.insts.len() as u32;
                m.insts.push(Inst { ty, op });
                m.blocks[dst_blk].body.push(new_id);
                val_map.insert(orig_id, V::Inst(new_id));
            };

            // Pre-create PHI placeholders in all cloned `anc_topo` blocks (`u != 0`).
            let mut cloned_phis: Vec<(u32, u32)> = Vec::new();
            for &u in &plan.anc_topo {
                if u == 0 {
                    continue;
                }
                let dst = clone_blk[&u];
                let phi_list: Vec<u32> = self.blocks[u]
                    .phis
                    .iter()
                    .copied()
                    .filter(|id| plan.need_vals.contains(id))
                    .collect();
                for orig_p in phi_list {
                    let ty = self.insts[orig_p as usize].ty;
                    let new_p = self.phi(dst, ty);
                    let V::Inst(new_pid) = new_p else { unreachable!() };
                    val_map.insert(orig_p, new_p);
                    cloned_phis.push((orig_p, new_pid));
                }
            }
            // Clone body instructions and terminators in topological order of `anc_topo`.
            for &u in &plan.anc_topo {
                let dst = clone_blk[&u];
                let body_list: Vec<u32> = if u == 0 {
                    old_body
                        .iter()
                        .copied()
                        .filter(|id| plan.need_vals.contains(id))
                        .collect()
                } else {
                    self.blocks[u]
                        .body
                        .iter()
                        .copied()
                        .filter(|id| plan.need_vals.contains(id))
                        .collect()
                };
                for orig_id in body_list {
                    clone_inst_at(self, dst, orig_id, &mut val_map);
                }
                if u != plan.phi_root {
                    let orig_term = if u == 0 { old_term } else { self.blocks[u].term };
                    match orig_term {
                        Some(Term::Br(t)) => {
                            let dt = clone_blk[&t];
                            self.terminate(dst, Term::Br(dt));
                        }
                        Some(Term::CondBr(c, t, f)) => {
                            let rc = resolve_v(c, &val_map);
                            let dt = clone_blk[&t];
                            let df = clone_blk[&f];
                            self.terminate(dst, Term::CondBr(rc, dt, df));
                        }
                        _ => unreachable!("anc_topo non-root must branch inside anc_set"),
                    }
                }
            }
            // Populate cloned PHI incoming edges now that all `anc_topo` values exist.
            for &(orig_p, new_pid) in &cloned_phis {
                let orig_inc = match &self.insts[orig_p as usize].op {
                    Op::Phi(inc) => inc.clone(),
                    _ => unreachable!(),
                };
                let mut new_inc = Vec::with_capacity(orig_inc.len());
                for (v, from) in orig_inc {
                    if let Some(&cf) = clone_blk.get(&from) {
                        new_inc.push((resolve_v(v, &val_map), cf));
                    }
                }
                self.set_phi(V::Inst(new_pid), new_inc);
            }

            let preamble_exit = clone_blk[&plan.phi_root];
            for orig_id in &plan.tail_topo {
                clone_inst_at(self, preamble_exit, *orig_id, &mut val_map);
            }

            // Exp 6G (OVAT 6): Zero-Duplication Mesh Preamble Reuse.
            // Compute exact tid-dependence across `plan.need_vals` + `plan.rfl_unwrap` + `anc_topo`
            // branch conditions. Any cloned value in block 0 (unconditional) or `preamble_exit`
            // (when no `anc_topo` branch depends on tid) that is 100% tid-independent strictly
            // dominates `preheader_blk` and the entire 4-pass loop and is bit-identical across
            // all 128 lanes -> reuse it directly instead of re-executing 2x..5x per meshlet!
            let mut tid_dep: HashSet<u32> = tid_insts.clone();
            let mut changed_td = true;
            while changed_td {
                changed_td = false;
                for (&rfl_id, &inner) in &plan.rfl_unwrap {
                    if !tid_dep.contains(&rfl_id)
                        && let V::Inst(d) = inner
                        && tid_dep.contains(&d)
                    {
                        tid_dep.insert(rfl_id);
                        changed_td = true;
                    }
                }
                for &id in &plan.need_vals {
                    if tid_dep.contains(&id) {
                        continue;
                    }
                    let mut dep_hit = false;
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(d) = v && tid_dep.contains(&d) {
                            dep_hit = true;
                        }
                    });
                    if dep_hit {
                        tid_dep.insert(id);
                        changed_td = true;
                    }
                }
            }
            let any_anc_branch_tid_dep = plan.anc_topo.iter().any(|&u| {
                if u == plan.phi_root {
                    return false;
                }
                let orig_term = if u == 0 { old_term } else { self.blocks[u].term };
                matches!(orig_term, Some(Term::CondBr(V::Inst(c), _, _)) if tid_dep.contains(&c))
            });

            // Opportunistically clone any additional tid-free PHI in `plan.phi_root` whose
            // incoming values are already constants or mapped in `val_map` (zero extra loads;
            // allows eliminating the entire duplicate indirect-meshlet diamond inside the loop!).
            let mut extra_root_phis: Vec<u32> = Vec::new();
            if !any_anc_branch_tid_dep && plan.phi_root != 0 {
                let root_phis: Vec<u32> = self.blocks[plan.phi_root].phis.clone();
                for orig_p in root_phis {
                    if val_map.contains_key(&orig_p) || tid_dep.contains(&orig_p) {
                        continue;
                    }
                    let Op::Phi(ref inc) = self.insts[orig_p as usize].op else { continue };
                    let all_ready = !inc.is_empty()
                        && inc.iter().all(|&(v, from)| {
                            clone_blk.contains_key(&from)
                                && match v {
                                    V::Inst(d) => !tid_dep.contains(&d) && val_map.contains_key(&d),
                                    _ => true,
                                }
                        });
                    if all_ready {
                        let inc_cloned = inc.clone();
                        let ty = self.insts[orig_p as usize].ty;
                        let new_p = self.phi(preamble_exit, ty);
                        let new_inc: Vec<(V, usize)> = inc_cloned
                            .into_iter()
                            .map(|(v, from)| (resolve_v(v, &val_map), clone_blk[&from]))
                            .collect();
                        self.set_phi(new_p, new_inc);
                        val_map.insert(orig_p, new_p);
                        extra_root_phis.push(orig_p);
                    }
                }
            }

            let mut reusable: HashMap<u32, V> = HashMap::new();
            let mut reusable_new_ids: HashSet<u32> = HashSet::new();
            let mut record_reuse = |orig_id: u32, val_map: &HashMap<u32, V>| {
                if orig_id == counts_inst
                    || tid_insts.contains(&orig_id)
                    || tid_dep.contains(&orig_id)
                    || plan.rfl_unwrap.contains_key(&orig_id)
                {
                    return;
                }
                if let Some(&mapped) = val_map.get(&orig_id) {
                    reusable.insert(orig_id, mapped);
                    if let V::Inst(nid) = mapped {
                        reusable_new_ids.insert(nid);
                    }
                }
            };
            // Block 0 clones strictly dominate everything unconditionally.
            for &orig_id in &old_body {
                if plan.need_vals.contains(&orig_id) {
                    record_reuse(orig_id, &val_map);
                }
            }
            // `phi_root` PHIs/body and `tail_topo` clones dominate everything when anc branches are tid-free.
            if !any_anc_branch_tid_dep {
                for &(orig_p, _) in &cloned_phis {
                    if self.blocks[plan.phi_root].phis.contains(&orig_p) {
                        let all_preds_in_anc = match &self.insts[orig_p as usize].op {
                            Op::Phi(inc) => inc.iter().all(|(_, from)| clone_blk.contains_key(from)),
                            _ => false,
                        };
                        if all_preds_in_anc {
                            record_reuse(orig_p, &val_map);
                        }
                    }
                }
                for orig_p in extra_root_phis {
                    record_reuse(orig_p, &val_map);
                }
                if plan.phi_root != 0 {
                    let root_body: Vec<u32> = self.blocks[plan.phi_root].body.clone();
                    for orig_id in root_body {
                        if plan.need_vals.contains(&orig_id) {
                            record_reuse(orig_id, &val_map);
                        }
                    }
                }
                for &orig_id in &plan.tail_topo {
                    record_reuse(orig_id, &val_map);
                }
            }

            let v_raw = resolve_v(plan.v_hint, &val_map);
            let p_raw = resolve_v(plan.p_hint, &val_map);
            let (v_dyn, p_dyn) = if let Some((c_p, neg)) = plan.alloc_cond {
                let mut c_t0 = resolve_v(c_p, &val_map);
                if neg {
                    let k_true = self.bool(true);
                    c_t0 = self.bin(preamble_exit, Bin::Xor, c_t0, k_true);
                }
                let vd = self.select(preamble_exit, c_t0, v_raw, zero);
                let pd = self.select(preamble_exit, c_t0, p_raw, zero);
                (vd, pd)
            } else {
                (v_raw, p_raw)
            };

            // Emit single dynamic `SetMeshOutputCounts(v_dyn, p_dyn)` OUTSIDE the loop.
            let counts_fn = match self.insts[counts_inst as usize].op {
                Op::Call(f, _) => V::Func(f),
                _ => unreachable!(),
            };
            let op168 = self.i32(168);
            self.call(preamble_exit, counts_fn, vec![op168, v_dyn, p_dyn]);

            // Compute `max_cnt = umax(v_dyn, p_dyn)`, `dyn_passes = umin((max_cnt + 31) >> 5, passes)`.
            let bin_i32_fn = if let Some(fid) = self.find_func("dx.op.binary.i32") {
                V::Func(fid)
            } else {
                let bty = self.func_ty(i32t, vec![i32t, i32t, i32t]);
                self.ptr(bty);
                self.function("dx.op.binary.i32", bty, Some(Attr::ReadNone), false)
            };
            let op39 = self.i32(39);
            let op40 = self.i32(40);
            let max_cnt = self.call(preamble_exit, bin_i32_fn, vec![op39, v_dyn, p_dyn]);
            let k31 = self.i32(31);
            let k5 = self.i32(5);
            let k_passes = self.i32(passes);
            let plus31 = self.bin(preamble_exit, Bin::Add, max_cnt, k31);
            let raw_passes = self.bin(preamble_exit, Bin::LShr, plus31, k5);
            let dyn_passes = self.call(preamble_exit, bin_i32_fn, vec![op40, raw_passes, k_passes]);

            let loop_preheader = self.new_block();
            (loop_preheader, Some((v_dyn, p_dyn, dyn_passes, preamble_exit)), reusable, reusable_new_ids)
        } else {
            self.blocks[0].body.push(counts_inst);
            (0usize, None, HashMap::new(), HashSet::new())
        };

        // Rewrite all uses of reused preamble SSA values in `old_body`, `old_term`,
        // and reachable blocks `1..old_n`, then drop the duplicated originals.
        let mut old_body = old_body;
        let mut old_term = old_term;
        if !reusable.is_empty() {
            let remap_v = |v: &mut V| {
                if let V::Inst(orig) = *v
                    && let Some(&mapped) = reusable.get(&orig)
                {
                    *v = mapped;
                }
            };
            old_body.retain(|id| !reusable.contains_key(id));
            for &id in &old_body {
                map_operands(&mut self.insts[id as usize].op, remap_v);
            }
            if let Some(Term::CondBr(ref mut c, _, _)) = old_term {
                remap_v(c);
            }
            for b in (1..old_n).filter(|&b| reached[b]) {
                self.blocks[b].phis.retain(|id| !reusable.contains_key(id));
                self.blocks[b].body.retain(|id| !reusable.contains_key(id));
                let ids: Vec<u32> = self.blocks[b]
                    .phis
                    .iter()
                    .chain(&self.blocks[b].body)
                    .copied()
                    .collect();
                for id in ids {
                    map_operands(&mut self.insts[id as usize].op, remap_v);
                }
                if let Some(Term::CondBr(ref mut c, _, _)) = self.blocks[b].term {
                    remap_v(c);
                }
            }
        }

        let lane = self.call(preheader_blk, flat_fn, vec![op96]);

        // Phase 1: baseline Pure-only hoisting from entry block 0.
        let mut base_hoisted: HashSet<u32> = HashSet::new();
        for &inst_id in &old_body {
            if inst_id == counts_inst || tid_insts.contains(&inst_id) {
                continue;
            }
            if self.class(&effects, inst_id) != opt::Effect::Pure {
                continue;
            }
            let mut deps_ok = true;
            for_each_operand(&self.insts[inst_id as usize].op, |v| {
                if let V::Inst(dep) = v
                    && (tid_insts.contains(&dep)
                        || (!base_hoisted.contains(&dep) && !reusable_new_ids.contains(&dep)))
                {
                    deps_ok = false;
                }
            });
            if deps_ok {
                base_hoisted.insert(inst_id);
            }
        }

        // Phase 2 (OVAT 2A): uniform read-only meshlet-header/descriptor-chain hoisting
        // from unconditional entry block `0` (zero speculation because `old_entry` runs
        // unconditionally on pass 0; zero aliasing because `fold_mesh_wave32` verified
        // zero memory writes in the entire shader). Strictly capped by both read count
        // and live-out scalar dwords crossing into the 4-pass loop so Ada SM89 never
        // spills (uniform values live in SM89 Uniform Registers UR0..UR63).
        const MAX_HOISTED_READS: usize = 16;
        const MAX_EXTRA_LIVE_OUT_DWORDS: usize = 12;
        let mut ext_hoisted: HashSet<u32> = HashSet::new();
        let mut reads_hoisted = 0usize;
        for &inst_id in &old_body {
            if inst_id == counts_inst || tid_insts.contains(&inst_id) {
                continue;
            }
            let cls = self.class(&effects, inst_id);
            let is_hoistable_read = if cls == opt::Effect::Reads && reads_hoisted < MAX_HOISTED_READS {
                match &self.insts[inst_id as usize].op {
                    Op::Call(f, _) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        let short = name.strip_prefix("dx.op.").unwrap_or(name);
                        short.starts_with("rawBufferLoad") || short.starts_with("bufferLoad")
                    }
                    _ => false,
                }
            } else {
                false
            };
            if cls != opt::Effect::Pure && !is_hoistable_read {
                continue;
            }
            let mut deps_ok = true;
            for_each_operand(&self.insts[inst_id as usize].op, |v| {
                if let V::Inst(dep) = v
                    && (tid_insts.contains(&dep)
                        || (!ext_hoisted.contains(&dep) && !reusable_new_ids.contains(&dep)))
                {
                    deps_ok = false;
                }
            });
            if deps_ok {
                ext_hoisted.insert(inst_id);
                if is_hoistable_read {
                    reads_hoisted += 1;
                }
            }
        }

        let use_ext = if reads_hoisted > 0 {
            // Count exact live-out dwords produced by newly-hoisted instructions
            // (in `ext_hoisted` but not `base_hoisted`) that remain referenced inside
            // the 4-pass loop. Intermediate pointer-chasing values die inside block 0
            // and add 0 loop-carried register pressure.
            let mut live_out: HashSet<u32> = HashSet::new();
            let mut note_use = |v: V| {
                if let V::Inst(dep) = v
                    && ext_hoisted.contains(&dep)
                    && !base_hoisted.contains(&dep)
                {
                    live_out.insert(dep);
                }
            };
            for &id in &old_body {
                if id == counts_inst || tid_insts.contains(&id) || ext_hoisted.contains(&id) {
                    continue;
                }
                for_each_operand(&self.insts[id as usize].op, &mut note_use);
            }
            if let Some(Term::CondBr(c, _, _)) = old_term {
                note_use(c);
            }
            for b in (1..old_n).filter(|&b| reached[b]) {
                for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    for_each_operand(&self.insts[id as usize].op, &mut note_use);
                }
                if let Some(Term::CondBr(c, _, _)) = self.blocks[b].term {
                    note_use(c);
                }
            }
            let live_out_dwords: usize = live_out
                .iter()
                .map(|&id| match self.types[self.insts[id as usize].ty.0 as usize] {
                    TypeDef::Struct(_, ref fields) => fields.len().clamp(1, 4),
                    _ => 1,
                })
                .sum();
            live_out_dwords <= MAX_EXTRA_LIVE_OUT_DWORDS
        } else {
            false
        };

        let hoisted = if use_ext { ext_hoisted } else { base_hoisted };
        let mut old_entry_body: Vec<u32> = Vec::with_capacity(old_body.len());
        for inst_id in old_body {
            if inst_id == counts_inst || tid_insts.contains(&inst_id) {
                continue;
            }
            if hoisted.contains(&inst_id) {
                self.blocks[preheader_blk].body.push(inst_id);
            } else {
                old_entry_body.push(inst_id);
            }
        }
        self.blocks[old_entry].body = old_entry_body;
        self.blocks[old_entry].term = old_term;

        let loop_header = self.new_block();
        let loop_latch = self.new_block();
        let exit_block = self.new_block();

        if let Some((v_dyn, _p_dyn, _dyn_passes, preamble_exit)) = dyn_bounds {
            // Early exit culled meshlets (`v_dyn == 0` implies `p_dyn == 0`): 0 passes!
            let is_zero = self.cmp(preamble_exit, pred::EQ, v_dyn, zero);
            self.terminate(preamble_exit, Term::CondBr(is_zero, exit_block, preheader_blk));
        }
        self.terminate(preheader_blk, Term::Br(loop_header));

        let iter = self.phi(loop_header, i32t);
        let five = self.i32(5);
        let base = self.bin(loop_header, Bin::Shl, iter, five);
        let flat = self.bin(loop_header, Bin::Add, lane, base);
        self.terminate(loop_header, Term::Br(old_entry));

        let one = self.i32(1);
        let next_iter = self.bin(loop_latch, Bin::Add, iter, one);
        let limit = dyn_bounds.map_or_else(|| self.i32(passes), |(_, _, dp, _)| dp);
        let cont = self.cmp(loop_latch, pred::IULT, next_iter, limit);
        self.terminate(loop_latch, Term::CondBr(cont, loop_header, exit_block));

        self.terminate(exit_block, Term::Ret);

        self.set_phi(iter, vec![(zero, preheader_blk), (next_iter, loop_latch)]);

        for b in 1..old_n {
            if !reached[b] {
                self.blocks[b].phis.clear();
                self.blocks[b].body.clear();
                self.blocks[b].term = Some(Term::Ret);
                continue;
            }
            self.blocks[b].body.retain(|id| !tid_insts.contains(id));
        }
        for b in (1..old_n)
            .filter(|&b| reached[b])
            .chain(std::iter::once(old_entry))
        {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                self.blocks[b].term = Some(Term::Br(loop_latch));
            }
            if let Some(Term::CondBr(ref mut c, _, _)) = self.blocks[b].term
                && let V::Inst(id) = *c
                && tid_insts.contains(&id)
            {
                *c = flat;
            }
            let ids: Vec<u32> = self.blocks[b]
                .phis
                .iter()
                .chain(&self.blocks[b].body)
                .copied()
                .collect();
            for id in ids {
                map_operands(&mut self.insts[id as usize].op, |v| {
                    if let V::Inst(orig) = *v
                        && tid_insts.contains(&orig)
                    {
                        *v = flat;
                    }
                });
            }
        }
        // When dynamic counts `(v_dyn, p_dyn)` are active, strictly guard every
        // `emitIndices`, `storeVertexOutput`, and `storePrimitiveOutput` in the loop body
        // so zero out-of-bounds primitive/vertex writes can ever occur on Ada SM89 / DXIL 1.6.
        if let Some((v_dyn, p_dyn, _, _)) = dyn_bounds {
            let body_blks: Vec<usize> = (1..old_n)
                .filter(|&b| reached[b])
                .chain(std::iter::once(old_entry))
                .collect();
            self.guard_dynamic_mesh_exports(&body_blks, v_dyn, p_dyn, zero);
        }
        if !reusable.is_empty() {
            let post_effects = self.effects();
            self.drop_dead_insts(&post_effects);
            self.simplify_cfg(None);

            // Post-fold unconditional loop-invariant hoist into `preheader_blk`:
            // After eliminating the duplicate preamble diamond, blocks on the unconditional
            // pass-0 spine (blocks every path from `loop_header` to `loop_latch` must cross)
            // often still contain loop-invariant meshlet header loads (e.g. `rawBufferLoad(%35,%38)`)
            // and pure bitfield decodes that depend only on pre-loop values. Hoisting them to
            // `preheader_blk` with a strict budget (<= 4 reads, <= 8 extra live-out dwords)
            // eliminates 3x redundant loads per meshlet with zero speculation and zero spill.
            let post_effects = self.effects();
            let nb = self.blocks.len();
            if preheader_blk < nb && loop_header < nb && loop_latch < nb && matches!(self.blocks[preheader_blk].term, Some(Term::Br(t)) if t == loop_header) {
                // Collect all blocks reachable from `loop_header` without leaving via `exit_block`.
                let mut in_loop = vec![false; nb];
                let mut st = vec![loop_header];
                in_loop[loop_header] = true;
                while let Some(u) = st.pop() {
                    if u == loop_latch {
                        continue;
                    }
                    for &s in successors(self.blocks[u].term).iter() {
                        if s < nb && s != exit_block && !in_loop[s] {
                            in_loop[s] = true;
                            st.push(s);
                        }
                    }
                }
                // Identify values defined strictly outside the loop (dominating `preheader_blk` or in it).
                let mut pre_val = vec![false; self.insts.len()];
                for (b, blk) in self.blocks.iter().enumerate() {
                    if in_loop[b] || b == exit_block {
                        continue;
                    }
                    for &id in blk.phis.iter().chain(&blk.body) {
                        pre_val[id as usize] = true;
                    }
                }
                // Find loop blocks (other than `loop_header`) that strictly post-dominate `loop_header`
                // relative to `loop_latch` (every path from `loop_header` to `loop_latch` or `exit_block`
                // MUST execute them -> 0 speculation!).
                let mut must_exec: Vec<usize> = Vec::new();
                for b in 0..nb {
                    if !in_loop[b] || b == loop_header || b == loop_latch {
                        continue;
                    }
                    // BFS from `loop_header` skipping `b`; if neither `loop_latch` nor `exit_block` is reachable, `b` is unconditional!
                    let mut vis = vec![false; nb];
                    let mut q = vec![loop_header];
                    vis[loop_header] = true;
                    let mut bypass = false;
                    while let Some(u) = q.pop() {
                        if u == loop_latch || u == exit_block {
                            bypass = true;
                            break;
                        }
                        for &s in successors(self.blocks[u].term).iter() {
                            if s < nb && s != b && !vis[s] {
                                vis[s] = true;
                                q.push(s);
                            }
                        }
                    }
                    if !bypass {
                        must_exec.push(b);
                    }
                }
                // Order `must_exec` in RPO from `loop_header`.
                let mut rpo_vis = vec![false; nb];
                let mut post = Vec::new();
                fn dfs_rpo(m: &Module, u: usize, in_loop: &[bool], vis: &mut [bool], post: &mut Vec<usize>) {
                    vis[u] = true;
                    for &s in successors(m.blocks[u].term).iter() {
                        if s < in_loop.len() && in_loop[s] && !vis[s] {
                            dfs_rpo(m, s, in_loop, vis, post);
                        }
                    }
                    post.push(u);
                }
                dfs_rpo(self, loop_header, &in_loop, &mut rpo_vis, &mut post);
                post.reverse();
                let must_set: HashSet<usize> = must_exec.into_iter().collect();
                let ordered_must: Vec<usize> = post.into_iter().filter(|b| must_set.contains(b)).collect();

                const MAX_POST_READS: usize = 4;
                const MAX_POST_LIVE_OUT: usize = 10;
                let mut cand_hoist: Vec<(usize, u32)> = Vec::new();
                let mut cand_set: HashSet<u32> = HashSet::new();
                let mut post_reads = 0usize;
                for &b in &ordered_must {
                    for &id in &self.blocks[b].body {
                        let cls = self.class(&post_effects, id);
                        let is_read = if cls == opt::Effect::Reads && post_reads < MAX_POST_READS {
                            match &self.insts[id as usize].op {
                                Op::Call(f, _) => {
                                    let name = self.funcs[*f as usize].name.as_str();
                                    let short = name.strip_prefix("dx.op.").unwrap_or(name);
                                    short.starts_with("rawBufferLoad") || short.starts_with("bufferLoad")
                                }
                                _ => false,
                            }
                        } else {
                            false
                        };
                        if cls != opt::Effect::Pure && !is_read {
                            continue;
                        }
                        // Never hoist `flattenedThreadIdInGroup` or wave/quad ops.
                        if let Op::Call(f, _) = &self.insts[id as usize].op {
                            let name = self.funcs[*f as usize].name.as_str();
                            if name.starts_with("dx.op.flattenedThreadId")
                                || name.starts_with("dx.op.threadId")
                                || name.starts_with("dx.op.wave")
                                || name.starts_with("dx.op.quad")
                            {
                                continue;
                            }
                        }
                        let mut deps_ok = true;
                        for_each_operand(&self.insts[id as usize].op, |v| {
                            if let V::Inst(d) = v && !pre_val[d as usize] {
                                deps_ok = false;
                            }
                        });
                        if deps_ok {
                            pre_val[id as usize] = true;
                            cand_hoist.push((b, id));
                            cand_set.insert(id);
                            if is_read {
                                post_reads += 1;
                            }
                        }
                    }
                }
                if !cand_hoist.is_empty() {
                    let mut live_out: HashSet<u32> = HashSet::new();
                    for (b, blk) in self.blocks.iter().enumerate() {
                        if !in_loop[b] {
                            continue;
                        }
                        for &id in blk.phis.iter().chain(&blk.body) {
                            if cand_set.contains(&id) {
                                continue;
                            }
                            for_each_operand(&self.insts[id as usize].op, |v| {
                                if let V::Inst(d) = v && cand_set.contains(&d) {
                                    live_out.insert(d);
                                }
                            });
                        }
                        if let Some(Term::CondBr(V::Inst(c), _, _)) = blk.term
                            && cand_set.contains(&c)
                        {
                            live_out.insert(c);
                        }
                    }
                    let live_dw: usize = live_out
                        .iter()
                        .map(|&id| match self.types[self.insts[id as usize].ty.0 as usize] {
                            TypeDef::Struct(_, ref fields) => fields.len().clamp(1, 4),
                            _ => 1,
                        })
                        .sum();
                    if live_dw <= MAX_POST_LIVE_OUT {
                        for &(b, id) in &cand_hoist {
                            self.blocks[b].body.retain(|&x| x != id);
                            self.blocks[preheader_blk].body.push(id);
                        }
                    }
                }
            }
        }
        true
    }

    /// Strips any internal `__amer.meshCountsHint` markers (and their declaration) before
    /// final DXIL emission.
    pub(crate) fn strip_mesh_counts_hint(&mut self) {
        let Some(hint_fn) = self.find_func("__amer.meshCountsHint") else {
            return;
        };
        for blk in &mut self.blocks {
            blk.body.retain(|&id| {
                !matches!(self.insts[id as usize].op, Op::Call(f, _) if f == hint_fn)
            });
        }
        self.drop_unused_functions();
    }

    /// Guards every `emitIndices`, `storeVertexOutput.*`, and `storePrimitiveOutput.*` in
    /// `blks` against runtime `(v_dyn, p_dyn)` bounds (`v_dyn >= 1, p_dyn >= 1` guaranteed by
    /// the preamble early-exit). Contiguous store runs sharing one index share one branch.
    fn guard_dynamic_mesh_exports(&mut self, blks: &[usize], v_dyn: V, p_dyn: V, zero: V) {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum ExportKind {
            EmitIdx(V),
            StoreVtx(V),
            StorePrim(V),
        }
        let classify = |m: &Module, id: u32| -> Option<ExportKind> {
            let Op::Call(f, ref args) = m.insts[id as usize].op else {
                return None;
            };
            let name = m.funcs[f as usize].name.as_str();
            let short = name.strip_prefix("dx.op.").unwrap_or(name);
            if short == "emitIndices" && args.len() >= 5 {
                Some(ExportKind::EmitIdx(args[1]))
            } else if short.starts_with("storeVertexOutput.") && args.len() >= 6 {
                Some(ExportKind::StoreVtx(args[5]))
            } else if short.starts_with("storePrimitiveOutput.") && args.len() >= 6 {
                Some(ExportKind::StorePrim(args[5]))
            } else {
                None
            }
        };

        let mut work: Vec<usize> = blks.to_vec();
        while let Some(b) = work.pop() {
            let first = self.blocks[b]
                .body
                .iter()
                .enumerate()
                .find_map(|(pos, &id)| classify(self, id).map(|k| (pos, k)));
            let Some((start, kind)) = first else {
                continue;
            };
            let mut end = start + 1;
            if !matches!(kind, ExportKind::EmitIdx(_)) {
                while end < self.blocks[b].body.len()
                    && classify(self, self.blocks[b].body[end]) == Some(kind)
                {
                    end += 1;
                }
            }
            let after_tail = self.blocks[b].body.split_off(end);
            let run = self.blocks[b].body.split_off(start);
            let old_term = self.blocks[b].term.take();

            let guard_blk = self.new_block();
            let cont_blk = self.new_block();
            self.blocks[cont_blk].body = after_tail;
            self.blocks[cont_blk].term = old_term;

            for &succ in successors(old_term).iter() {
                for &pid in &self.blocks[succ].phis {
                    if let Op::Phi(ref mut inc) = self.insts[pid as usize].op {
                        for (_, from) in inc.iter_mut() {
                            if *from == b {
                                *from = cont_blk;
                            }
                        }
                    }
                }
            }

            let in_bounds = match kind {
                ExportKind::EmitIdx(idx) | ExportKind::StorePrim(idx) => {
                    self.cmp(b, pred::IULT, idx, p_dyn)
                }
                ExportKind::StoreVtx(idx) => self.cmp(b, pred::IULT, idx, v_dyn),
            };
            self.terminate(b, Term::CondBr(in_bounds, guard_blk, cont_blk));

            if let ExportKind::EmitIdx(_) = kind {
                let id = run[0];
                let (i0, i1, i2) = match &self.insts[id as usize].op {
                    Op::Call(_, args) => (args[2], args[3], args[4]),
                    _ => unreachable!(),
                };
                let all_zero = self.int_value(i0) == Some(0)
                    && self.int_value(i1) == Some(0)
                    && self.int_value(i2) == Some(0);
                if !all_zero {
                    let o0 = self.cmp(guard_blk, pred::IUGE, i0, v_dyn);
                    let o1 = self.cmp(guard_blk, pred::IUGE, i1, v_dyn);
                    let o2 = self.cmp(guard_blk, pred::IUGE, i2, v_dyn);
                    let o01 = self.bin(guard_blk, Bin::Or, o0, o1);
                    let oos = self.bin(guard_blk, Bin::Or, o01, o2);
                    let c0 = self.select(guard_blk, oos, zero, i0);
                    let c1 = self.select(guard_blk, oos, zero, i1);
                    let c2 = self.select(guard_blk, oos, zero, i2);
                    if let Op::Call(_, ref mut args) = self.insts[id as usize].op {
                        args[2] = c0;
                        args[3] = c1;
                        args[4] = c2;
                    }
                }
                self.blocks[guard_blk].body.push(id);
            } else {
                self.blocks[guard_blk].body = run;
            }
            self.terminate(guard_blk, Term::Br(cont_blk));

            // Continue scanning `cont_blk` in case it has additional export runs.
            if !self.blocks[cont_blk].body.is_empty() {
                work.push(cont_blk);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn mesh_rows_of_lane(&self, lane: i64) -> Vec<(i64, i64)> {
        let mut vals: HashMap<u32, i64> = HashMap::new();
        let get = |vals: &HashMap<u32, i64>, v: V| match v {
            V::Inst(i) => vals.get(&i).copied().unwrap_or(0),
            _ => self.int_value(v).unwrap_or(0),
        };
        let mut out = Vec::new();
        let (mut b, mut prev) = (0usize, usize::MAX);
        for _ in 0..100_000 {
            let incoming: Vec<(u32, i64)> = self.blocks[b]
                .phis
                .iter()
                .map(|&p| {
                    let Op::Phi(inc) = &self.insts[p as usize].op else { unreachable!() };
                    let v = inc.iter().find(|(_, from)| *from == prev).map(|&(v, _)| v);
                    (p, v.map_or(0, |v| get(&vals, v)))
                })
                .collect();
            vals.extend(incoming);
            for &i in &self.blocks[b].body {
                let x = match &self.insts[i as usize].op {
                    Op::Bin(op, l, r) => {
                        let (l, r) = (get(&vals, *l) as u32, get(&vals, *r) as u32);
                        i64::from(match op {
                            Bin::Add => l.wrapping_add(r),
                            Bin::Sub => l.wrapping_sub(r),
                            Bin::Mul => l.wrapping_mul(r),
                            Bin::Shl => l.wrapping_shl(r),
                            Bin::LShr => l.wrapping_shr(r),
                            Bin::And => l & r,
                            Bin::Or => l | r,
                            Bin::Xor => l ^ r,
                            _ => 0,
                        })
                    }
                    Op::Cmp(p, l, r) => {
                        let (l, r) = (get(&vals, *l) as u32, get(&vals, *r) as u32);
                        i64::from(match *p {
                            pred::EQ => l == r,
                            pred::NE => l != r,
                            pred::IUGT => l > r,
                            pred::IUGE => l >= r,
                            pred::IULT => l < r,
                            pred::IULE => l <= r,
                            pred::SGT => (l as i32) > (r as i32),
                            pred::SGE => (l as i32) >= (r as i32),
                            pred::SLT => (l as i32) < (r as i32),
                            pred::SLE => (l as i32) <= (r as i32),
                            _ => false,
                        })
                    }
                    Op::Select(c, t, f) => get(&vals, if get(&vals, *c) != 0 { *t } else { *f }),
                    Op::Cast(_, v) => get(&vals, *v),
                    Op::Call(_, args) => match args.first().and_then(|&a| self.int_value(a)) {
                        Some(95 | 96) => lane,
                        Some(code @ 169) => {
                            out.push((code, get(&vals, args[1])));
                            0
                        }
                        Some(code @ 171) => {
                            out.push((code, get(&vals, *args.last().unwrap())));
                            0
                        }
                        _ => 0,
                    },
                    _ => 0,
                };
                vals.insert(i, x);
            }
            prev = b;
            b = match self.blocks[b].term {
                Some(Term::Br(t)) => t,
                Some(Term::CondBr(c, t, f)) => {
                    if get(&vals, c) != 0 {
                        t
                    } else {
                        f
                    }
                }
                Some(Term::Ret) | None => return out,
            };
        }
        panic!("lane {lane} did not return");
    }

    #[cfg(test)]
    pub(crate) fn mesh_fold_summary(&self) -> (usize, usize, usize, usize) {
        let reached = self.reached();
        let mut counts_b0 = 0;
        let mut counts_all = 0;
        let mut flat_calls = 0;
        let mut n_reached = 0;
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            n_reached += 1;
            for &i in &blk.body {
                let code = match &self.insts[i as usize].op {
                    Op::Call(_, args) => args.first().and_then(|&a| self.int_value(a)),
                    _ => None,
                };
                match code {
                    Some(168) => {
                        counts_all += 1;
                        if b == 0 {
                            counts_b0 += 1;
                        }
                    }
                    Some(96) => flat_calls += 1,
                    _ => {}
                }
            }
        }
        (counts_b0, counts_all, flat_calls, n_reached)
    }

    /// Counts reachable `dx.op.*` calls with the given DXIL opcode (for unit tests).
    #[cfg(test)]
    pub(crate) fn count_dx_op(&self, opcode: u32) -> usize {
        let reached = self.reached();
        let mut count = 0usize;
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                if let Op::Call(_, args) = &self.insts[i as usize].op
                    && args.first().and_then(|&a| self.int_value(a)) == Some(opcode as i64)
                {
                    count += 1;
                }
            }
        }
        count
    }

    pub fn write(&self) -> Vec<u8> {
        self.write_impl::<true>()
    }

    #[cfg(test)]
    pub(crate) fn write_unabbreviated(&self) -> Vec<u8> {
        self.write_impl::<false>()
    }

    fn write_impl<const ABBREVS: bool>(&self) -> Vec<u8> {
        use AbbrevOp::{Array, Char6, Fixed, Literal, Vbr};

        let est_words = self
            .insts
            .len()
            .saturating_mul(3)
            .saturating_add(self.consts.len().saturating_mul(2))
            .saturating_add(self.mds.len().saturating_mul(3))
            .saturating_add(256);
        let mut w = Writer::with_capacity(est_words);
        // Reusable scratch buffer for variable-length records across all blocks.
        let mut r: Vec<u64> = Vec::with_capacity(16);
        w.bytes(b"BC\xC0\xDE");
        w.enter(MODULE_BLOCK, 3);
        let ab_func = if ABBREVS {
            w.define_abbrev(&[
                Literal(8),
                Vbr(5),
                Literal(0),
                Fixed(1),
                Literal(0),
                Fixed(3),
                Literal(0),
                Literal(0),
                Literal(0),
                Literal(0),
                Literal(0),
                Literal(0),
                Literal(0),
                Literal(0),
                Literal(0),
            ])
        } else {
            0
        };
        w.record(1, &[1]); // VERSION: relative value ids

        // Attribute groups 1-4 and one list per group.
        w.enter(PARAMATTR_GROUP_BLOCK, 3);
        for (id, kinds) in [
            (1, &[18u64, 20][..]),
            (2, &[18]),
            (3, &[18, 21]),
            (4, &[12, 18]),
        ] {
            r.clear();
            r.extend([id, 0xFFFF_FFFF]);
            for &k in kinds {
                r.extend([0, k]);
            }
            w.record(3, &r);
        }
        w.exit();
        w.enter(PARAMATTR_BLOCK, 3);
        for id in 1..=4 {
            w.record(2, &[id]);
        }
        w.exit();

        w.enter(TYPE_BLOCK, if ABBREVS { 3 } else { 4 });
        let (ab_ptr, ab_struct_name, ab_struct_named, ab_func_ty) = if ABBREVS {
            (
                w.define_abbrev(&[Literal(8), Vbr(5), Vbr(4)]),
                w.define_abbrev(&[Literal(19), Array, Char6]),
                w.define_abbrev(&[Literal(20), Literal(0), Array, Vbr(5)]),
                w.define_abbrev(&[Literal(21), Literal(0), Vbr(5), Array, Vbr(5)]),
            )
        } else {
            (0, 0, 0, 0)
        };
        w.record(1, &[self.types.len() as u64]);
        for t in &self.types {
            match t {
                TypeDef::Void => w.record(2, &[]),
                TypeDef::Float => w.record(3, &[]),
                TypeDef::Double => w.record(4, &[]),
                TypeDef::Half => w.record(10, &[]),
                TypeDef::Int(b) => w.record(7, &[u64::from(*b)]),
                TypeDef::Ptr(p, space) => {
                    if ABBREVS {
                        w.emit(ab_ptr, 3);
                        w.vbr(u64::from(p.0), 5);
                        w.vbr(u64::from(*space), 4);
                    } else {
                        w.record(8, &[u64::from(p.0), u64::from(*space)]);
                    }
                }
                TypeDef::Array(n, e) => w.record(11, &[u64::from(*n), u64::from(e.0)]),
                TypeDef::Struct(name, fields) => match name {
                    Some(n) => {
                        if ABBREVS && is_char6(n.as_bytes()) {
                            w.emit(ab_struct_name, 3);
                            w.emit_char6_array(n.as_bytes());
                        } else {
                            w.record_bytes(19, &[], n.as_bytes());
                        }
                        if ABBREVS {
                            w.emit(ab_struct_named, 3);
                            w.vbr(fields.len() as u64, 6);
                            for f in fields {
                                w.vbr(u64::from(f.0), 5);
                            }
                        } else {
                            r.clear();
                            r.push(0);
                            r.extend(fields.iter().map(|f| u64::from(f.0)));
                            w.record(20, &r);
                        }
                    }
                    None => {
                        r.clear();
                        r.push(0);
                        r.extend(fields.iter().map(|f| u64::from(f.0)));
                        w.record(18, &r);
                    }
                },
                TypeDef::Func(ret, params) => {
                    if ABBREVS {
                        w.emit(ab_func_ty, 3);
                        w.vbr(u64::from(ret.0), 5);
                        w.vbr(params.len() as u64, 6);
                        for p in params {
                            w.vbr(u64::from(p.0), 5);
                        }
                    } else {
                        r.clear();
                        r.extend([0, u64::from(ret.0)]);
                        r.extend(params.iter().map(|p| u64::from(p.0)));
                        w.record(21, &r);
                    }
                }
            }
        }
        w.exit();

        w.record_bytes(2, &[], b"dxil-ms-dx");
        w.record_bytes(
            3,
            &[],
            if self.native_low_precision {
                b"e-m:e-p:32:32-i1:32-i8:8-i16:16-i32:32-i64:64-f16:16-f32:32-f64:64-n8:16:32:64"
            } else {
                b"e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64"
            },
        );
        let first_const = (self.globals.len() + self.funcs.len()) as u64;
        for g in &self.globals {
            // [type, address space << 2 | explicit type | constant, init id
            // + 1, linkage (external 0, internal 3), log2 alignment + 1,
            // section]
            let (constant, init, linkage) = match g.init {
                Some(i) => (1, first_const + u64::from(i) + 1, 3),
                None => (0, 0, 0),
            };
            w.record(
                7,
                &[
                    u64::from(g.ty.0),
                    u64::from(g.space) << 2 | 2 | constant,
                    init,
                    linkage,
                    3,
                    0,
                ],
            );
        }
        for f in &self.funcs {
            // [type, cc, isproto, linkage, paramattr, align, section,
            // visibility, gc, unnamed_addr, prologue, dllstorage, comdat, prefix]
            let attr = f.attr.map_or(0, |a| a as u64);
            if ABBREVS {
                w.emit(ab_func, 3);
                w.vbr(u64::from(f.ty.0), 5);
                w.emit(u64::from(!f.body), 1);
                w.emit(attr, 3);
            } else {
                w.record(
                    8,
                    &[
                        u64::from(f.ty.0),
                        0,
                        u64::from(!f.body),
                        0,
                        attr,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                    ],
                );
            }
        }

        // Value ids: globals, functions, constants, instructions.
        let globals = self.globals.len() as u32;
        let funcs = globals + self.funcs.len() as u32;
        let const_id = |i: u32| u64::from(funcs + i);
        w.enter(CONSTANTS_BLOCK, if ABBREVS { 3 } else { 4 });
        let (ab_settype, ab_int, ab_float, ab_agg) = if ABBREVS {
            (
                w.define_abbrev(&[Literal(1), Vbr(5)]),
                w.define_abbrev(&[Literal(4), Vbr(8)]),
                w.define_abbrev(&[Literal(6), Fixed(32)]),
                w.define_abbrev(&[Literal(7), Array, Vbr(6)]),
            )
        } else {
            (0, 0, 0, 0)
        };
        let mut current = None;
        for (ty, c) in &self.consts {
            if current != Some(*ty) {
                if ABBREVS {
                    w.emit(ab_settype, 3);
                    w.vbr(u64::from(ty.0), 5);
                } else {
                    w.record(1, &[u64::from(ty.0)]);
                }
                current = Some(*ty);
            }
            match c {
                Const::Undef => w.record(3, &[]),
                Const::Int(v) => {
                    if ABBREVS {
                        w.emit(ab_int, 3);
                        w.vbr(signed(*v), 8);
                    } else {
                        w.record(4, &[signed(*v)]);
                    }
                }
                Const::Half(bits) => {
                    if ABBREVS {
                        w.emit(ab_float, 3);
                        w.emit(u64::from(*bits), 32);
                    } else {
                        w.record(6, &[u64::from(*bits)]);
                    }
                }
                Const::Float(bits) => {
                    if ABBREVS {
                        w.emit(ab_float, 3);
                        w.emit(u64::from(*bits), 32);
                    } else {
                        w.record(6, &[u64::from(*bits)]);
                    }
                }
                Const::Aggregate(ids) => {
                    if ABBREVS {
                        w.emit(ab_agg, 3);
                        w.vbr(ids.len() as u64, 6);
                        for &i in ids {
                            w.vbr(const_id(i), 6);
                        }
                    } else {
                        r.clear();
                        r.extend(ids.iter().map(|&i| const_id(i)));
                        w.record(7, &r);
                    }
                }
            }
        }
        w.exit();

        // Phis nothing reads are left out (one register per phi makes many).
        let live = self.live();

        // Blocks are laid out in reverse postorder, so every block follows
        // its forward predecessors (drivers take a branch to an earlier
        // block for a loop's back edge).
        let succs = |b: usize| successors(self.blocks[b].term);
        let mut seen = vec![false; self.blocks.len()];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
                Some(&s) if !seen[s] => {
                    seen[s] = true;
                    stack.push((s, 0));
                }
                Some(_) => {}
                None => {
                    post.push(b);
                    stack.pop();
                }
            }
        }
        post.reverse();
        let mut pos = vec![u64::MAX; self.blocks.len()];
        for (n, &b) in post.iter().enumerate() {
            pos[b] = n as u64;
        }
        // An empty latch (only a branch back to its loop header) is folded
        // into its one predecessor, so the exiting block is the latch as in
        // DXC's loops; the AMD driver hangs on divergent loops otherwise.
        let mut preds = vec![Vec::new(); self.blocks.len()];
        for &b in &post {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        let mut fold = vec![None; self.blocks.len()];
        for &b in &post {
            let blk = &self.blocks[b];
            if let (Some(Term::Br(h)), true, [p]) = (
                blk.term,
                blk.phis.is_empty() && blk.body.is_empty(),
                &preds[b][..],
            ) && pos[h] < pos[b]
                && !succs(*p).contains(&h)
                // Not into the latch of another loop: one block would close
                // two loops (see `split_shared_latches`).
                && !succs(*p).iter().any(|&s| s != b && pos[s] <= pos[*p])
            {
                fold[b] = Some((*p, h));
            }
        }
        let layout: Vec<usize> = post.into_iter().filter(|&b| fold[b].is_none()).collect();
        let mut pos = vec![u64::MAX; self.blocks.len()];
        for (n, &b) in layout.iter().enumerate() {
            pos[b] = n as u64;
        }
        // Branch targets and phi blocks through folded latches.
        let target = |t: usize| fold[t].map_or(pos[t], |(_, h)| pos[h]);
        let from = |b: usize| fold[b].map_or(pos[b], |(p, _)| pos[p]);

        // Instruction value ids, in layout order.
        let base = funcs + self.consts.len() as u32;
        let mut ids = vec![u32::MAX; self.insts.len()];
        let mut next = base;
        for b in layout.iter().map(|&b| &self.blocks[b]) {
            for &i in b.phis.iter().filter(|&&i| live[i as usize]).chain(&b.body) {
                if !self.is_void(self.insts[i as usize].ty) {
                    ids[i as usize] = next;
                    next += 1;
                }
            }
        }
        let abs = |v: V| -> u32 {
            match v {
                V::Global(i) => i,
                V::Func(i) => globals + i,
                V::Const(i) => funcs + i,
                V::Inst(i) => {
                    let id = ids[i as usize];
                    assert_ne!(id, u32::MAX, "use of a void value");
                    id
                }
            }
        };

        w.enter(METADATA_BLOCK, 3);
        let (ab_md_str_c6, ab_md_str_f8, ab_md_val, ab_md_node) = if ABBREVS {
            (
                w.define_abbrev(&[Literal(1), Array, Char6]),
                w.define_abbrev(&[Literal(1), Array, Fixed(8)]),
                w.define_abbrev(&[Literal(2), Vbr(5), Vbr(6)]),
                w.define_abbrev(&[Literal(3), Array, Vbr(6)]),
            )
        } else {
            (0, 0, 0, 0)
        };
        for m in &self.mds {
            match m {
                MdDef::Str(s) => {
                    if ABBREVS {
                        if is_char6(s.as_bytes()) {
                            w.emit(ab_md_str_c6, 3);
                            w.emit_char6_array(s.as_bytes());
                        } else {
                            w.emit(ab_md_str_f8, 3);
                            w.emit_fixed8_array(s.as_bytes());
                        }
                    } else {
                        w.record_bytes(1, &[], s.as_bytes());
                    }
                }
                MdDef::Value(ty, v) => {
                    if ABBREVS {
                        w.emit(ab_md_val, 3);
                        w.vbr(u64::from(ty.0), 5);
                        w.vbr(u64::from(abs(*v)), 6);
                    } else {
                        w.record(2, &[u64::from(ty.0), u64::from(abs(*v))]);
                    }
                }
                MdDef::Node(ops) => {
                    if ABBREVS {
                        w.emit(ab_md_node, 3);
                        w.vbr(ops.len() as u64, 6);
                        for o in ops {
                            w.vbr(o.map_or(0, |m| u64::from(m.0) + 1), 6);
                        }
                    } else {
                        r.clear();
                        r.extend(ops.iter().map(|o| o.map_or(0, |m| u64::from(m.0) + 1)));
                        w.record(3, &r);
                    }
                }
            }
        }
        for (name, nodes) in &self.named {
            w.record_bytes(4, &[], name.as_bytes());
            r.clear();
            r.extend(nodes.iter().map(|m| u64::from(m.0)));
            w.record(10, &r);
        }
        w.exit();
        // The metadata kinds an LLVM 3.7 module declares, as DXC writes them.
        w.enter(METADATA_BLOCK, 3);
        let ab_md_kind = if ABBREVS {
            w.define_abbrev(&[Literal(6), Vbr(4), Array, Char6])
        } else {
            0
        };
        for (id, kind) in [
            "dbg",
            "tbaa",
            "prof",
            "fpmath",
            "range",
            "tbaa.struct",
            "invariant.load",
            "alias.scope",
            "noalias",
            "nontemporal",
            "llvm.mem.parallel_loop_access",
            "nonnull",
            "dereferenceable",
            "dereferenceable_or_null",
        ]
        .into_iter()
        .enumerate()
        {
            if ABBREVS {
                w.emit(ab_md_kind, 3);
                w.vbr(id as u64, 4);
                w.emit_char6_array(kind.as_bytes());
            } else {
                w.record_bytes(6, &[id as u64], kind.as_bytes());
            }
        }
        w.exit();

        w.enter(VALUE_SYMTAB_BLOCK, if ABBREVS { 3 } else { 4 });
        let (ab_vst_c6, ab_vst_f8) = if ABBREVS {
            (
                w.define_abbrev(&[Literal(1), Vbr(6), Array, Char6]),
                w.define_abbrev(&[Literal(1), Vbr(6), Array, Fixed(8)]),
            )
        } else {
            (0, 0)
        };
        let names = self.globals.iter().map(|g| &g.name);
        for (i, name) in names.chain(self.funcs.iter().map(|f| &f.name)).enumerate() {
            if ABBREVS {
                if is_char6(name.as_bytes()) {
                    w.emit(ab_vst_c6, 3);
                    w.vbr(i as u64, 6);
                    w.emit_char6_array(name.as_bytes());
                } else {
                    w.emit(ab_vst_f8, 3);
                    w.vbr(i as u64, 6);
                    w.emit_fixed8_array(name.as_bytes());
                }
            } else {
                w.record_bytes(1, &[i as u64], name.as_bytes());
            }
        }
        w.exit();

        w.enter(FUNCTION_BLOCK, 4);
        let (
            ab_bin,
            ab_cast,
            ab_extract,
            ab_cmp,
            ab_select,
            ab_call,
            ab_phi,
            ab_br,
            ab_condbr,
            ab_gep,
            ab_load,
            ab_store,
        ) = if ABBREVS {
            (
                w.define_abbrev(&[Literal(2), Vbr(5), Vbr(5), Fixed(4)]),
                w.define_abbrev(&[Literal(3), Vbr(5), Vbr(4), Fixed(4)]),
                w.define_abbrev(&[Literal(26), Vbr(5), Fixed(3)]),
                w.define_abbrev(&[Literal(28), Vbr(5), Vbr(5), Fixed(6)]),
                w.define_abbrev(&[Literal(29), Vbr(5), Vbr(5), Vbr(5)]),
                w.define_abbrev(&[
                    Literal(34),
                    Literal(0),
                    Literal(1 << 15),
                    Vbr(5),
                    Vbr(6),
                    Array,
                    Vbr(5),
                ]),
                w.define_abbrev(&[Literal(16), Vbr(5), Array, Vbr(6)]),
                w.define_abbrev(&[Literal(11), Vbr(5)]),
                w.define_abbrev(&[Literal(11), Vbr(5), Vbr(5), Vbr(5)]),
                w.define_abbrev(&[Literal(43), Literal(0), Vbr(5), Vbr(5), Array, Vbr(5)]),
                w.define_abbrev(&[Literal(20), Vbr(5), Vbr(4), Literal(3), Literal(0)]),
                w.define_abbrev(&[Literal(44), Vbr(5), Vbr(5), Literal(3), Literal(0)]),
            )
        } else {
            (0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)
        };
        w.record(1, &[layout.len() as u64]);
        let mut inst_id = base;
        for b in layout.iter().map(|&b| &self.blocks[b]) {
            for &i in b.phis.iter().filter(|&&i| live[i as usize]).chain(&b.body) {
                let inst = &self.insts[i as usize];
                let rel = |v: V| {
                    let a = abs(v);
                    assert!(a < inst_id, "forward reference outside a phi");
                    u64::from(inst_id - a)
                };
                match &inst.op {
                    Op::Bin(op, a, b) => {
                        if ABBREVS {
                            w.emit(ab_bin, 4);
                            w.vbr(rel(*a), 5);
                            w.vbr(rel(*b), 5);
                            w.emit(*op as u64, 4);
                        } else {
                            w.record(2, &[rel(*a), rel(*b), *op as u64]);
                        }
                    }
                    Op::Cast(op, v) => {
                        if ABBREVS {
                            w.emit(ab_cast, 4);
                            w.vbr(rel(*v), 5);
                            w.vbr(u64::from(inst.ty.0), 4);
                            w.emit(*op as u64, 4);
                        } else {
                            w.record(3, &[rel(*v), u64::from(inst.ty.0), *op as u64]);
                        }
                    }
                    Op::Cmp(p, a, b) => {
                        if ABBREVS {
                            w.emit(ab_cmp, 4);
                            w.vbr(rel(*a), 5);
                            w.vbr(rel(*b), 5);
                            w.emit(u64::from(*p), 6);
                        } else {
                            w.record(28, &[rel(*a), rel(*b), u64::from(*p)]);
                        }
                    }
                    Op::Select(c, t, f) => {
                        if ABBREVS {
                            w.emit(ab_select, 4);
                            w.vbr(rel(*t), 5);
                            w.vbr(rel(*f), 5);
                            w.vbr(rel(*c), 5);
                        } else {
                            w.record(29, &[rel(*t), rel(*f), rel(*c)]);
                        }
                    }
                    Op::Extract(a, idx) => {
                        if ABBREVS && *idx < 8 {
                            w.emit(ab_extract, 4);
                            w.vbr(rel(*a), 5);
                            w.emit(u64::from(*idx), 3);
                        } else {
                            w.record(26, &[rel(*a), u64::from(*idx)]);
                        }
                    }
                    Op::Call(f, args) => {
                        if ABBREVS {
                            w.emit(ab_call, 4);
                            w.vbr(u64::from(self.funcs[*f as usize].ty.0), 5);
                            w.vbr(rel(V::Func(*f)), 6);
                            w.vbr(args.len() as u64, 6);
                            for &a in args {
                                w.vbr(rel(a), 5);
                            }
                        } else {
                            r.clear();
                            r.extend([0, 1 << 15, u64::from(self.funcs[*f as usize].ty.0)]);
                            r.push(rel(V::Func(*f)));
                            r.extend(args.iter().map(|&a| rel(a)));
                            w.record(34, &r);
                        }
                    }
                    Op::Phi(incoming) => {
                        if ABBREVS {
                            w.emit(ab_phi, 4);
                            w.vbr(u64::from(inst.ty.0), 5);
                            w.vbr((incoming.len() * 2) as u64, 6);
                            for &(v, b) in incoming {
                                w.vbr(signed(i64::from(inst_id) - i64::from(abs(v))), 6);
                                w.vbr(from(b), 6);
                            }
                        } else {
                            r.clear();
                            r.push(u64::from(inst.ty.0));
                            for &(v, b) in incoming {
                                r.push(signed(i64::from(inst_id) - i64::from(abs(v))));
                                r.push(from(b));
                            }
                            w.record(16, &r);
                        }
                    }
                    Op::Gep(ty, p, idx) => {
                        if ABBREVS {
                            w.emit(ab_gep, 4);
                            w.vbr(u64::from(ty.0), 5);
                            w.vbr(rel(*p), 5);
                            w.vbr(idx.len() as u64, 6);
                            for &ix in idx {
                                w.vbr(rel(ix), 5);
                            }
                        } else {
                            r.clear();
                            r.extend([0, u64::from(ty.0), rel(*p)]);
                            r.extend(idx.iter().map(|&i| rel(i)));
                            w.record(43, &r);
                        }
                    }
                    // Alignment 4 (log2 + 1), not volatile.
                    Op::Load(p) => {
                        if ABBREVS {
                            w.emit(ab_load, 4);
                            w.vbr(rel(*p), 5);
                            w.vbr(u64::from(inst.ty.0), 4);
                        } else {
                            w.record(20, &[rel(*p), u64::from(inst.ty.0), 3, 0]);
                        }
                    }
                    Op::Store(p, v) => {
                        if ABBREVS {
                            w.emit(ab_store, 4);
                            w.vbr(rel(*p), 5);
                            w.vbr(rel(*v), 5);
                        } else {
                            w.record(44, &[rel(*p), rel(*v), 3, 0]);
                        }
                    }
                    // Sequentially consistent, across threads.
                    Op::AtomicRmw(op, p, v) => {
                        w.record(38, &[rel(*p), rel(*v), *op as u64, 0, 6, 1])
                    }
                    Op::CmpXchg(p, c, n) => {
                        w.record(46, &[rel(*p), rel(*c), rel(*n), 0, 6, 1, 6, 0]);
                    }
                }
                if !self.is_void(inst.ty) {
                    inst_id += 1;
                }
            }
            match b.term.expect("unterminated block") {
                Term::Ret => w.record(10, &[]),
                Term::Br(t) => {
                    if ABBREVS {
                        w.emit(ab_br, 4);
                        w.vbr(target(t), 5);
                    } else {
                        w.record(11, &[target(t)]);
                    }
                }
                Term::CondBr(c, t, f) => {
                    let a = abs(c);
                    assert!(a < inst_id);
                    if ABBREVS {
                        w.emit(ab_condbr, 4);
                        w.vbr(target(t), 5);
                        w.vbr(target(f), 5);
                        w.vbr(u64::from(inst_id - a), 5);
                    } else {
                        w.record(11, &[target(t), target(f), u64::from(inst_id - a)]);
                    }
                }
            }
        }
        w.exit();
        w.exit();
        w.finish()
    }
}

const MODULE_BLOCK: u64 = 8;
const PARAMATTR_BLOCK: u64 = 9;
const PARAMATTR_GROUP_BLOCK: u64 = 10;
const CONSTANTS_BLOCK: u64 = 11;
const FUNCTION_BLOCK: u64 = 12;
const VALUE_SYMTAB_BLOCK: u64 = 14;
const METADATA_BLOCK: u64 = 15;
const TYPE_BLOCK: u64 = 17;

/// Calls `f` with every value `op` reads, in operand order.
fn for_each_operand(op: &Op, mut f: impl FnMut(V)) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            f(*a);
            f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            f(*a);
            f(*b);
            f(*c);
        }
        Op::Call(_, args) => args.iter().copied().for_each(f),
        Op::Phi(inc) => inc.iter().for_each(|x| f(x.0)),
        Op::Gep(_, p, idx) => {
            f(*p);
            idx.iter().copied().for_each(f);
        }
    }
}

fn map_operands(op: &mut Op, mut f: impl FnMut(&mut V)) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            f(a);
            f(b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => f(v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            f(a);
            f(b);
            f(c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(f),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| f(&mut x.0)),
        Op::Gep(_, p, idx) => {
            f(p);
            idx.iter_mut().for_each(f);
        }
    }
}

/// A block's successors (at most two), without allocating.
struct Succs {
    to: [usize; 2],
    len: usize,
}

impl std::ops::Deref for Succs {
    type Target = [usize];
    fn deref(&self) -> &[usize] {
        &self.to[..self.len]
    }
}

fn successors(term: Option<Term>) -> Succs {
    match term {
        Some(Term::Br(t)) => Succs { to: [t, 0], len: 1 },
        Some(Term::CondBr(_, t, f)) => Succs { to: [t, f], len: 2 },
        _ => Succs { to: [0, 0], len: 0 },
    }
}

/// LLVM's signed VBR operand: magnitude shifted left, sign in bit 0.
fn signed(v: i64) -> u64 {
    if v >= 0 {
        (v as u64) << 1
    } else {
        (v.unsigned_abs() << 1) | 1
    }
}

/// Operand encoding descriptor for an LLVM 3.7 `DEFINE_ABBREV` record.
#[derive(Clone, Copy)]
enum AbbrevOp {
    Literal(u64),
    Fixed(u32),
    Vbr(u32),
    Array,
    Char6,
}

#[inline]
fn char6_encode(b: u8) -> Option<u64> {
    match b {
        b'a'..=b'z' => Some(u64::from(b - b'a')),
        b'A'..=b'Z' => Some(u64::from(b - b'A' + 26)),
        b'0'..=b'9' => Some(u64::from(b - b'0' + 52)),
        b'.' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

#[inline]
fn is_char6(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| char6_encode(b).is_some())
}

/// The bitstream: little-endian 32-bit words filled from bit 0.
#[derive(Default)]
struct Writer {
    words: Vec<u32>,
    cur: u64,
    bits: u32,
    /// Per open block: abbreviation width, index of its length word, next abbrev ID.
    stack: Vec<(u32, usize, u64)>,
}

impl Writer {
    fn with_capacity(words: usize) -> Self {
        Self {
            words: Vec::with_capacity(words),
            cur: 0,
            bits: 0,
            stack: Vec::with_capacity(4),
        }
    }

    #[inline]
    fn width(&self) -> u32 {
        self.stack.last().map_or(2, |b| b.0)
    }

    #[inline]
    fn emit(&mut self, v: u64, width: u32) {
        debug_assert!(width <= 32 && (width == 64 || v >> width == 0));
        self.cur |= v << self.bits;
        self.bits += width;
        if self.bits >= 32 {
            self.words.push(self.cur as u32);
            self.cur >>= 32;
            self.bits -= 32;
        }
    }

    #[inline]
    fn vbr(&mut self, mut v: u64, width: u32) {
        let hi = 1u64 << (width - 1);
        if v < hi {
            self.emit(v, width);
            return;
        }
        while v >= hi {
            self.emit((v & (hi - 1)) | hi, width);
            v >>= width - 1;
        }
        self.emit(v, width);
    }

    fn align(&mut self) {
        if self.bits > 0 {
            self.words.push(self.cur as u32);
            self.cur = 0;
            self.bits = 0;
        }
    }

    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.emit(u64::from(x), 8);
        }
    }

    fn enter(&mut self, id: u64, width: u32) {
        self.emit(1, self.width()); // ENTER_SUBBLOCK
        self.vbr(id, 8);
        self.vbr(u64::from(width), 4);
        self.align();
        self.words.push(0);
        self.stack.push((width, self.words.len(), 4));
    }

    fn exit(&mut self) {
        self.emit(0, self.width()); // END_BLOCK
        self.align();
        let (_, start, _) = self.stack.pop().expect("open block");
        self.words[start - 1] = (self.words.len() - start) as u32;
    }

    /// Emits an LLVM 3.7 `DEFINE_ABBREV` record in the current block and returns
    /// its sequentially assigned abbreviation ID (`>= 4`).
    fn define_abbrev(&mut self, ops: &[AbbrevOp]) -> u64 {
        let (width, _, next_id) = self.stack.last_mut().expect("open block");
        let id = *next_id;
        let w = *width;
        debug_assert!(id < (1u64 << w), "abbrev id {id} exceeds block width {w}");
        *next_id += 1;
        self.emit(2, w); // DEFINE_ABBREV
        self.vbr(ops.len() as u64, 5);
        for &op in ops {
            match op {
                AbbrevOp::Literal(v) => {
                    self.emit(1, 1);
                    self.vbr(v, 8);
                }
                AbbrevOp::Fixed(bits) => {
                    self.emit(0, 1);
                    self.emit(1, 3);
                    self.vbr(u64::from(bits), 5);
                }
                AbbrevOp::Vbr(bits) => {
                    self.emit(0, 1);
                    self.emit(2, 3);
                    self.vbr(u64::from(bits), 5);
                }
                AbbrevOp::Array => {
                    self.emit(0, 1);
                    self.emit(3, 3);
                }
                AbbrevOp::Char6 => {
                    self.emit(0, 1);
                    self.emit(4, 3);
                }
            }
        }
        id
    }

    #[inline]
    fn emit_char6_array(&mut self, bytes: &[u8]) {
        self.vbr(bytes.len() as u64, 6);
        for &b in bytes {
            self.emit(char6_encode(b).expect("char6 byte"), 6);
        }
    }

    #[inline]
    fn emit_fixed8_array(&mut self, bytes: &[u8]) {
        self.vbr(bytes.len() as u64, 6);
        for &b in bytes {
            self.emit(u64::from(b), 8);
        }
    }

    /// An unabbreviated record.
    fn record(&mut self, code: u64, ops: &[u64]) {
        self.emit(3, self.width());
        self.vbr(code, 6);
        self.vbr(ops.len() as u64, 6);
        for &o in ops {
            self.vbr(o, 6);
        }
    }

    /// An unabbreviated record with `prefix` operands followed by raw bytes
    /// encoded as VBR6 operands (bit-exact with `chars()` without allocating).
    fn record_bytes(&mut self, code: u64, prefix: &[u64], bytes: &[u8]) {
        self.emit(3, self.width());
        self.vbr(code, 6);
        self.vbr((prefix.len() + bytes.len()) as u64, 6);
        for &o in prefix {
            self.vbr(o, 6);
        }
        for &b in bytes {
            self.vbr(u64::from(b), 6);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.align();
        let mut out = Vec::with_capacity(self.words.len() * 4);
        for &w in &self.words {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }
}

/// Decodes an LLVM 3.7 bitcode stream (or DXBC container containing one),
/// invoking `record(enclosing_block_id, record_code, operands)` for every
/// unabbreviated and `DEFINE_ABBREV`-abbreviated record.
#[cfg(test)]
pub(crate) fn for_each_record(dxil: &[u8], mut record: impl FnMut(Option<u64>, u64, &[u64])) {
    #[derive(Clone, Copy)]
    enum DecOp {
        Literal(u64),
        Fixed(usize),
        Vbr(usize),
        Array,
        Char6,
        Blob,
    }
    struct Bits<'a> {
        data: &'a [u8],
        pos: usize,
    }
    impl Bits<'_> {
        fn read(&mut self, n: usize) -> u64 {
            let mut v = 0u64;
            for i in 0..n {
                let byte = self.data[self.pos / 8];
                let bit = (byte >> (self.pos % 8)) & 1;
                v |= u64::from(bit) << i;
                self.pos += 1;
            }
            v
        }
        fn vbr(&mut self, width: usize) -> u64 {
            let mask = (1u64 << (width - 1)) - 1;
            let mut v = 0u64;
            let mut shift = 0;
            loop {
                let chunk = self.read(width);
                v |= (chunk & mask) << shift;
                if chunk >> (width - 1) == 0 {
                    return v;
                }
                shift += width - 1;
            }
        }
        fn align32(&mut self) {
            let rem = self.pos % 32;
            if rem != 0 {
                self.pos += 32 - rem;
            }
        }
        fn decode_char6(&mut self) -> u64 {
            match self.read(6) as u8 {
                c @ 0..=25 => u64::from(b'a' + c),
                c @ 26..=51 => u64::from(b'A' + (c - 26)),
                c @ 52..=61 => u64::from(b'0' + (c - 52)),
                62 => u64::from(b'.'),
                63 => u64::from(b'_'),
                _ => unreachable!(),
            }
        }
        fn decode_scalar(&mut self, op: DecOp) -> u64 {
            match op {
                DecOp::Literal(v) => v,
                DecOp::Fixed(w) => self.read(w),
                DecOp::Vbr(w) => self.vbr(w),
                DecOp::Char6 => self.decode_char6(),
                DecOp::Array | DecOp::Blob => panic!("unexpected composite op in scalar position"),
            }
        }
    }

    let start = dxil
        .windows(4)
        .position(|w| w == b"BC\xc0\xde")
        .expect("BC magic in DXIL");
    let bc = &dxil[start + 4..];
    let mut b = Bits { data: bc, pos: 0 };
    let mut stack: Vec<(u64, usize, Vec<Vec<DecOp>>)> = Vec::new();
    let mut vals: Vec<u64> = Vec::new();
    while b.pos + 2 <= bc.len() * 8 {
        let width = stack.last().map_or(2, |s| s.1);
        let abbrev = b.read(width);
        match abbrev {
            0 => {
                b.align32();
                if stack.pop().is_none() {
                    break;
                }
            }
            1 => {
                let id = b.vbr(8);
                let new_width = b.vbr(4) as usize;
                b.align32();
                let _len_words = b.read(32);
                stack.push((id, new_width, Vec::new()));
            }
            2 => {
                let n = b.vbr(5) as usize;
                let mut ops = Vec::with_capacity(n);
                for _ in 0..n {
                    if b.read(1) == 1 {
                        ops.push(DecOp::Literal(b.vbr(8)));
                    } else {
                        let op = match b.read(3) {
                            1 => DecOp::Fixed(b.vbr(5) as usize),
                            2 => DecOp::Vbr(b.vbr(5) as usize),
                            3 => DecOp::Array,
                            4 => DecOp::Char6,
                            5 => DecOp::Blob,
                            other => panic!("unknown DEFINE_ABBREV encoding {other}"),
                        };
                        ops.push(op);
                    }
                }
                stack.last_mut().expect("DEFINE_ABBREV outside block").2.push(ops);
            }
            3 => {
                let code = b.vbr(6);
                let n = b.vbr(6) as usize;
                vals.clear();
                for _ in 0..n {
                    vals.push(b.vbr(6));
                }
                record(stack.last().map(|s| s.0), code, &vals);
            }
            id => {
                let (block_id, abbrev_ops) = {
                    let top = stack.last().expect("abbreviated record outside block");
                    let idx = (id - 4) as usize;
                    (top.0, top.2[idx].clone())
                };
                vals.clear();
                let mut i = 0;
                while i < abbrev_ops.len() {
                    match abbrev_ops[i] {
                        DecOp::Array => {
                            let elem_op = abbrev_ops[i + 1];
                            let len = b.vbr(6) as usize;
                            for _ in 0..len {
                                vals.push(b.decode_scalar(elem_op));
                            }
                            i += 2;
                        }
                        DecOp::Blob => {
                            let len = b.vbr(6) as usize;
                            b.align32();
                            for _ in 0..len {
                                vals.push(b.read(8));
                            }
                            b.align32();
                            i += 1;
                        }
                        scalar => {
                            vals.push(b.decode_scalar(scalar));
                            i += 1;
                        }
                    }
                }
                record(Some(block_id), vals[0], &vals[1..]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_record_bytes_and_finish_match_reference() {
        let payloads: &[(&[u64], &[u8])] = &[
            (&[], b""),
            (&[], b"dxil-ms-dx"),
            (&[0], b"dbg"),
            (&[42, 999], b"dx.op.rawBufferLoad.i32"),
            (
                &[],
                b"e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64",
            ),
        ];
        for &(prefix, bytes) in payloads {
            let mut w_new = Writer::with_capacity(16);
            w_new.enter(MODULE_BLOCK, 3);
            w_new.record_bytes(6, prefix, bytes);
            w_new.exit();
            let got = w_new.finish();

            let mut w_ref = Writer::default();
            w_ref.enter(MODULE_BLOCK, 3);
            let mut ops = prefix.to_vec();
            ops.extend(bytes.iter().map(|&b| u64::from(b)));
            w_ref.record(6, &ops);
            w_ref.exit();
            w_ref.align();
            let expected: Vec<u8> = w_ref.words.iter().flat_map(|w| w.to_le_bytes()).collect();
            assert_eq!(got, expected);
        }
    }

    #[test]
    fn primitive_type_cache_preserves_insertion_order_and_single_latches() {
        let mut m = Module::default();
        let f = m.float();
        let i32t = m.int(32);
        let i1t = m.int(1);
        let i8t = m.int(8);
        let void = m.void();
        assert_eq!(m.types, vec![TypeDef::Float, TypeDef::Int(32), TypeDef::Int(1), TypeDef::Int(8), TypeDef::Void]);
        assert_eq!(m.float(), f);
        assert_eq!(m.int(32), i32t);
        assert_eq!(m.int(1), i1t);
        assert_eq!(m.int(8), i8t);
        assert_eq!(m.void(), void);

        // Nested loop with shared latch (triggers split_shared_latches + unify_latches).
        let fty = m.func_ty(void, vec![]);
        m.ptr(fty);
        let _main = m.function("main", fty, None, true);
        let entry = m.new_block();
        let outer = m.new_block();
        let inner = m.new_block();
        let latch = m.new_block();
        let exit = m.new_block();
        let zero = m.i32(0);
        let one = m.i32(1);
        let p_outer = m.phi(outer, i32t);
        let p_inner = m.phi(inner, i32t);
        let next = m.bin(latch, Bin::Add, p_inner, one);
        let c1 = m.cmp(latch, pred::IULT, next, one);
        let c2 = m.cmp(outer, pred::EQ, p_outer, zero);
        m.terminate(entry, Term::Br(outer));
        m.terminate(outer, Term::CondBr(c2, inner, exit));
        m.terminate(inner, Term::Br(latch));
        m.terminate(latch, Term::CondBr(c1, inner, outer));
        m.terminate(exit, Term::Ret);
        m.set_phi(p_outer, vec![(zero, entry), (next, latch)]);
        m.set_phi(p_inner, vec![(p_outer, outer), (next, latch)]);

        m.single_latches();
        let bytes = m.write();
        assert!(bytes.starts_with(b"BC\xC0\xDE"));
    }

    fn collect_records(bitcode: &[u8]) -> Vec<(Option<u64>, u64, Vec<u64>)> {
        let mut out = Vec::new();
        for_each_record(bitcode, |blk, code, ops| out.push((blk, code, ops.to_vec())));
        out
    }

    #[test]
    fn define_abbrev_decodes_identically_and_shrinks_bitcode() {
        let mut m = Module::default();
        let void = m.void();
        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let f16t = m.half();
        let f32t = m.float();
        let arr_ty = m.array(16, i32t);
        let lds = m.global("tgsm", arr_ty, 3);
        let ret4 = m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let main_fty = m.func_ty(void, vec![]);
        m.ptr(main_fty);
        let _main = m.function("main", main_fty, None, true);
        let op_fty = m.func_ty(ret4, vec![i32t, i32t, i32t]);
        m.ptr(op_fty);
        let op_fn = m.function("dx.op.cbufferLoadLegacy.f32", op_fty, Some(Attr::ReadOnly), false);
        let unary_fty = m.func_ty(f32t, vec![i32t, f32t]);
        m.ptr(unary_fty);
        let unary_fn = m.function("dx.op.unary.f32", unary_fty, Some(Attr::ReadNone), false);

        let entry = m.new_block();
        let loop_bb = m.new_block();
        let exit = m.new_block();
        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let c_neg = m.int_const(i32t, -17);
        let c_lim = m.i32(16);
        let _c_half = m.f16(0x3C00);
        let _c_undef = m.undef(f32t);
        let f1 = m.f32(1.0f32.to_bits());
        let f2 = m.f32(2.0f32.to_bits());
        let f3 = m.f32(3.0f32.to_bits());
        let f4 = m.f32(4.0f32.to_bits());
        let c_agg = m.aggregate(ret4, &[f1, f2, f3, f4, c0]);
        let _const_global = m.constant_global("const_tbl", c_agg);
        let _c_i8 = m.i8(7);
        let _c_bool = m.bool(true);
        let _ = (i1t, i8t, f16t);

        let md_c6 = m.md_str("dx.shaderModel");
        let md_f8 = m.md_str("non-char6: value/with spaces!");
        let md_v = m.md_value(c0);
        let md_n = m.md_node(vec![Some(md_c6), Some(md_f8), Some(md_v), None]);
        m.named_md("dx.test", vec![md_n]);

        m.terminate(entry, Term::Br(loop_bb));
        let idx = m.phi(loop_bb, i32t);
        let acc_phi = m.phi(loop_bb, f32t);
        let mut acc = acc_phi;
        let ptr = m.element(loop_bb, lds, idx);
        let loaded = m.load(loop_bb, ptr);
        let loaded_f = m.cast(loop_bb, Cast::Bitcast, loaded, f32t);
        let op59 = m.i32(59);
        let op6 = m.i32(6);
        for k in 0..24u32 {
            let k_c = m.i32(k);
            let res = m.call(loop_bb, op_fn, vec![op59, k_c, idx]);
            let x = m.extract(loop_bb, res, k & 3);
            let u = m.call(loop_bb, unary_fn, vec![op6, x]);
            let sum = m.bin(loop_bb, Bin::Add, acc, u);
            let prod = m.bin(loop_bb, Bin::Mul, sum, loaded_f);
            let fk = m.f32((k as f32).to_bits());
            let cmp = m.cmp(loop_bb, pred::OGT, prod, fk);
            acc = m.select(loop_bb, cmp, prod, sum);
        }
        let acc_i = m.cast(loop_bb, Cast::Bitcast, acc, i32t);
        let acc_x = m.bin(loop_bb, Bin::Xor, acc_i, c_neg);
        m.store(loop_bb, ptr, acc_x);
        let _old = m.atomic(loop_bb, Rmw::Add, ptr, c1);
        let _prev = m.cmpxchg(loop_bb, ptr, c0, c1);
        let next_idx = m.bin(loop_bb, Bin::Add, idx, c1);
        let cond = m.cmp(loop_bb, pred::IULT, next_idx, c_lim);
        m.terminate(loop_bb, Term::CondBr(cond, loop_bb, exit));
        m.set_phi(idx, vec![(c0, entry), (next_idx, loop_bb)]);
        let f0 = m.f32(0.0f32.to_bits());
        m.set_phi(acc_phi, vec![(f0, entry), (acc, loop_bb)]);
        m.terminate(exit, Term::Ret);

        m.verify().expect("synthetic module must pass Gate 0 verifier");
        let raw = m.write_unabbreviated();
        let compact = m.write();
        assert_eq!(
            collect_records(&compact),
            collect_records(&raw),
            "abbreviated bitcode must decode to the exact same LLVM 3.7 records"
        );
        let saved_pct = (1.0 - (compact.len() as f64 / raw.len() as f64)) * 100.0;
        eprintln!(
            "Gate 2.4 DEFINE_ABBREV synthetic ALU+loop bitcode: {} -> {} bytes ({saved_pct:.1}% reduction)",
            raw.len(),
            compact.len()
        );
        assert!(
            saved_pct >= 30.0,
            "expected >= 30% bitcode reduction, got {saved_pct:.1}% ({} -> {} bytes)",
            raw.len(),
            compact.len()
        );
    }

    #[test]
    fn define_abbrev_validates_with_dxil_dll_across_stages_and_measures_reduction() {
        use crate::emit::validator::Validator;
        use crate::native::{ComputeIo, HwStage, MeshIo, NativeProgram, StageIo};
        use crate::{dxbc, io, ir, resource, structure};

        let empty_c = dxbc::Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        };

        let mut validator = Validator::load(Validator::default_path().as_deref())
            .expect("dxil.dll must load via LARP_DXIL");

        // 1. PS: 24 v_add_f32 / v_mul_f32 ops + exp mrt0 done + s_endpgm
        let mut ps_words: Vec<u32> = Vec::new();
        for _ in 0..12 {
            ps_words.push((0x03 << 25) | (1 << 9) | 256);
            ps_words.push((0x08 << 25) | (2 << 9) | 256);
        }
        ps_words.extend([0xF800_080F, 0x0000_0000, 0xBF81_0000]);
        let ps_native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 4,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Ps {
                inputs: Vec::new(),
                db_shader_control: 0,
                input_addr: 0,
                cb_shader_mask: 0xF,
                patches: Vec::new(),
            },
            code: ps_words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };

        // 2. VS: 24 ALU ops + exp pos0 done + s_endpgm
        let mut vs_words: Vec<u32> = Vec::new();
        for _ in 0..12 {
            vs_words.push((0x03 << 25) | (1 << 9) | 256);
            vs_words.push((0x08 << 25) | (2 << 9) | 256);
        }
        vs_words.extend([0xF800_08CF, 0x0000_0000, 0xBF81_0000]);
        let vs_native = NativeProgram {
            stage: HwStage::Vs,
            wave64: false,
            vgprs: 4,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Vs {
                inputs: Vec::new(),
                outputs: Vec::new(),
            },
            code: vs_words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };

        // 3. CS: 24 ALU ops + s_endpgm
        let mut cs_words: Vec<u32> = Vec::new();
        for _ in 0..12 {
            cs_words.push((0x03 << 25) | (1 << 9) | 256);
            cs_words.push((0x08 << 25) | (2 << 9) | 256);
        }
        cs_words.push(0xBF81_0000);
        let cs_native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 4,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo {
                rsrc2: 0,
                threads: [64, 1, 1],
            }),
            code: cs_words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };

        // 4. MS: exp pos0 + exp prim done + s_endpgm
        let ms_words: [u32; 5] = [
            0xF800_00CF,
            0x0000_0000,
            0xF800_0941,
            0x0000_0000,
            0xBF81_0000,
        ];
        let ms_native = NativeProgram {
            stage: HwStage::Ms,
            wave64: false,
            vgprs: 8,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Ms(MeshIo {
                outputs: Vec::new(),
                clip_cntl: 0,
                threads: 64,
                max_vertices: 64,
                max_primitives: 64,
                topology: 2,
                lds_bytes: 0,
            }),
            code: ms_words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };

        let stages: [(&str, NativeProgram); 4] = [
            ("PS", ps_native),
            ("VS", vs_native),
            ("CS", cs_native),
            ("MS", ms_native),
        ];

        for (label, native) in stages {
            let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            let st = structure::structure(&p).expect("structure");
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource");
            let stage_io = io::raise(&p, &native).expect("io");
            let mut sh = crate::emit::emit(&empty_c, &native, &p, &st, &stage_io, &res)
                .unwrap_or_else(|e| panic!("{label} emit failed: {e}"));
            validator
                .validate(&mut sh.dxil)
                .unwrap_or_else(|e| panic!("{label} failed dxil.dll validation: {e}"));
        }

        // 5. Realistic DXIL RayQuery CS module: verify Gate 0 + exact record identity + size reduction.
        let mut rq = Module::default();
        let void = rq.void();
        let i1t = rq.int(1);
        let i32t = rq.int(32);
        let i64t = rq.int(64);
        let main_fty = rq.func_ty(void, vec![]);
        rq.ptr(main_fty);
        let main_fn = rq.function("main", main_fty, None, true);
        let alloc_fty = rq.func_ty(i32t, vec![i32t, i32t]);
        rq.ptr(alloc_fty);
        let alloc_fn = rq.function("dx.op.allocateRayQuery", alloc_fty, Some(Attr::NoUnwind), false);
        let proceed_fty = rq.func_ty(i1t, vec![i32t, i32t]);
        rq.ptr(proceed_fty);
        let proceed_fn = rq.function("dx.op.rayQuery_Proceed", proceed_fty, Some(Attr::NoUnwind), false);
        let status_fty = rq.func_ty(i32t, vec![i32t, i32t]);
        rq.ptr(status_fty);
        let status_fn = rq.function("dx.op.rayQuery_StateScalar.i32", status_fty, Some(Attr::ReadOnly), false);
        let tid_fty = rq.func_ty(i32t, vec![i32t, i32t]);
        rq.ptr(tid_fty);
        let tid_fn = rq.function("dx.op.threadId.i32", tid_fty, Some(Attr::ReadNone), false);

        let entry = rq.new_block();
        let loop_bb = rq.new_block();
        let done_bb = rq.new_block();
        let c0 = rq.i32(0);
        let op178 = rq.i32(178);
        let op93 = rq.i32(93);
        let op184 = rq.i32(184);
        let op180 = rq.i32(180);
        let q = rq.call(entry, alloc_fn, vec![op178, c0]);
        let tid = rq.call(entry, tid_fn, vec![op93, c0]);
        rq.terminate(entry, Term::Br(loop_bb));
        let acc_phi = rq.phi(loop_bb, i32t);
        let mut acc = acc_phi;
        for k in 0..16u32 {
            let st = rq.call(loop_bb, status_fn, vec![op184, q]);
            let mixed = rq.bin(loop_bb, Bin::Add, st, tid);
            let kc = rq.i32(k);
            let shifted = rq.bin(loop_bb, Bin::Xor, mixed, kc);
            acc = rq.bin(loop_bb, Bin::Add, acc, shifted);
        }
        let more = rq.call(loop_bb, proceed_fn, vec![op180, q]);
        rq.terminate(loop_bb, Term::CondBr(more, loop_bb, done_bb));
        rq.set_phi(acc_phi, vec![(c0, entry), (acc, loop_bb)]);
        rq.terminate(done_bb, Term::Ret);

        let c1 = rq.i32(1);
        let c4 = rq.i32(4);
        let c6 = rq.i32(6);
        let c64 = rq.i32(64);
        let flags_c = rq.int_const(i64t, 1i64 << 20);
        let md_v1 = rq.md_value(c1);
        let md_v6 = rq.md_value(c6);
        let md_ver = rq.md_node(vec![Some(md_v1), Some(md_v6)]);
        rq.named_md("dx.version", vec![md_ver]);
        let md_cs = rq.md_str("cs");
        let md_sm = rq.md_node(vec![Some(md_cs), Some(md_v6), Some(md_v6)]);
        rq.named_md("dx.shaderModel", vec![md_sm]);
        let md_main_name = rq.md_str("main");
        let md_main_val = rq.md_value(main_fn);
        let md_tag_flags = rq.md_value(c0);
        let md_flags_val = rq.md_value(flags_c);
        let md_tag_threads = rq.md_value(c4);
        let md_t64 = rq.md_value(c64);
        let md_t1 = rq.md_value(c1);
        let md_threads = rq.md_node(vec![Some(md_t64), Some(md_t1), Some(md_t1)]);
        let md_props = rq.md_node(vec![
            Some(md_tag_flags),
            Some(md_flags_val),
            Some(md_tag_threads),
            Some(md_threads),
        ]);
        let md_ep = rq.md_node(vec![
            Some(md_main_val),
            Some(md_main_name),
            None,
            None,
            Some(md_props),
        ]);
        rq.named_md("dx.entryPoints", vec![md_ep]);

        rq.verify().expect("RayQuery module must pass Gate 0 verifier");
        let rq_raw = rq.write_unabbreviated();
        let rq_compact = rq.write();
        assert_eq!(collect_records(&rq_compact), collect_records(&rq_raw));

        let saved_pct = (1.0 - (rq_compact.len() as f64 / rq_raw.len() as f64)) * 100.0;
        eprintln!(
            "Gate 2.4 DEFINE_ABBREV RayQuery CS bitcode: {} -> {} bytes ({saved_pct:.1}% reduction)",
            rq_raw.len(),
            rq_compact.len()
        );
        assert!(
            saved_pct >= 25.0,
            "expected >= 25% RayQuery CS bitcode reduction, got {saved_pct:.1}%"
        );
    }
}
