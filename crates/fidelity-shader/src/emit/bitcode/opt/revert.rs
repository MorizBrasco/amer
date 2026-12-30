//! The instruction reverter, part of [`super::FOLD`]: the console compiler lowers operations the
//! RDNA 2 instruction set does not have into sequences of the instructions it does have. The
//! lowering translates those sequences one instruction at a time, so the host's compiler is handed
//! the lowered form. Each rule here recognises one such sequence by its exact shape (never by a
//! program's hash) and puts the operation it came from back, with the same result for every input.
//! A sequence that does not match exactly is left as it is.
//!
//! Ported from Bandaid 0.0.4 (`dasidk/bandaid`,
//! `crates/larp-shader/src/emit/bitcode/opt/revert.rs`, commit c42c70b), its exact rules only, to
//! this lowering's shapes: the high half of a product is the 64-bit product's (`Lower::mul_hi`),
//! the 24-bit multiplies mask their operands with a pair of shifts, and a field at bit 0 is an
//! `and`. Bandaid's waterfall rule is not here: the descriptor waterfalls it serves are taken out
//! where this translator lowers them (`resource::Waterfall`). Nothing of Bandaid's that is not
//! exact is here either.
//!
//! Rule 1, [`Module::revert_udiv`]: 32-bit unsigned divide and remainder. LLVM's AMD GPU back end
//! (`AMDGPUCodeGenPrepare.cpp`, `expandDivRem32`) and Mesa's port of it (`nir_lower_idiv.c`,
//! `emit_udiv`, two refinement steps) lower `x / y` and `x % y` to
//!
//! ```text
//! z  = fptoui((2^32 - 512) * rcp(uitofp(y)))        0x4F7FFFFE
//! z += umulh(z, -y * z)
//! q  = umulh(x, z);  r = x - q * y
//! if (r >= y) { q += 1; r -= y }                     twice
//! ```
//!
//! For `y != 0` that is the exact quotient and remainder wherever the reciprocal is the float
//! nearest to the true `1 / uitofp(y)` or the one below it. (Not for any reciprocal within one unit
//! in the last place: with the float just above the true value, the estimate is too high for 34
//! divisors between 24.6 and 104.8 million, where `uitofp` has rounded `y` down, and the quotient
//! comes out about double; `RECIPROCAL_ABOVE_FAILS` in the tests lists them. The lowering's own
//! comment in LLVM says its bound was checked on the hardware, so the console's reciprocal does not
//! do that there: its compiler emitted this for a divide, and a divide it is. That is the one thing
//! this rule takes from the compiler's side and not from a proof here.) So the divide the rule puts
//! back is what the console computes, on every host; the translated sequence is that only on a host
//! whose own reciprocal is not the float above at those divisors. For `y == 0` the sequence still
//! has a value on the console (`rcp(0) = +inf`, the conversion saturates to `0xFFFFFFFF`, both
//! steps are taken): `q = x + 1`, or `2` where `x == 0`, and `r = x`. A host divide by zero has no
//! defined value, so unless `y` is a constant the rule keeps that case behind a select, and divides
//! by `UMax(y, 1)`: a divisor a host compiler cannot take for zero.
//!
//! The console compiler's form differs from that in three places, and the rule takes all three. Its
//! multiply by the scale is the legacy one (`v_mul_legacy_f32`, `0 * anything = 0`), which the
//! lowering writes `rcp == 0 ? +0 : scale * rcp`; converted to an integer that is the plain
//! product's value for every `rcp`. Its reciprocal is `v_rcp_iflag_f32` or `v_rcp_f32`, and the
//! lowering moves the second to the float nearest `1 / f` where a rounding reads it soon after, as
//! the divide's conversion does (`Lower::rcp_rounded`): the rule matches that in full, and it is
//! the nearest reciprocal for every `y > 0` ([`Module::rv_rounded`]), so there the translated
//! sequence is the exact divide already. And where the divisor is in a scalar register, the
//! estimate is worked out in a vector register and read back with `v_readfirstlane_b32`, which the
//! lowering keeps (`WaveReadLaneFirst`; in a pixel program a helper lane keeps its own): the
//! sequence is then the divide in the lanes whose divisor is the first lane's. That is every lane
//! where they all have the same divisor, which the rule proves before it reverts such a divide
//! ([`Module::rv_lanes_agree`]); where it cannot, the divide is left. A divide whose steps the
//! console takes under a narrower EXEC than the estimate's is left too: the lowering tests each
//! step's condition with the lanes in EXEC, and the lanes outside keep the estimate, which a divide
//! does not give.
//!
//! Rule 2, [`Module::revert_clamp`]: a median of three (`Lower::med3`) whose other two operands are
//! constants, back to `FMin(FMax(x, lo), hi)`.
//!
//! Rule 3, [`Module::revert_masks_and_bounds`]: a mask of a value's low bits (the 24-bit
//! multiplies' `(x << 8) >> 8`, `v_bfe_u32 x, 0, w`'s `x & (2^w - 1)`) is the value where the value
//! is proven to fit.
//!
//! Rule 4, the same pass: the translator's own upper bound on an offset or index (`UMin(x, K)`,
//! `shader.rs` `op`, `Shader::heap_handle`) is the value where it is proven to be within the bound.
//! Not a console idiom: the bound is there so a wild console value cannot leave the host's memory;
//! where the value is proven small it does nothing.

use super::*;

/// `(2^32 - 512)` as an `f32`: the scale of the reciprocal estimate.
const RCP_SCALE: u32 = 0x4F7F_FFFE;

/// `dx.op.binary.f32` codes.
const FMAX: i64 = 35;
const FMIN: i64 = 36;
/// `dx.op.binary.i32` codes.
const UMAX: i64 = 39;
const UMIN: i64 = 40;

/// `dx.op` codes of [`Module::rv_lanes_agree`]: math of its operands alone (`FAbs` up to `Dot4`),
/// and the rest by name.
const MATH: std::ops::RangeInclusive<i64> = 6..=56;
const CREATE_HANDLE: i64 = 57;
const CBUFFER_LOAD_LEGACY: i64 = 59;
const BUFFER_LOAD: i64 = 68;
const GROUP_ID: i64 = 94;
const WAVE_READ_LANE_FIRST: i64 = 118;
const RAW_BUFFER_LOAD: i64 = 139;
const IS_HELPER_LANE: i64 = 221;
const ANNOTATE_HANDLE: i64 = 216;
const CREATE_HANDLE_FROM_BINDING: i64 = 217;
const CREATE_HANDLE_FROM_HEAP: i64 = 218;

/// How many values one range proof may look at ([`Module::rv_most`]).
const PROOF_VISITS: u32 = 1 << 14;

#[cfg(test)]
thread_local! {
    /// Sites this thread reverted: quotients, remainders, clamps, medians left for a zero bound,
    /// masks, bounds, and divides left for a divisor the lanes may not share.
    pub(crate) static SITES: std::cell::Cell<[u32; 7]> = const { std::cell::Cell::new([0; 7]) };
}

/// Counts a site of kind `n` of [`SITES`] (tests only).
fn count(_n: usize) {
    #[cfg(test)]
    SITES.with(|s| {
        let mut sites = s.get();
        sites[_n] += 1;
        s.set(sites);
    });
}

/// A tree of host minimums and maximums over one variable and constants.
#[derive(Clone, Debug)]
enum MinMax {
    /// The variable, as the float value the tree reads.
    X(V),
    K(f32),
    Min(Box<MinMax>, Box<MinMax>),
    Max(Box<MinMax>, Box<MinMax>),
}

/// The host's `FMin` / `FMax`: a NaN operand gives the other one, and -0 is below +0. (The last
/// holds on the hosts the lowering trusts with a bare `FMax` / `FMin` of two zeros,
/// `zeros_ordered`; on any other host the rules here take no zero constant, and then two zeros
/// never meet in these trees.)
fn host_min(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        b
    } else if b.is_nan() || a < b || (a == b && a.is_sign_negative()) {
        a
    } else {
        b
    }
}

fn host_max(a: f32, b: f32) -> f32 {
    if a.is_nan() {
        b
    } else if b.is_nan() || a > b || (a == b && a.is_sign_positive()) {
        a
    } else {
        b
    }
}

/// Whether this host's `FMax` / `FMin` take -0 for less than +0, as the console's do: what the
/// lowering goes by when it leaves its signed-zero fixup off (`Lower::max_min`).
fn zeros_ordered() -> bool {
    crate::emit::host_float_bits() & 1 != 0
}

impl MinMax {
    fn at(&self, x: f32) -> f32 {
        match self {
            Self::X(_) => x,
            Self::K(k) => *k,
            Self::Min(a, b) => host_min(a.at(x), b.at(x)),
            Self::Max(a, b) => host_max(a.at(x), b.at(x)),
        }
    }

    fn constants(&self, into: &mut Vec<f32>) {
        match self {
            Self::X(_) => {}
            Self::K(k) => into.push(*k),
            Self::Min(a, b) | Self::Max(a, b) => {
                a.constants(into);
                b.constants(into);
            }
        }
    }

    fn variable(&self) -> Option<V> {
        match self {
            Self::X(v) => Some(*v),
            Self::K(_) => None,
            Self::Min(a, b) | Self::Max(a, b) => a.variable().or_else(|| b.variable()),
        }
    }
}

/// The float just above `k` (finite, nonzero `k`).
fn float_above(k: f32) -> f32 {
    let bits = k.to_bits();
    f32::from_bits(if k > 0.0 { bits + 1 } else { bits - 1 })
}

/// The float just below `k` (finite, nonzero `k`).
fn float_below(k: f32) -> f32 {
    let bits = k.to_bits();
    f32::from_bits(if k > 0.0 { bits - 1 } else { bits + 1 })
}

/// The pieces of one matched divide: numerator, denominator, the first quotient estimate, the first
/// remainder, and the first-lane read of the reciprocal estimate where the lowering has one.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Div {
    x: V,
    y: V,
    q0: V,
    r0: V,
    read: Option<V>,
}

/// Which block each instruction is in, and the blocks of every loop: whether the lanes that run a
/// block together all ran another block in the same pass ([`Module::rv_lanes_agree`]).
struct Flow {
    block_of: Vec<u32>,
    loops: Vec<Vec<bool>>,
}

impl Flow {
    /// Whether every loop that holds instruction `i`'s block also holds block `at`: then the lanes
    /// that run `at` together ran `i` together, in one pass (a value made in a loop and read after
    /// it may be from another pass in each lane, where the lanes left the loop apart).
    fn same_pass(&self, i: u32, at: usize) -> bool {
        let b = self.block_of[i as usize];
        b != u32::MAX && self.loops.iter().all(|body| !body[b as usize] || body[at])
    }
}

impl Module {
    /// Every rule once, after a merge (one value has one instruction, and a lowering's shared parts
    /// are shared); whether anything changed.
    pub(super) fn revert(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let mut changed = self.revert_udiv();
        changed |= self.revert_clamp();
        changed |= self.revert_masks_and_bounds();
        changed
    }

    /// `v` behind any bitcast round trips (`bitcast(bitcast(u))` back to `u`'s own type).
    fn rv_plain(&self, mut v: V) -> V {
        loop {
            let V::Inst(i) = v else { return v };
            let Op::Cast(Cast::Bitcast, w) = self.insts[i as usize].op else {
                return v;
            };
            let V::Inst(j) = w else { return v };
            let Op::Cast(Cast::Bitcast, u) = self.insts[j as usize].op else {
                return v;
            };
            if self.type_of(u) != self.insts[i as usize].ty {
                return v;
            }
            v = u;
        }
    }

    fn rv_op(&self, v: V) -> Option<&Op> {
        match self.rv_plain(v) {
            V::Inst(i) => Some(&self.insts[i as usize].op),
            _ => None,
        }
    }

    fn rv_is_i32(&self, v: V) -> bool {
        matches!(self.types[self.type_of(v).0 as usize], TypeDef::Int(32))
    }

    fn rv_is_f32(&self, v: V) -> bool {
        matches!(self.types[self.type_of(v).0 as usize], TypeDef::Float)
    }

    /// The bits of an `f32` constant.
    pub(super) fn rv_float_bits(&self, v: V) -> Option<u32> {
        let V::Const(i) = v else { return None };
        match self.consts[i as usize] {
            (ty, Const::Float(bits)) if matches!(self.types[ty.0 as usize], TypeDef::Float) => {
                Some(bits)
            }
            _ => None,
        }
    }

    /// The module's 32-bit integer constant `k`, where it has one.
    fn rv_existing_i32(&self, k: u32) -> Option<V> {
        let ty = self.ty_i32?;
        self.const_ids
            .get(&(ty, Const::Int(i64::from(k as i32))))
            .map(|&i| V::Const(i))
    }

    /// The operands of an integer `op`, as written.
    fn rv_int_bin(&self, v: V, op: Bin) -> Option<(V, V)> {
        let v = self.rv_plain(v);
        match self.rv_op(v)? {
            &Op::Bin(o, a, b) if o == op && self.rv_is_i32(v) => {
                Some((self.rv_plain(a), self.rv_plain(b)))
            }
            _ => None,
        }
    }

    /// `a` where `v` is `a + 1` in either order.
    fn rv_plus_one(&self, v: V) -> Option<V> {
        let (a, b) = self.rv_int_bin(v, Bin::Add)?;
        match (self.int_value(a), self.int_value(b)) {
            (Some(1), None) => Some(b),
            (None, Some(1)) => Some(a),
            _ => None,
        }
    }

    /// The operands of the unsigned high half of a 32 x 32-bit product, as `Lower::mul_hi` writes
    /// it: `trunc(lshr(mul(zext a, zext b), 32))` in 64 bits. An operand that is a constant was
    /// folded to a 64-bit one; it is given as the module's 32-bit constant of the same value (a
    /// constant numerator is also an operand of the first remainder, in 32 bits).
    fn rv_umulh(&self, v: V) -> Option<(V, V)> {
        let v = self.rv_plain(v);
        let V::Inst(i) = v else { return None };
        let Op::Cast(Cast::Trunc, high) = self.insts[i as usize].op else {
            return None;
        };
        if !self.rv_is_i32(v) {
            return None;
        }
        let V::Inst(h) = high else { return None };
        let Op::Bin(Bin::LShr, product, by) = self.insts[h as usize].op else {
            return None;
        };
        if !matches!(
            self.types[self.insts[h as usize].ty.0 as usize],
            TypeDef::Int(64)
        ) || self.int_k(by) != Some((64, 32))
        {
            return None;
        }
        let V::Inst(p) = product else { return None };
        let Op::Bin(Bin::Mul, a, b) = self.insts[p as usize].op else {
            return None;
        };
        let operand = |x: V| -> Option<V> {
            if let Some((64, k)) = self.int_k(x) {
                return u32::try_from(k).ok().and_then(|k| self.rv_existing_i32(k));
            }
            let V::Inst(xi) = x else { return None };
            let Op::Cast(Cast::ZExt, y) = self.insts[xi as usize].op else {
                return None;
            };
            self.rv_is_i32(y).then(|| self.rv_plain(y))
        };
        Some((operand(a)?, operand(b)?))
    }

    fn rv_select(&self, v: V) -> Option<(V, V, V)> {
        match self.rv_op(v)? {
            &Op::Select(c, t, f) => Some((c, self.rv_plain(t), self.rv_plain(f))),
            _ => None,
        }
    }

    /// Whether `c` is `y <= r`, unsigned, in either spelling.
    fn rv_is_ule(&self, c: V, y: V, r: V) -> bool {
        let Some(&Op::Cmp(p, a, b)) = self.rv_op(c) else {
            return false;
        };
        let (a, b) = (self.rv_plain(a), self.rv_plain(b));
        (p == pred::IULE && a == y && b == r) || (p == pred::IUGE && a == r && b == y)
    }

    /// `(y, read)` where `z` is the refined reciprocal estimate of `y`: `z0 + umulh(z0, -y * z0)`
    /// with `z0 = fptoui(RCP_SCALE * (1.0 / uitofp(y)))`, or with `z0` the first lane's of that
    /// (`read`, `v_readfirstlane_b32`: the scalar form of the divide works out the estimate in a
    /// vector register and reads it back). `-y` is `0 - y`, or `~w` where `y` is `w + 1`.
    fn rv_reciprocal(&self, z: V) -> Option<(V, Option<V>)> {
        let (a, b) = self.rv_int_bin(z, Bin::Add)?;
        [(a, b), (b, a)].into_iter().find_map(|(z0, h)| {
            let (e, read) = self.rv_first_lane(z0);
            let &Op::Cast(Cast::FpToUi, scaled) = self.rv_op(e)? else {
                return None;
            };
            if !self.rv_is_i32(e) {
                return None;
            }
            // h = umulh(z0, t), t = -y * z0
            let (h0, h1) = self.rv_umulh(h)?;
            let t = if h0 == z0 {
                h1
            } else if h1 == z0 {
                h0
            } else {
                return None;
            };
            let (t0, t1) = self.rv_int_bin(t, Bin::Mul)?;
            let neg = if t0 == z0 {
                t1
            } else if t1 == z0 {
                t0
            } else {
                return None;
            };
            // scaled = RCP_SCALE * rcp, rcp = 1.0 / uitofp(y)
            let rcp = self.rv_unscaled(scaled)?;
            let f = self.rv_reciprocal_of(rcp)?;
            let &Op::Cast(Cast::UiToFp, of) = self.rv_op(f)? else {
                return None;
            };
            let y = self.rv_plain(of);
            (self.rv_is_i32(y) && self.rv_negates(neg, y)).then_some((y, read))
        })
    }

    /// Whether `neg` is `-y`: `0 - y`, or `~w` where `y` is `w + 1` (the console compiler's form
    /// for a divisor it has as one more than another value; `~w = -w - 1`).
    fn rv_negates(&self, neg: V, y: V) -> bool {
        if let Some((zero, of)) = self.rv_int_bin(neg, Bin::Sub)
            && self.int_value(zero) == Some(0)
        {
            return of == y;
        }
        self.rv_bin_k(neg, Bin::Xor, u32::MAX)
            .is_some_and(|w| self.rv_bin_k(y, Bin::Add, 1) == Some(w))
    }

    /// `(v, None)`, or `(u, Some(read))` where `v` is the first lane's `u` as the lowering reads
    /// it: `read = WaveReadLaneFirst(u)`, or in a pixel program `select(IsHelperLane(), u, read)`
    /// (a helper lane keeps its own value, `Lower::helper_reads_own`).
    fn rv_first_lane(&self, v: V) -> (V, Option<V>) {
        let v = self.rv_plain(v);
        let read_of = |r: V| match self.rv_dx(r, "dx.op.waveReadLaneFirst.i32") {
            Some((WAVE_READ_LANE_FIRST, &[u])) => Some(self.rv_plain(u)),
            _ => None,
        };
        if let Some(u) = read_of(v) {
            return (u, Some(v));
        }
        if let Some((c, own, first)) = self.rv_select(v)
            && matches!(
                self.rv_dx(c, "dx.op.isHelperLane.i1"),
                Some((IS_HELPER_LANE, []))
            )
            && read_of(first) == Some(own)
        {
            return (own, Some(first));
        }
        (v, None)
    }

    /// `rcp` where `scaled` is `RCP_SCALE * rcp`, plain or as the lowering writes the console's
    /// legacy multiply (`v_mul_legacy_f32`, `Lower::legacy_mul`): `rcp == 0 ? +0 : RCP_SCALE *
    /// rcp`, the test of the constant folded away. The estimate is the product converted to an
    /// integer, and there the two are the same: where `rcp` compares equal to zero (a zero, or a
    /// denormal where the host's compare flushes it) the product is a zero or of a size below
    /// 2^-94, and either converts to 0, as +0 does.
    fn rv_unscaled(&self, scaled: V) -> Option<V> {
        let scaled = self.rv_plain(scaled);
        if !self.rv_is_f32(scaled) {
            return None;
        }
        let product = |p: V| -> Option<V> {
            let &Op::Bin(Bin::Mul, s0, s1) = self.rv_op(p)? else {
                return None;
            };
            let (s0, s1) = (self.rv_plain(s0), self.rv_plain(s1));
            match (self.rv_float_bits(s0), self.rv_float_bits(s1)) {
                (Some(RCP_SCALE), None) => Some(s1),
                (None, Some(RCP_SCALE)) => Some(s0),
                _ => None,
            }
        };
        if let Some(rcp) = product(scaled) {
            return Some(rcp);
        }
        let (c, zero, p) = self.rv_select(scaled)?;
        let rcp = product(p)?;
        let &Op::Cmp(pred::OEQ, a, b) = self.rv_op(c)? else {
            return None;
        };
        let (a, b) = (self.rv_plain(a), self.rv_plain(b));
        let tested = match (self.rv_float_bits(a), self.rv_float_bits(b)) {
            (None, Some(0)) => a,
            (Some(0), None) => b,
            _ => return None,
        };
        (self.rv_float_bits(zero) == Some(0) && tested == rcp).then_some(rcp)
    }

    /// `f` where `rcp` is the console's `1.0 / f` as the lowering writes `v_rcp_iflag_f32` and
    /// `v_rcp_f32`: the plain float divide, or, for `v_rcp_f32` where a rounding reads the
    /// reciprocal soon after (as the divide's conversion does), that divide moved to the float
    /// nearest `1 / f` ([`Module::rv_rounded`]).
    fn rv_reciprocal_of(&self, rcp: V) -> Option<V> {
        let rcp = self.rv_plain(rcp);
        if !self.rv_is_f32(rcp) {
            return None;
        }
        self.rv_one_over(rcp).or_else(|| self.rv_rounded(rcp))
    }

    /// `f` where `r` is the float divide `1.0 / f`.
    fn rv_one_over(&self, r: V) -> Option<V> {
        // The float divide shares its code with `SDiv`.
        let &Op::Bin(Bin::SDiv, one, f) = self.rv_op(r)? else {
            return None;
        };
        (self.rv_is_f32(r) && self.rv_float_bits(self.rv_plain(one)) == Some(1.0f32.to_bits()))
            .then_some(self.rv_plain(f))
    }

    /// `a` where `v` is the 32-bit `op(a, k)`, or `op(k, a)` for an `op` that commutes.
    fn rv_bin_k(&self, v: V, op: Bin, k: u32) -> Option<V> {
        let (a, b) = self.rv_int_bin(v, op)?;
        let is_k = |x: V| self.int_k(x) == Some((32, u64::from(k)));
        if is_k(b) {
            Some(a)
        } else if is_k(a) && matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor) {
            Some(b)
        } else {
            None
        }
    }

    /// The other factor where `v` is the 32-bit product `of * b` or `b * of`.
    fn rv_other_factor(&self, v: V, of: V) -> Option<V> {
        let (a, b) = self.rv_int_bin(v, Bin::Mul)?;
        if a == of {
            Some(b)
        } else if b == of {
            Some(a)
        } else {
            None
        }
    }

    /// `f` where `rcp` is `Lower::rcp_rounded` of `f` and `r = 1.0 / f`, matched operation by
    /// operation. With `ab` and `r0` the bits of `f` and `r`, `m(v) = (v & 0x7FFFFF) | 0x800000`
    /// and `ma = m(ab)`:
    ///
    /// ```text
    /// inv = (r0 & 0x7FFFFFFF) as f32 * (ab & 0x7F800000) as f32 * 2^-23
    /// rb  = r0 - fptosi(round_ne(sitofp(ma * m(r0)) * inv));  d2 = (ma * m(rb)) << 1
    /// rcp = ((ab >> 23 & 0xFF) - 1 <= 250 ? rb - (d2 > ma) + (d2 < 0 - ma) : r0) as f32
    /// ```
    ///
    /// That is the float nearest `1 / f` where `f`'s exponent field is 1 to 251 and `r` is within a
    /// few units in the last place of it (`rcp_rounded_bits` in `lower.rs` is the same on the CPU,
    /// tested against the nearest reciprocal), and `r` elsewhere. The divide's `f` is `uitofp(y)`:
    /// for `y > 0` its exponent field is 127 to 159, so it has the nearest reciprocal; for `y == 0`
    /// it has `r`, `1.0 / +0`, as in the plain form.
    fn rv_rounded(&self, rcp: V) -> Option<V> {
        let V::Inst(i) = rcp else { return None };
        let Op::Cast(Cast::Bitcast, s) = self.insts[i as usize].op else {
            return None;
        };
        if !self.rv_is_i32(s) {
            return None;
        }
        let (normal, fixed, r0) = self.rv_select(s)?;
        let f = self.rv_one_over(self.rv_bits(r0))?;
        if !self.rv_is_i32(r0) {
            return None;
        }
        let is_ab = |v: V| self.rv_is_i32(v) && self.rv_bits(v) == f;
        let mantissa = |v: V| -> Option<V> {
            let low = self.rv_bin_k(v, Bin::Or, 0x80_0000)?;
            self.rv_bin_k(low, Bin::And, 0x7F_FFFF)
        };
        // normal: (ab >> 23 & 0xFF) - 1 <= 250, unsigned
        let &Op::Cmp(p, a, b) = self.rv_op(normal)? else {
            return None;
        };
        let (a, b) = (self.rv_plain(a), self.rv_plain(b));
        let top = |v: V| self.int_k(v) == Some((32, 250));
        let e1 = match p {
            pred::IULE if top(b) => a,
            pred::IUGE if top(a) => b,
            _ => return None,
        };
        let e = self.rv_bin_k(e1, Bin::Sub, 1)?;
        let field = self.rv_bin_k(e, Bin::And, 0xFF)?;
        if !is_ab(self.rv_bin_k(field, Bin::LShr, 23)?) {
            return None;
        }
        // fixed = rb - (d2 > ma) + (d2 < 0 - ma), each test as `select(c, 1, 0)`
        let flag = |v: V| -> Option<V> {
            let (c, one, zero) = self.rv_select(v)?;
            (self.rv_is_i32(v)
                && self.int_k(one) == Some((32, 1))
                && self.int_k(zero) == Some((32, 0)))
            .then_some(c)
        };
        // `(a, b)` where `c` is `a > b`, signed, in either spelling
        let above = |c: V| -> Option<(V, V)> {
            let &Op::Cmp(p, a, b) = self.rv_op(c)? else {
                return None;
            };
            let (a, b) = (self.rv_plain(a), self.rv_plain(b));
            match p {
                pred::SGT => Some((a, b)),
                pred::SLT => Some((b, a)),
                _ => None,
            }
        };
        let (s0, s1) = self.rv_int_bin(fixed, Bin::Add)?;
        let (less, up) = [(s0, s1), (s1, s0)]
            .into_iter()
            .find(|&(less, up)| self.rv_int_bin(less, Bin::Sub).is_some() && flag(up).is_some())?;
        let (rb, down) = self.rv_int_bin(less, Bin::Sub)?;
        let (d2, ma) = above(flag(down)?)?;
        let (nma, d2_up) = above(flag(up)?)?;
        if d2_up != d2 {
            return None;
        }
        let (zero, nma_of) = self.rv_int_bin(nma, Bin::Sub)?;
        if self.int_k(zero) != Some((32, 0)) || nma_of != ma || !is_ab(mantissa(ma)?) {
            return None;
        }
        // d2 = (ma * m(rb)) << 1
        let product = self.rv_bin_k(d2, Bin::Shl, 1)?;
        if mantissa(self.rv_other_factor(product, ma)?)? != rb {
            return None;
        }
        // rb = r0 - fptosi(round_ne(sitofp(ma * m(r0)) * inv))
        let (from, off) = self.rv_int_bin(rb, Bin::Sub)?;
        if from != r0 {
            return None;
        }
        let &Op::Cast(Cast::FpToSi, rounded) = self.rv_op(off)? else {
            return None;
        };
        let Some((26, &[scaled])) = self.rv_dx(self.rv_plain(rounded), "dx.op.unary.f32") else {
            return None;
        };
        let scaled = self.rv_plain(scaled);
        let V::Inst(si) = scaled else { return None };
        let Op::Bin(Bin::Mul, s0, s1) = self.insts[si as usize].op else {
            return None;
        };
        let distance = |v: V| -> bool {
            let Some(&Op::Cast(Cast::SiToFp, d)) = self.rv_op(v) else {
                return false;
            };
            self.rv_other_factor(d, ma)
                .and_then(mantissa)
                .is_some_and(|m| m == r0)
        };
        let (s0, s1) = (self.rv_plain(s0), self.rv_plain(s1));
        let inv = if distance(s0) {
            s1
        } else if distance(s1) {
            s0
        } else {
            return None;
        };
        // inv = (r0 & 0x7FFFFFFF) as f32 * (ab & 0x7F800000) as f32 * 2^-23
        let V::Inst(ii) = inv else { return None };
        let Op::Bin(Bin::Mul, i0, i1) = self.insts[ii as usize].op else {
            return None;
        };
        let (i0, i1) = (self.rv_plain(i0), self.rv_plain(i1));
        let both = match (self.rv_float_bits(i0), self.rv_float_bits(i1)) {
            (None, Some(0x3400_0000)) => i0,
            (Some(0x3400_0000), None) => i1,
            _ => return None,
        };
        let V::Inst(bi) = both else { return None };
        let Op::Bin(Bin::Mul, b0, b1) = self.insts[bi as usize].op else {
            return None;
        };
        let bits_of = |v: V, k: u32| -> Option<V> {
            let v = self.rv_plain(v);
            let V::Inst(vi) = v else { return None };
            let Op::Cast(Cast::Bitcast, w) = self.insts[vi as usize].op else {
                return None;
            };
            self.rv_bin_k(w, Bin::And, k)
        };
        let factors = [b0, b1].map(|v| (bits_of(v, 0x7FFF_FFFF), bits_of(v, 0x7F80_0000)));
        let ok = |(abs, _): (Option<V>, Option<V>), (_, exp): (Option<V>, Option<V>)| {
            abs == Some(r0) && exp.is_some_and(is_ab)
        };
        let typed =
            [rcp, inv, both, scaled].iter().all(|&v| self.rv_is_f32(v)) && self.rv_is_i32(off);
        (typed && (ok(factors[0], factors[1]) || ok(factors[1], factors[0]))).then_some(f)
    }

    /// `(x, y, read)` where `q0` is the first quotient estimate `umulh(x, reciprocal(y))`.
    fn rv_estimate(&self, q0: V) -> Option<(V, V, Option<V>)> {
        let (a, b) = self.rv_umulh(q0)?;
        [(a, b), (b, a)]
            .into_iter()
            .find_map(|(x, z)| self.rv_reciprocal(z).map(|(y, read)| (x, y, read)))
            .filter(|&(x, ..)| self.rv_is_i32(x))
    }

    /// The divide whose first remainder `r0 = x - q0 * y` is `r0`.
    fn rv_first_remainder(&self, r0: V) -> Option<Div> {
        let r0 = self.rv_plain(r0);
        let (x, p) = self.rv_int_bin(r0, Bin::Sub)?;
        let (p0, p1) = self.rv_int_bin(p, Bin::Mul)?;
        [(p0, p1), (p1, p0)].into_iter().find_map(|(q0, y)| {
            let (ex, ey, read) = self.rv_estimate(q0)?;
            (ex == x && ey == y).then_some(Div { x, y, q0, r0, read })
        })
    }

    /// The divide whose remainder after one step, `r0 >= y ? r0 - y : r0`, is `r1`.
    fn rv_second_remainder(&self, r1: V) -> Option<Div> {
        let (c, taken, r0) = self.rv_select(r1)?;
        let d = self.rv_first_remainder(r0)?;
        (self.rv_int_bin(taken, Bin::Sub)? == (d.r0, d.y) && self.rv_is_ule(c, d.y, d.r0))
            .then_some(d)
    }

    /// The divide whose quotient after one step, `r0 >= y ? q0 + 1 : q0`, is `q1`.
    fn rv_second_quotient(&self, q1: V) -> Option<Div> {
        let (c, taken, q0) = self.rv_select(q1)?;
        if self.rv_plus_one(taken)? != q0 {
            return None;
        }
        let (x, y, read) = self.rv_estimate(q0)?;
        // The condition names the first remainder.
        let &Op::Cmp(p, a, b) = self.rv_op(c)? else {
            return None;
        };
        let (a, b) = (self.rv_plain(a), self.rv_plain(b));
        let r0 = match p {
            pred::IULE if a == y => b,
            pred::IUGE if b == y => a,
            _ => return None,
        };
        let d = self.rv_first_remainder(r0)?;
        (d == Div {
            x,
            y,
            q0,
            r0: d.r0,
            read,
        })
        .then_some(d)
    }

    /// The second step's condition `y <= r1`, with `r1` the remainder after the first step of `d`.
    fn rv_second_step(&self, c: V, d: Div) -> Option<V> {
        let &Op::Cmp(p, a, b) = self.rv_op(c)? else {
            return None;
        };
        let (a, b) = (self.rv_plain(a), self.rv_plain(b));
        let r1 = match p {
            pred::IULE if a == d.y => b,
            pred::IUGE if b == d.y => a,
            _ => return None,
        };
        (self.rv_second_remainder(r1)? == d).then_some(r1)
    }

    /// `(divide, true)` where `v` is the final quotient of a reciprocal divide, `(divide, false)`
    /// where it is the final remainder.
    fn rv_divide(&self, v: V) -> Option<(Div, bool)> {
        let (c, taken, kept) = self.rv_select(v)?;
        if let Some(q1) = self.rv_plus_one(taken).filter(|&q1| q1 == kept) {
            let d = self.rv_second_quotient(q1)?;
            self.rv_second_step(c, d)?;
            return Some((d, true));
        }
        let d = self.rv_second_remainder(kept)?;
        let r1 = self.rv_second_step(c, d)?;
        (r1 == kept && self.rv_int_bin(taken, Bin::Sub)? == (r1, d.y)).then_some((d, false))
    }

    /// Puts `ty op` before position `*pos` of `block` and moves `*pos` past it.
    fn rv_insert(&mut self, block: usize, pos: &mut usize, ty: Ty, op: Op) -> V {
        let id = self.insts.len() as u32;
        self.insts.push(Inst { ty, op });
        self.blocks[block].body.insert(*pos, id);
        *pos += 1;
        V::Inst(id)
    }

    /// The [`Flow`] of the module: a loop is the blocks of a back edge `b -> h` (`h` dominates `b`)
    /// that reach `b` without passing `h`, and `h`.
    fn rv_flow(&self) -> Flow {
        let mut block_of = vec![u32::MAX; self.insts.len()];
        for (b, block) in self.blocks.iter().enumerate() {
            for &i in block.phis.iter().chain(&block.body) {
                block_of[i as usize] = b as u32;
            }
        }
        let tree = self.dominator_tree();
        let n = self.blocks.len();
        // When the walk of the dominator tree enters and leaves each block: `a` dominates `b`
        // where `b`'s span lies within `a`'s.
        let (mut enter, mut leave) = (vec![usize::MAX; n], vec![0; n]);
        let mut clock = 1;
        enter[0] = 0;
        let mut stack = vec![(0usize, 0usize)];
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match tree.children[b].get(k) {
                Some(&c) => {
                    enter[c] = clock;
                    clock += 1;
                    stack.push((c, 0));
                }
                None => {
                    leave[b] = clock;
                    clock += 1;
                    stack.pop();
                }
            }
        }
        let dominates = |a: usize, b: usize| {
            enter[a] != usize::MAX
                && enter[b] != usize::MAX
                && enter[a] <= enter[b]
                && leave[b] <= leave[a]
        };
        let mut loops = Vec::new();
        for &b in &tree.order {
            for &h in successors(self.blocks[b].term).iter() {
                if !dominates(h, b) {
                    continue;
                }
                let mut body = vec![false; n];
                body[h] = true;
                let mut work = vec![b];
                while let Some(x) = work.pop() {
                    if !std::mem::replace(&mut body[x], true) {
                        work.extend(tree.preds[x].iter().copied());
                    }
                }
                loops.push(body);
            }
        }
        Flow { block_of, loops }
    }

    /// Whether every lane that runs block `at` together with others has the same `v` as they do:
    /// `v` is made of constants and of values that are the same in every such lane. Those are what
    /// the whole thread group has (its group's ID, a constant buffer's row at such a row, a
    /// descriptor made of such values: what no pass of a loop changes), and what every lane that
    /// ran one instruction together got from it (the first lane's value, a buffer read at such an
    /// address), where every lane that runs `at` together ran that instruction in the same pass.
    /// What a lane has of its own (its ID, an input, a join of values from the lanes' own paths, a
    /// read of memory of its own) is never such a value.
    fn rv_lanes_agree(&self, v: V, at: usize, flow: &Flow) -> bool {
        let mut seen = vec![false; self.insts.len()];
        let mut visits = 0u32;
        let mut work = vec![v];
        while let Some(v) = work.pop() {
            let i = match v {
                V::Const(_) => continue,
                V::Inst(i) => i,
                _ => return false,
            };
            if std::mem::replace(&mut seen[i as usize], true) {
                continue;
            }
            visits += 1;
            if visits > PROOF_VISITS {
                return false;
            }
            match &self.insts[i as usize].op {
                Op::Bin(_, a, b) | Op::Cmp(_, a, b) => work.extend([*a, *b]),
                Op::Cast(_, a) | Op::Extract(a, _) => work.push(*a),
                Op::Select(c, a, b) => work.extend([*c, *a, *b]),
                Op::Call(f, args) if self.funcs[*f as usize].name.starts_with("dx.op.") => {
                    let Some(code) = args.first().and_then(|&k| self.int_value(k)) else {
                        return false;
                    };
                    match code {
                        GROUP_ID => {}
                        WAVE_READ_LANE_FIRST if flow.same_pass(i, at) => {}
                        RAW_BUFFER_LOAD | BUFFER_LOAD if flow.same_pass(i, at) => {
                            work.extend_from_slice(&args[1..])
                        }
                        CREATE_HANDLE
                        | CBUFFER_LOAD_LEGACY
                        | ANNOTATE_HANDLE
                        | CREATE_HANDLE_FROM_BINDING
                        | CREATE_HANDLE_FROM_HEAP => work.extend_from_slice(&args[1..]),
                        code if MATH.contains(&code) => work.extend_from_slice(&args[1..]),
                        _ => return false,
                    }
                }
                _ => return false,
            }
        }
        true
    }

    /// Rule 1: every final quotient and remainder of a reciprocal divide becomes `udiv` / `urem`.
    pub(super) fn revert_udiv(&mut self) -> bool {
        let scale = (0..self.consts.len() as u32)
            .any(|k| self.rv_float_bits(V::Const(k)) == Some(RCP_SCALE));
        if !scale || self.blocks.is_empty() {
            return false;
        }
        let reached = self.reached();
        let mut flow: Option<Flow> = None;
        let mut plans: Vec<(usize, u32, Div, bool)> = Vec::new();
        for (b, block) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &block.body {
                if !matches!(self.insts[i as usize].op, Op::Select(..))
                    || !self.rv_is_i32(V::Inst(i))
                {
                    continue;
                }
                let Some((d, quotient)) = self.rv_divide(V::Inst(i)) else {
                    continue;
                };
                if self.int_value(d.y) == Some(0) {
                    continue;
                }
                // With the estimate read from the first lane, the sequence is the divide in the
                // lanes whose divisor is the first lane's: all of them, where they share it.
                if let Some(V::Inst(read)) = d.read {
                    let flow = flow.get_or_insert_with(|| self.rv_flow());
                    let at = flow.block_of[read as usize];
                    if at == u32::MAX || !self.rv_lanes_agree(d.y, at as usize, flow) {
                        count(6);
                        continue;
                    }
                }
                plans.push((b, i, d, quotient));
            }
        }
        if plans.is_empty() {
            return false;
        }
        let (i1, i32t) = (self.int(1), self.int(32));
        let (zero, one, two) = (self.i32(0), self.i32(1), self.i32(2));
        // UMax.
        let umax_ty = self.func_ty(i32t, vec![i32t; 3]);
        self.ptr(umax_ty);
        let V::Func(umax) = self.function("dx.op.binary.i32", umax_ty, Some(Attr::ReadNone), false)
        else {
            return false;
        };
        let umax_code = self.i32(UMAX as u32);
        for &(b, i, d, quotient) in &plans {
            let op = if quotient { Bin::UDiv } else { Bin::URem };
            count(if quotient { 0 } else { 1 });
            if self.int_value(d.y).is_some() {
                self.insts[i as usize].op = Op::Bin(op, d.x, d.y);
                continue;
            }
            let Some(mut pos) = self.blocks[b].body.iter().position(|&at| at == i) else {
                continue;
            };
            let by_zero = self.rv_insert(b, &mut pos, i1, Op::Cmp(pred::EQ, d.y, zero));
            let safe = self.rv_insert(b, &mut pos, i32t, Op::Call(umax, vec![umax_code, d.y, one]));
            let divided = self.rv_insert(b, &mut pos, i32t, Op::Bin(op, d.x, safe));
            // The console's value for a zero divisor.
            let console = if quotient {
                let none = self.rv_insert(b, &mut pos, i1, Op::Cmp(pred::EQ, d.x, zero));
                let next = self.rv_insert(b, &mut pos, i32t, Op::Bin(Bin::Add, d.x, one));
                self.rv_insert(b, &mut pos, i32t, Op::Select(none, two, next))
            } else {
                d.x
            };
            self.insts[i as usize].op = Op::Select(by_zero, console, divided);
        }
        true
    }

    /// `v` behind every bitcast between 32-bit types: the value whose bits `v` has.
    pub(super) fn rv_bits(&self, mut v: V) -> V {
        loop {
            let V::Inst(i) = v else { return v };
            let Op::Cast(Cast::Bitcast, u) = self.insts[i as usize].op else {
                return v;
            };
            let both = [self.insts[i as usize].ty, self.type_of(u)]
                .iter()
                .all(|t| matches!(self.types[t.0 as usize], TypeDef::Int(32) | TypeDef::Float));
            if !both {
                return v;
            }
            v = u;
        }
    }

    /// The code and operands of a call of the `dx.op` function `name`.
    pub(super) fn rv_dx(&self, v: V, name: &str) -> Option<(i64, &[V])> {
        let V::Inst(i) = v else { return None };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        if self
            .funcs
            .get(*f as usize)
            .is_none_or(|func| func.name != name)
        {
            return None;
        }
        Some((self.int_value(*args.first()?)?, &args[1..]))
    }

    /// The value whose bits `c` tests for a NaN: `(bits & 0x7FFFFFFF) > 0x7F800000`
    /// (`Lower::is_nan_f32`), or the host's `IsNaN`.
    pub(super) fn rv_nan_test(&self, c: V) -> Option<V> {
        if let Some((8, [f])) = self.rv_dx(c, "dx.op.isSpecialFloat.f32") {
            return Some(self.rv_bits(*f));
        }
        let V::Inst(i) = c else { return None };
        let Op::Cmp(pred::IUGT, abs, inf) = self.insts[i as usize].op else {
            return None;
        };
        if self.int_value(inf) != Some(0x7F80_0000) {
            return None;
        }
        let V::Inst(a) = abs else { return None };
        let Op::Bin(Bin::And, l, r) = self.insts[a as usize].op else {
            return None;
        };
        match (self.int_value(l), self.int_value(r)) {
            (None, Some(0x7FFF_FFFF)) => Some(self.rv_bits(l)),
            (Some(0x7FFF_FFFF), None) => Some(self.rv_bits(r)),
            _ => None,
        }
    }

    /// `v` as a tree of host minimums and maximums over the value with the bits of `x` and
    /// constants that are not NaN, nor a zero unless `zeros`.
    fn rv_min_max(&self, v: V, x: V, depth: u8, zeros: bool) -> Option<MinMax> {
        if !self.rv_is_f32(v) {
            return None;
        }
        if let Some(bits) = self.rv_float_bits(v) {
            let k = f32::from_bits(bits);
            return (!k.is_nan() && (zeros || k != 0.0)).then_some(MinMax::K(k));
        }
        if self.rv_bits(v) == x {
            return Some(MinMax::X(v));
        }
        let (code, [a, b]) = self.rv_dx(v, "dx.op.binary.f32")? else {
            return None;
        };
        if depth == 0 || (code != FMIN && code != FMAX) {
            return None;
        }
        let (a, b) = (
            self.rv_min_max(*a, x, depth - 1, zeros)?,
            self.rv_min_max(*b, x, depth - 1, zeros)?,
        );
        Some(if code == FMIN {
            MinMax::Min(Box::new(a), Box::new(b))
        } else {
            MinMax::Max(Box::new(a), Box::new(b))
        })
    }

    /// `(x, lo, hi)` where the select `v` is `clamp(x, lo, hi)` with a NaN `x` giving `lo`: its
    /// condition tests `x` for a NaN, both arms are min/max trees over `x` and constants, and the
    /// trees are shown to be that clamp. A tree of minimums and maximums of `x` and constants is,
    /// between two neighbouring constants, either `x` or one constant; so it equals the clamp
    /// everywhere once it equals it at every constant, at one value inside each gap and beyond the
    /// outermost constants. Zero constants are taken only on a host whose minimum and maximum order
    /// -0 below +0 ([`zeros_ordered`]), and then both zeros are among the values compared; on
    /// another host they are refused (`Err(true)`): it orders the two zeros as it likes, so two
    /// spellings of one clamp may differ in a zero's sign.
    fn rv_clamp(&self, v: V) -> Result<(V, f32, f32), bool> {
        let V::Inst(i) = v else { return Err(false) };
        let Op::Select(c, nan_arm, arm) = self.insts[i as usize].op else {
            return Err(false);
        };
        if !self.rv_is_f32(v) {
            return Err(false);
        }
        let x = self.rv_nan_test(c).ok_or(false)?;
        let zero_bound = |v: V| {
            self.rv_float_bits(v)
                .is_some_and(|bits| bits & 0x7FFF_FFFF == 0)
        };
        let zeros = zeros_ordered();
        let (Some(of_nan), Some(tree)) = (
            self.rv_min_max(nan_arm, x, 6, zeros),
            self.rv_min_max(arm, x, 6, zeros),
        ) else {
            // Told apart for the count: a tree that only a zero constant keeps from matching.
            let mut zero = false;
            let mut work = vec![nan_arm, arm];
            let mut budget = 64;
            while let Some(v) = work.pop() {
                budget -= 1;
                if budget == 0 {
                    break;
                }
                zero |= zero_bound(v);
                if let Some((FMIN | FMAX, [a, b])) = self.rv_dx(v, "dx.op.binary.f32") {
                    work.extend([*a, *b]);
                }
            }
            return Err(zero && !zeros);
        };
        let variable = tree.variable().ok_or(false)?;
        let (lo, hi) = (tree.at(f32::NEG_INFINITY), tree.at(f32::INFINITY));
        if !(lo.is_finite() && hi.is_finite() && lo <= hi)
            || of_nan.at(f32::NAN).to_bits() != lo.to_bits()
        {
            return Err(false);
        }
        let mut points = vec![
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::MAX,
            f32::MIN,
            0.0,
            -0.0,
            f32::MIN_POSITIVE,
            -f32::MIN_POSITIVE,
            f32::from_bits(1),
            f32::from_bits(0x8000_0001),
            1.0,
            -1.0,
        ];
        let mut constants = Vec::new();
        tree.constants(&mut constants);
        for k in constants {
            // The floats next to a zero are among the points already.
            if k.is_finite() && k != 0.0 {
                points.extend([k, float_above(k), float_below(k)]);
            }
        }
        let clamp = |x: f32| host_min(host_max(x, lo), hi);
        points
            .iter()
            .all(|&p| tree.at(p).to_bits() == clamp(p).to_bits())
            .then_some((variable, lo, hi))
            .ok_or(false)
    }

    /// Rule 2: `select(isnan(x), ..min/max.., ..min/max..)` that is a clamp becomes
    /// `FMin(FMax(x, lo), hi)`.
    pub(super) fn revert_clamp(&mut self) -> bool {
        let Some(binary) = self.funcs.iter().position(|f| f.name == "dx.op.binary.f32") else {
            return false;
        };
        if self.blocks.is_empty() {
            return false;
        }
        let reached = self.reached();
        let mut plans: Vec<(usize, u32, V, f32, f32)> = Vec::new();
        for (b, block) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &block.body {
                if !matches!(self.insts[i as usize].op, Op::Select(..)) {
                    continue;
                }
                match self.rv_clamp(V::Inst(i)) {
                    Ok((x, lo, hi)) => plans.push((b, i, x, lo, hi)),
                    Err(true) => count(3),
                    Err(false) => {}
                }
            }
        }
        if plans.is_empty() {
            return false;
        }
        let f32t = self.float();
        let (max, min) = (self.i32(FMAX as u32), self.i32(FMIN as u32));
        for &(b, i, x, lo, hi) in &plans {
            let Some(mut pos) = self.blocks[b].body.iter().position(|&at| at == i) else {
                continue;
            };
            let (lo, hi) = (self.f32(lo.to_bits()), self.f32(hi.to_bits()));
            let raised =
                self.rv_insert(b, &mut pos, f32t, Op::Call(binary as u32, vec![max, x, lo]));
            self.insts[i as usize].op = Op::Call(binary as u32, vec![min, raised, hi]);
            count(2);
        }
        true
    }

    /// The most the 32-bit integer `v` can be whatever the inputs and whichever lanes run, where
    /// that is known: the least of two proofs, this one's by the kinds of values (a thread or group
    /// index is below the API's limits, a lane index below 128, a field below its width) and
    /// [`Self::unsigned_max`]'s through joins and the lowering's unsigned minimum.
    fn rv_most(&self, v: V) -> Option<u32> {
        if !self.rv_is_i32(v) {
            return None;
        }
        let by_kind = self.rv_most_within(v, 12, &std::cell::Cell::new(PROOF_VISITS));
        let by_range = u32::try_from(self.unsigned_max(v, 32, 8))
            .ok()
            .filter(|&most| most != u32::MAX);
        match (by_kind, by_range) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn rv_most_within(&self, v: V, depth: u8, visits: &std::cell::Cell<u32>) -> Option<u32> {
        visits.set(visits.get().checked_sub(1)?);
        if let Some((bits, k)) = self.int_k(v) {
            return (bits <= 32).then_some(k as u32);
        }
        let V::Inst(i) = v else { return None };
        let inst = &self.insts[i as usize];
        if self.int_bits(inst.ty)? > 32 {
            return None;
        }
        let next = depth.checked_sub(1)?;
        let at = |x: V| self.rv_most_within(x, next, visits);
        let lower = |x: Option<u32>, y: Option<u32>| match (x, y) {
            (Some(x), Some(y)) => Some(x.min(y)),
            (x, y) => x.or(y),
        };
        // A shift amount, as the host takes it (its low five bits).
        let amount = |x: V| self.rv_known(x, visits).map(|k| k & 31);
        match &inst.op {
            Op::Bin(Bin::And, a, b) => lower(at(*a), at(*b)),
            Op::Bin(Bin::Or | Bin::Xor, a, b) => Some(
                u32::MAX
                    .checked_shr(at(*a)?.max(at(*b)?).leading_zeros())
                    .unwrap_or(0),
            ),
            Op::Bin(Bin::Add, a, b) => at(*a)?.checked_add(at(*b)?),
            Op::Bin(Bin::Mul, a, b) => at(*a)?.checked_mul(at(*b)?),
            Op::Bin(Bin::Shl, a, b) => {
                let (most, by) = (at(*a)?, amount(*b)?);
                (most.leading_zeros() >= by).then(|| most << by)
            }
            Op::Bin(Bin::LShr, a, b) => Some(at(*a).unwrap_or(u32::MAX) >> amount(*b).unwrap_or(0)),
            Op::Bin(Bin::UDiv, a, b) => {
                let by = self.rv_known(*b, visits).filter(|&by| by != 0)?;
                Some(at(*a).unwrap_or(u32::MAX) / by)
            }
            Op::Bin(Bin::URem, a, b) => {
                let by = self.rv_known(*b, visits).filter(|&by| by != 0)?;
                lower(at(*a), Some(by - 1))
            }
            Op::Cast(Cast::Bitcast, a) => at(*a),
            Op::Cast(Cast::ZExt, a) => {
                let bits = self.int_bits(self.type_of(*a))?;
                lower(at(*a), (bits < 32).then(|| (1u32 << bits) - 1))
            }
            Op::Select(_, a, b) => Some(at(*a)?.max(at(*b)?)),
            Op::Call(f, args) if self.funcs[*f as usize].name.starts_with("dx.op.") => {
                match self.int_value(*args.first()?)? {
                    UMAX => Some(at(args[1])?.max(at(args[2])?)),
                    UMIN => lower(at(args[1]), at(args[2])),
                    // Countbits: at most its operand's width (`s_bcnt1_i32_b32`, whose count the
                    // console compiler converts to a float a byte at a time).
                    31 => self.int_bits(self.type_of(*args.get(1)?)),
                    // Ubfe(width, offset, value)
                    52 => Some(u32::MAX.checked_shr(32 - amount(args[1])?).unwrap_or(0)),
                    // ThreadId (at most 65535 groups of at most 1024 threads), GroupId,
                    // ThreadIdInGroup, FlattenedThreadIdInGroup, WaveGetLaneIndex.
                    93 => Some(65_535 * 1024 + 1023),
                    94 => Some(65_535),
                    95 | 96 => Some(1023),
                    111 => Some(127),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The value of the 32-bit integer `v` where constants and their sums and masks make it.
    fn rv_known(&self, v: V, visits: &std::cell::Cell<u32>) -> Option<u32> {
        visits.set(visits.get().checked_sub(1)?);
        if let Some((bits, k)) = self.int_k(v) {
            return (bits <= 32).then_some(k as u32);
        }
        let V::Inst(i) = v else { return None };
        let inst = &self.insts[i as usize];
        if self.int_bits(inst.ty)? != 32 {
            return None;
        }
        match inst.op {
            Op::Bin(Bin::And, a, b) => Some(self.rv_known(a, visits)? & self.rv_known(b, visits)?),
            Op::Bin(Bin::Add, a, b) => Some(
                self.rv_known(a, visits)?
                    .wrapping_add(self.rv_known(b, visits)?),
            ),
            _ => None,
        }
    }

    /// `x` where instruction `i` keeps the low bits of `x` that are all it has: `(x << n) >> n`
    /// (arithmetic or logical) or `x & (2^w - 1)`, with `x` proven to fit.
    fn rv_needless_mask(&self, i: u32) -> Option<V> {
        let v = V::Inst(i);
        if !self.rv_is_i32(v) {
            return None;
        }
        match self.insts[i as usize].op {
            Op::Bin(op @ (Bin::LShr | Bin::AShr), t, n) => {
                let (32, n) = self.int_k(n)? else { return None };
                if !(1..32).contains(&n) {
                    return None;
                }
                let V::Inst(ti) = t else { return None };
                let Op::Bin(Bin::Shl, x, by) = self.insts[ti as usize].op else {
                    return None;
                };
                if self.int_k(by) != Some((32, n)) {
                    return None;
                }
                // What survives the shifts unchanged: the low `32 - n` bits, and for the arithmetic
                // shift a clear bit `31 - n` too.
                let fits = if op == Bin::LShr {
                    u32::MAX >> n
                } else {
                    (u32::MAX >> 1) >> n
                };
                (self.rv_most(x)? <= fits).then_some(x)
            }
            Op::Bin(Bin::And, a, b) => {
                let (x, mask) = match (self.int_k(a), self.int_k(b)) {
                    (None, Some((32, m))) => (a, m),
                    (Some((32, m)), None) => (b, m),
                    _ => return None,
                };
                // A run of low ones.
                if mask == 0 || mask & (mask + 1) != 0 {
                    return None;
                }
                (u64::from(self.rv_most(x)?) <= mask).then_some(x)
            }
            _ => None,
        }
    }

    /// `x` where instruction `i` is `UMin(x, K)` with `x` proven to be at most `K`.
    fn rv_needless_bound(&self, i: u32) -> Option<V> {
        let (UMIN, [l, r]) = self.rv_dx(V::Inst(i), "dx.op.binary.i32")? else {
            return None;
        };
        let (x, k) = match (self.int_k(*l), self.int_k(*r)) {
            (None, Some((32, k))) => (*l, k),
            (Some((32, k)), None) => (*r, k),
            _ => return None,
        };
        (u64::from(self.rv_most(x)?) <= k).then_some(x)
    }

    /// Rules 3 and 4: a mask of a value's low bits, and a bound of the translator's, where the
    /// value is proven to fit, give the value.
    pub(super) fn revert_masks_and_bounds(&mut self) -> bool {
        let reached = self.reached();
        // What something reads: one already replaced is read by nothing, and is left to `DEAD`.
        let mut read = vec![false; self.insts.len()];
        for block in &self.blocks {
            if let Some(Term::CondBr(V::Inst(c), ..)) = block.term {
                read[c as usize] = true;
            }
            for &i in block.phis.iter().chain(&block.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Inst(x) = v {
                        read[x as usize] = true;
                    }
                });
            }
        }
        let mut replace: FxHashMap<V, V> = FxHashMap::default();
        for (b, block) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &block.body {
                if !read[i as usize] {
                    continue;
                }
                if let Some(x) = self.rv_needless_mask(i) {
                    replace.insert(V::Inst(i), x);
                    count(4);
                } else if let Some(x) = self.rv_needless_bound(i) {
                    replace.insert(V::Inst(i), x);
                    count(5);
                }
            }
        }
        if replace.is_empty() {
            return false;
        }
        // A replacement may itself be replaced (a bound of a mask).
        let resolve = |mut v: V| {
            while let Some(&to) = replace.get(&v) {
                v = to;
            }
            v
        };
        for b in 0..self.blocks.len() {
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                self.blocks[b].term = Some(Term::CondBr(resolve(c), t, f));
            }
            for at in 0..self.blocks[b].phis.len() + self.blocks[b].body.len() {
                let phis = self.blocks[b].phis.len();
                let i = if at < phis {
                    self.blocks[b].phis[at]
                } else {
                    self.blocks[b].body[at - phis]
                };
                map_operands(&mut self.insts[i as usize].op, resolve);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Values of a module's instructions for given inputs: the "same results" half of the tests.
    /// Integers are their bits at their width, floats their bits.
    struct Eval<'a> {
        m: &'a Module,
        inputs: Vec<(V, u64)>,
        /// Which neighbour of the true `1.0 / x` the float divide of 1.0 returns: 0 the nearest
        /// float, -1 the float just below the true value, 1 the float just above. A hardware
        /// reciprocal is within one unit in the last place of the true value, so it is one of
        /// these.
        rcp_ulps: i32,
        memo: FxHashMap<u32, u64>,
    }

    impl<'a> Eval<'a> {
        fn new(m: &'a Module, inputs: Vec<(V, u64)>, rcp_ulps: i32) -> Self {
            Self {
                m,
                inputs,
                rcp_ulps,
                memo: FxHashMap::default(),
            }
        }

        fn ty(&self, v: V) -> &TypeDef {
            &self.m.types[self.m.type_of(v).0 as usize]
        }

        fn bits(&self, v: V) -> u32 {
            match self.ty(v) {
                TypeDef::Int(bits) => *bits,
                _ => 32,
            }
        }

        fn value(&mut self, v: V) -> u64 {
            if let Some(&(_, bits)) = self.inputs.iter().find(|&&(input, _)| input == v) {
                return bits;
            }
            let i = match v {
                V::Inst(i) => i,
                V::Const(_) => {
                    if let Some((_, k)) = self.m.int_k(v) {
                        return k;
                    }
                    return u64::from(
                        self.m
                            .rv_float_bits(v)
                            .expect("a constant the evaluator knows"),
                    );
                }
                _ => panic!("the evaluator has no value for {v:?}"),
            };
            if let Some(&bits) = self.memo.get(&i) {
                return bits;
            }
            let op = self.m.insts[i as usize].op.clone();
            let float = matches!(self.ty(v), TypeDef::Float);
            let width = self.bits(v);
            let mask = |x: u64| {
                if width >= 64 {
                    x
                } else {
                    x & ((1u64 << width) - 1)
                }
            };
            let bits = match op {
                Op::Bin(op, a, b) if float => {
                    let (a, b) = (
                        f32::from_bits(self.value(a) as u32),
                        f32::from_bits(self.value(b) as u32),
                    );
                    let r = match op {
                        Bin::Add => a + b,
                        Bin::Sub => a - b,
                        Bin::Mul => a * b,
                        Bin::SDiv => a / b,
                        other => panic!("float {other:?}"),
                    };
                    let mut bits = r.to_bits();
                    let reciprocal = op == Bin::SDiv && a == 1.0;
                    if reciprocal && self.rcp_ulps != 0 && r.is_normal() && b.is_normal() && b > 0.0
                    {
                        // The product of two floats is exact in a double: where the nearest float
                        // lies.
                        let above = f64::from(r) * f64::from(b) > 1.0;
                        let exact = f64::from(r) * f64::from(b) == 1.0;
                        if !exact && self.rcp_ulps < 0 && above {
                            bits -= 1;
                        } else if !exact && self.rcp_ulps > 0 && !above {
                            bits += 1;
                        }
                    }
                    u64::from(bits)
                }
                Op::Bin(op, a, b) => {
                    let (a, b) = (self.value(a), self.value(b));
                    let signed = |x: u64| {
                        if width >= 64 {
                            x as i64
                        } else {
                            ((x << (64 - width)) as i64) >> (64 - width)
                        }
                    };
                    mask(match op {
                        Bin::Add => a.wrapping_add(b),
                        Bin::Sub => a.wrapping_sub(b),
                        Bin::Mul => a.wrapping_mul(b),
                        Bin::UDiv => a
                            .checked_div(b)
                            .expect("a host divide by zero has no value"),
                        Bin::URem => a
                            .checked_rem(b)
                            .expect("a host remainder by zero has no value"),
                        Bin::SDiv => signed(a)
                            .checked_div(signed(b))
                            .expect("a host divide with no value")
                            as u64,
                        Bin::Shl => a
                            .checked_shl(b as u32)
                            .filter(|_| b < u64::from(width))
                            .expect("a shift within the width"),
                        Bin::LShr => a
                            .checked_shr(b as u32)
                            .filter(|_| b < u64::from(width))
                            .expect("a shift within the width"),
                        Bin::AShr => (signed(a) >> b.min(63)) as u64,
                        Bin::And => a & b,
                        Bin::Or => a | b,
                        Bin::Xor => a ^ b,
                    })
                }
                Op::Cast(cast, a) => {
                    let from = self.bits(a);
                    let a = self.value(a);
                    match cast {
                        Cast::Bitcast | Cast::ZExt => a,
                        Cast::Trunc => mask(a),
                        Cast::SExt => mask((((a << (64 - from)) as i64) >> (64 - from)) as u64),
                        // As the console and D3D convert: saturating, NaN to 0.
                        Cast::FpToUi => u64::from(f32::from_bits(a as u32) as u32),
                        Cast::FpToSi => u64::from(f32::from_bits(a as u32) as i32 as u32),
                        Cast::UiToFp => u64::from((a as u32 as f32).to_bits()),
                        Cast::SiToFp => u64::from((a as u32 as i32 as f32).to_bits()),
                        // A half is held as its 16 bits.
                        Cast::FpTrunc => u64::from(crate::emit::fp16_probe::nearest_even(a as u32)),
                    }
                }
                Op::Cmp(p, a, b) => {
                    let float = matches!(self.ty(a), TypeDef::Float);
                    let from = self.bits(a);
                    let (a, b) = (self.value(a), self.value(b));
                    let (fa, fb) = (f32::from_bits(a as u32), f32::from_bits(b as u32));
                    let signed = |x: u64| ((x << (64 - from)) as i64) >> (64 - from);
                    let (sa, sb) = (signed(a), signed(b));
                    let unordered = fa.is_nan() || fb.is_nan();
                    u64::from(match p {
                        pred::EQ => a == b,
                        pred::NE => a != b,
                        pred::IUGT => a > b,
                        pred::IUGE => a >= b,
                        pred::IULT => a < b,
                        pred::IULE => a <= b,
                        pred::SGT => sa > sb,
                        pred::SGE => sa >= sb,
                        pred::SLT => sa < sb,
                        pred::SLE => sa <= sb,
                        pred::OEQ if float => fa == fb,
                        pred::OGT if float => fa > fb,
                        pred::OGE if float => fa >= fb,
                        pred::OLT if float => fa < fb,
                        pred::OLE if float => fa <= fb,
                        pred::ORD if float => !unordered,
                        pred::UNO if float => unordered,
                        pred::UNE if float => unordered || fa != fb,
                        other => panic!("compare {other}"),
                    })
                }
                Op::Select(c, t, f) => {
                    if self.value(c) & 1 != 0 {
                        self.value(t)
                    } else {
                        self.value(f)
                    }
                }
                Op::Call(f, args) => {
                    let name = self.m.funcs[f as usize].name.clone();
                    let opcode = self.m.int_value(args[0]).expect("a dx.op code");
                    match (name.as_str(), opcode) {
                        ("dx.op.binary.f32", FMAX | FMIN) => {
                            let (a, b) = (
                                f32::from_bits(self.value(args[1]) as u32),
                                f32::from_bits(self.value(args[2]) as u32),
                            );
                            u64::from(
                                if opcode == FMAX {
                                    host_max(a, b)
                                } else {
                                    host_min(a, b)
                                }
                                .to_bits(),
                            )
                        }
                        ("dx.op.binary.i32", UMAX | UMIN) => {
                            let (a, b) = (self.value(args[1]), self.value(args[2]));
                            if opcode == UMAX { a.max(b) } else { a.min(b) }
                        }
                        // IsNaN.
                        ("dx.op.isSpecialFloat.f32", 8) => {
                            u64::from(f32::from_bits(self.value(args[1]) as u32).is_nan())
                        }
                        // One lane: the first lane's value is its own.
                        ("dx.op.waveReadLaneFirst.i32", WAVE_READ_LANE_FIRST) => {
                            self.value(args[1])
                        }
                        // A lane that is not a helper lane.
                        ("dx.op.isHelperLane.i1", IS_HELPER_LANE) => 0,
                        ("dx.op.unaryBits.i32", 31) => u64::from(self.value(args[1]).count_ones()),
                        // Round_ne.
                        ("dx.op.unary.f32", 26) => u64::from(
                            f32::from_bits(self.value(args[1]) as u32)
                                .round_ties_even()
                                .to_bits(),
                        ),
                        other => panic!("the evaluator has no {other:?}"),
                    }
                }
                other => panic!("the evaluator has no {other:?}"),
            };
            self.memo.insert(i, bits);
            bits
        }
    }

    /// Whether every instruction of the single block of `m` reads only values made before it.
    fn in_order(m: &Module) -> bool {
        let body = &m.blocks[0].body;
        body.iter().enumerate().all(|(k, &i)| {
            let mut ok = true;
            for_each_operand(&m.insts[i as usize].op, |v| {
                ok &= !matches!(v, V::Inst(x) if !body[..k].contains(&x));
            });
            ok
        })
    }

    /// A value no pass sees through: a call of a function of no known kind.
    fn input(m: &mut Module, block: usize, n: u32) -> V {
        let i32t = m.int(32);
        let ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(ty);
        let f = m.function("dx.op.loadInput.i32", ty, Some(Attr::ReadNone), false);
        let (code, component) = (m.i32(4), m.i32(n));
        m.call(block, f, vec![code, component])
    }

    fn call(m: &mut Module, block: usize, name: &str, ret: Ty, code: u32, args: &[V]) -> V {
        let i32t = m.int(32);
        let mut params = vec![i32t];
        params.extend(args.iter().map(|&a| m.type_of(a)));
        let ty = m.func_ty(ret, params);
        m.ptr(ty);
        let f = m.function(name, ty, Some(Attr::ReadNone), false);
        let mut all = vec![m.i32(code)];
        all.extend_from_slice(args);
        m.call(block, f, all)
    }

    /// The high half of the 32 x 32-bit product as `Lower::mul_hi` writes it.
    fn umulh(m: &mut Module, block: usize, a: V, b: V) -> V {
        let (i32t, i64t) = (m.int(32), m.int(64));
        let a = m.cast(block, Cast::ZExt, a, i64t);
        let b = m.cast(block, Cast::ZExt, b, i64t);
        let product = m.bin(block, Bin::Mul, a, b);
        let k32 = m.int_const(i64t, 32);
        let high = m.bin(block, Bin::LShr, product, k32);
        m.cast(block, Cast::Trunc, high, i32t)
    }

    /// How the lowering writes the reciprocal estimate.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Form {
        /// `v_mul_f32` by the scale.
        Plain,
        /// `v_mul_legacy_f32` by the scale (`Lower::legacy_mul`), its test of the constant folded.
        Legacy,
        /// As the console's scalar divide lowers: the legacy multiply, as `Lower::legacy_mul`
        /// writes it (the test of the constant not folded) when `unfolded`, and the estimate read
        /// back from the first lane (`v_readfirstlane_b32`).
        Scalar { unfolded: bool },
        /// The scalar form in a pixel program: a helper lane keeps its own estimate.
        Pixel,
        /// The pixel form with `v_rcp_f32` for the reciprocal, which the lowering moves to the
        /// float nearest `1 / f` ([`rounded`]).
        Rounded,
    }

    /// The divide of `x` by `y` as the console's instructions lower, in block `b`: `(quotient,
    /// remainder)`.
    fn divide_in(m: &mut Module, b: usize, x: V, y: V, form: Form) -> (V, V) {
        divide_converting(m, b, x, y, y, form)
    }

    /// [`divide_in`] with the divisor's float made of `converted` (`v_cvt_f32_u32` of `y`, or
    /// `v_cvt_f32_ubyte0` of `y`'s low byte).
    fn divide_converting(m: &mut Module, b: usize, x: V, y: V, converted: V, form: Form) -> (V, V) {
        let (f32t, i32t, i1t) = (m.float(), m.int(32), m.int(1));
        let (zero, one) = (m.i32(0), m.i32(1));
        // v_cvt_f32_u32, v_rcp_iflag_f32, v_mul_f32 (or v_mul_legacy_f32) by 0x4f7ffffe,
        // v_cvt_u32_f32
        let fy = m.cast(b, Cast::UiToFp, converted, f32t);
        let fone = m.f32(1.0f32.to_bits());
        let mut rcp = m.bin(b, Bin::SDiv, fone, fy);
        if form == Form::Rounded {
            rcp = rounded(m, b, fy, rcp);
        }
        let scale = m.f32(RCP_SCALE);
        let product = m.bin(b, Bin::Mul, scale, rcp);
        let scaled = match form {
            Form::Plain => product,
            Form::Legacy | Form::Scalar { unfolded: false } | Form::Pixel | Form::Rounded => {
                let fzero = m.f32(0);
                let none = m.cmp(b, pred::OEQ, rcp, fzero);
                m.select(b, none, fzero, product)
            }
            Form::Scalar { unfolded: true } => {
                let fzero = m.f32(0);
                let a = m.cmp(b, pred::OEQ, scale, fzero);
                let c = m.cmp(b, pred::OEQ, rcp, fzero);
                let none = m.bin(b, Bin::Or, a, c);
                m.select(b, none, fzero, product)
            }
        };
        let mut z0 = m.cast(b, Cast::FpToUi, scaled, i32t);
        if matches!(form, Form::Scalar { .. } | Form::Pixel | Form::Rounded) {
            let first = call(
                m,
                b,
                "dx.op.waveReadLaneFirst.i32",
                i32t,
                WAVE_READ_LANE_FIRST as u32,
                &[z0],
            );
            z0 = if matches!(form, Form::Pixel | Form::Rounded) {
                let helper = call(
                    m,
                    b,
                    "dx.op.isHelperLane.i1",
                    i1t,
                    IS_HELPER_LANE as u32,
                    &[],
                );
                m.select(b, helper, z0, first)
            } else {
                first
            };
        }
        let neg = m.bin(b, Bin::Sub, zero, y);
        let t = m.bin(b, Bin::Mul, neg, z0);
        let h = umulh(m, b, z0, t);
        let z = m.bin(b, Bin::Add, z0, h);
        let q0 = umulh(m, b, x, z);
        let p = m.bin(b, Bin::Mul, q0, y);
        let r0 = m.bin(b, Bin::Sub, x, p);
        let c1 = m.cmp(b, pred::IULE, y, r0);
        let s1 = m.bin(b, Bin::Sub, r0, y);
        let r1 = m.select(b, c1, s1, r0);
        let c2 = m.cmp(b, pred::IULE, y, r1);
        let s2 = m.bin(b, Bin::Sub, r1, y);
        let r2 = m.select(b, c2, s2, r1);
        let a1 = m.bin(b, Bin::Add, one, q0);
        let q1 = m.select(b, c1, a1, q0);
        let a2 = m.bin(b, Bin::Add, one, q1);
        let q2 = m.select(b, c2, a2, q1);
        (q2, r2)
    }

    /// `r`, the float divide `1.0 / a`, moved to the float nearest `1 / a` as `Lower::rcp_rounded`
    /// writes it.
    fn rounded(m: &mut Module, b: usize, a: V, r: V) -> V {
        let (f32t, i32t) = (m.float(), m.int(32));
        let ab = m.cast(b, Cast::Bitcast, a, i32t);
        let r0 = m.cast(b, Cast::Bitcast, r, i32t);
        let (frac, hidden) = (m.i32(0x7F_FFFF), m.i32(0x80_0000));
        let (zero, one, k23, k255) = (m.i32(0), m.i32(1), m.i32(23), m.i32(255));
        let ma = m.bin(b, Bin::And, ab, frac);
        let ma = m.bin(b, Bin::Or, ma, hidden);
        let e = m.bin(b, Bin::LShr, ab, k23);
        let e = m.bin(b, Bin::And, e, k255);
        let e1 = m.bin(b, Bin::Sub, e, one);
        let top = m.i32(250);
        let normal = m.cmp(b, pred::IULE, e1, top);
        let mr = m.bin(b, Bin::And, r0, frac);
        let mr = m.bin(b, Bin::Or, mr, hidden);
        let d = m.bin(b, Bin::Mul, ma, mr);
        let (abs, exp) = (m.i32(0x7FFF_FFFF), m.i32(0x7F80_0000));
        let inv = m.bin(b, Bin::And, r0, abs);
        let inv = m.cast(b, Cast::Bitcast, inv, f32t);
        let scale = m.bin(b, Bin::And, ab, exp);
        let scale = m.cast(b, Cast::Bitcast, scale, f32t);
        let inv = m.bin(b, Bin::Mul, inv, scale);
        let ulp = m.f32(0x3400_0000);
        let inv = m.bin(b, Bin::Mul, inv, ulp);
        let df = m.cast(b, Cast::SiToFp, d, f32t);
        let off = m.bin(b, Bin::Mul, df, inv);
        let off = call(m, b, "dx.op.unary.f32", f32t, 26, &[off]);
        let off = m.cast(b, Cast::FpToSi, off, i32t);
        let rb = m.bin(b, Bin::Sub, r0, off);
        let mr = m.bin(b, Bin::And, rb, frac);
        let mr = m.bin(b, Bin::Or, mr, hidden);
        let d = m.bin(b, Bin::Mul, ma, mr);
        let d2 = m.bin(b, Bin::Shl, d, one);
        let nma = m.bin(b, Bin::Sub, zero, ma);
        let high = m.cmp(b, pred::SGT, d2, ma);
        let down = m.select(b, high, one, zero);
        let rb = m.bin(b, Bin::Sub, rb, down);
        let low = m.cmp(b, pred::SLT, d2, nma);
        let up = m.select(b, low, one, zero);
        let rb = m.bin(b, Bin::Add, rb, up);
        let rb = m.select(b, normal, rb, r0);
        m.cast(b, Cast::Bitcast, rb, f32t)
    }

    /// A value every lane of a group has: a row of a constant buffer.
    fn shared(m: &mut Module, b: usize) -> V {
        let i32t = m.int(32);
        let (slot, row) = (m.i32(0), m.i32(1));
        let handle = call(
            m,
            b,
            "dx.op.createHandleFromBinding",
            i32t,
            CREATE_HANDLE_FROM_BINDING as u32,
            &[slot],
        );
        call(
            m,
            b,
            "dx.op.cbufferLoadLegacy.i32",
            i32t,
            CBUFFER_LOAD_LEGACY as u32,
            &[handle, row],
        )
    }

    /// The reciprocal divide as the console's instructions lower: `(module, x, y, quotient,
    /// remainder)`. `x` and `y` are inputs, or the constants `numerator` and `divisor`.
    fn lowered_divide(numerator: Option<u32>, divisor: Option<u32>) -> (Module, V, V, V, V) {
        lowered_divide_as(numerator, divisor, Form::Plain)
    }

    /// [`lowered_divide`] in `form`; for the scalar form a divisor that is not a constant is a
    /// [`shared`] one.
    fn lowered_divide_as(
        numerator: Option<u32>,
        divisor: Option<u32>,
        form: Form,
    ) -> (Module, V, V, V, V) {
        let mut m = Module::default();
        let b = m.new_block();
        let x = match numerator {
            Some(k) => m.i32(k),
            None => input(&mut m, b, 0),
        };
        let y = match divisor {
            Some(k) => m.i32(k),
            None if matches!(form, Form::Scalar { .. } | Form::Pixel | Form::Rounded) => {
                shared(&mut m, b)
            }
            None => input(&mut m, b, 1),
        };
        let (q, r) = divide_in(&mut m, b, x, y, form);
        m.terminate(b, Term::Ret);
        (m, x, y, q, r)
    }

    const EDGES: [u32; 34] = [
        0,
        1,
        2,
        3,
        4,
        5,
        7,
        9,
        10,
        15,
        16,
        17,
        100,
        255,
        256,
        257,
        1000,
        0xFFFF,
        0x1_0000,
        0x1_0001,
        0xFF_FFFF,
        0x100_0000,
        0x100_0001,
        0x7FFF_FFFE,
        0x7FFF_FFFF,
        0x8000_0000,
        0x8000_0001,
        0xFFFF_FE00,
        0xFFFF_FF00,
        0xFFFF_FFFD,
        0xFFFF_FFFE,
        0xFFFF_FFFF,
        0x5555_5555,
        0xAAAA_AAAA,
    ];

    /// A small fixed generator, so a failure repeats.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 32) as u32
        }
        /// Values of every size: the top bits are cleared by a random amount.
        fn sized(&mut self) -> u32 {
            let shift = self.next() % 33;
            if shift == 32 { 0 } else { self.next() >> shift }
        }
    }

    fn pairs(random: usize) -> Vec<(u32, u32)> {
        let mut pairs: Vec<(u32, u32)> = EDGES
            .iter()
            .flat_map(|&x| EDGES.iter().map(move |&y| (x, y)))
            .collect();
        let mut rng = Rng(0x5EED_0001);
        for n in 0..random {
            let (x, y) = (rng.sized(), rng.sized());
            pairs.push((x, y));
            // Numerators just around a multiple of the divisor: where a quotient is easiest to miss
            // by one.
            if n % 4 == 0 && y != 0 {
                let k = rng.sized() % (u32::MAX / y).max(1);
                for delta in [u32::MAX, 0, 1] {
                    pairs.push((k.wrapping_mul(y).wrapping_add(delta), y));
                }
            }
        }
        pairs
    }

    /// The console's value for a zero divisor, worked out by hand in the module comment.
    fn console(x: u32, y: u32) -> (u32, u32) {
        if y == 0 {
            (if x == 0 { 2 } else { x.wrapping_add(1) }, x)
        } else {
            (x / y, x % y)
        }
    }

    /// The divisors for which the lowered divide is wrong when the reciprocal is the float just
    /// above the true `1 / uitofp(y)` (found by going through every divisor `uitofp` rounds down
    /// far enough; with the nearest float or the one below, none fails).
    const RECIPROCAL_ABOVE_FAILS: [u32; 34] = [
        24683721, 24826401, 24970741, 25873297, 26030105, 26188825, 26349493, 27012373, 28443493,
        29217465, 29417585, 29620465, 30034737, 30246249, 30460761, 31814573, 33294321, 46182445,
        49367441, 49367442, 49941481, 49941482, 51746594, 52377650, 55778797, 58835169, 58835170,
        60492498, 91382283, 99882961, 99882962, 99882963, 99882964, 104755300,
    ];

    /// Whether an instruction of kind `wanted` is among what `results` are made of.
    fn made_of(m: &Module, results: &[V], wanted: impl Fn(&Op) -> bool) -> bool {
        let mut seen = vec![false; m.insts.len()];
        let mut work = results.to_vec();
        let mut found = false;
        while let Some(v) = work.pop() {
            let V::Inst(i) = v else { continue };
            if std::mem::replace(&mut seen[i as usize], true) {
                continue;
            }
            found |= wanted(&m.insts[i as usize].op);
            for_each_operand(&m.insts[i as usize].op, |o| work.push(o));
        }
        found
    }

    #[test]
    fn the_lowered_divide_is_exact_with_the_nearest_reciprocal_or_the_one_below() {
        let (m, x, y, q, r) = lowered_divide(None, None);
        let mut all = pairs(60_000);
        for py in RECIPROCAL_ABOVE_FAILS {
            for px in [
                u32::MAX,
                py - 1,
                py,
                py.wrapping_mul(7),
                py.wrapping_mul(7) - 1,
                0x8000_0000,
                1,
            ] {
                all.push((px, py));
            }
        }
        for (px, py) in all {
            for ulps in [0, -1] {
                if py == 0 && ulps != 0 {
                    continue;
                }
                let mut e = Eval::new(&m, vec![(x, u64::from(px)), (y, u64::from(py))], ulps);
                assert_eq!(
                    (e.value(q) as u32, e.value(r) as u32),
                    console(px, py),
                    "{px:#x} / {py:#x}, reciprocal neighbour {ulps}"
                );
            }
        }
    }

    /// Where the claim ends: a reciprocal one float above the true value makes the lowered divide
    /// wrong for the listed divisors (so "within one unit in the last place" is not enough), and
    /// the reverted divide is right there whatever the reciprocal is, as it no longer uses one.
    #[test]
    fn a_reciprocal_one_float_above_misses_34_divisors_and_the_reverted_divide_none() {
        let (lowered, x, y, q, _) = lowered_divide(None, None);
        let (mut reverted, ..) = lowered_divide(None, None);
        assert!(reverted.revert_udiv());
        for py in RECIPROCAL_ABOVE_FAILS {
            let inputs = vec![(x, u64::from(u32::MAX)), (y, u64::from(py))];
            assert_ne!(
                Eval::new(&lowered, inputs.clone(), 1).value(q) as u32,
                u32::MAX / py,
                "{py}"
            );
            assert_eq!(
                Eval::new(&reverted, inputs, 1).value(q) as u32,
                u32::MAX / py,
                "{py}"
            );
        }
        // Elsewhere the float above does no harm.
        for (px, py) in pairs(20_000) {
            if py == 0
                || RECIPROCAL_ABOVE_FAILS.contains(&py)
                || (py > 1 && (py - 1).is_power_of_two())
            {
                continue;
            }
            let mut e = Eval::new(&lowered, vec![(x, u64::from(px)), (y, u64::from(py))], 1);
            assert_eq!(e.value(q) as u32, px / py, "{px:#x} / {py:#x}");
        }
    }

    /// `v_rcp_f32`'s reciprocal as the lowering writes it where a rounding reads it soon after (as
    /// the divide's conversion does) is the float nearest `1 / f` whichever neighbour the host's
    /// float divide returns, and that divide's own `1.0 / +0` for a zero divisor. So its divide is
    /// exact also at the divisors where the float above fails, and it reverts.
    #[test]
    fn a_rounded_reciprocal_is_the_nearest_and_its_divide_reverts() {
        let mut m = Module::default();
        let b = m.new_block();
        let y = input(&mut m, b, 1);
        let f32t = m.float();
        let fy = m.cast(b, Cast::UiToFp, y, f32t);
        let fone = m.f32(1.0f32.to_bits());
        let r = m.bin(b, Bin::SDiv, fone, fy);
        let rcp = rounded(&mut m, b, fy, r);
        m.terminate(b, Term::Ret);
        assert_eq!(m.rv_reciprocal_of(rcp), Some(fy));
        let mut divisors: Vec<u32> = EDGES.into_iter().chain(RECIPROCAL_ABOVE_FAILS).collect();
        for k in 1..32 {
            divisors.extend([(1u32 << k) - 1, 1 << k, (1 << k) + 1]);
        }
        let mut rng = Rng(0x5EED_0002);
        divisors.extend((0..20_000).map(|_| rng.sized()));
        for py in divisors {
            for ulps in [-1, 0, 1] {
                let got = Eval::new(&m, vec![(y, u64::from(py))], ulps).value(rcp) as u32;
                let want = if py == 0 {
                    f32::INFINITY.to_bits()
                } else {
                    ((1.0 / f64::from(py as f32)) as f32).to_bits()
                };
                assert_eq!(got, want, "{py} with the host's reciprocal {ulps} off");
            }
        }
        let (lowered, x, y, q, r) = lowered_divide_as(None, None, Form::Rounded);
        for py in RECIPROCAL_ABOVE_FAILS {
            let inputs = vec![(x, u64::from(u32::MAX)), (y, u64::from(py))];
            let mut e = Eval::new(&lowered, inputs, 1);
            assert_eq!(
                (e.value(q) as u32, e.value(r) as u32),
                console(u32::MAX, py),
                "{py}"
            );
        }
    }

    /// The console compiler's `-y` for a divisor it has as one more than another value: `~w` where
    /// `y = w + 1`. The divide reverts, also where `w + 1` wraps to a zero divisor; `~w` with `y`
    /// another value is left.
    #[test]
    fn a_divisor_negated_as_the_complement_of_one_less_reverts() {
        let build = |plus: u32| {
            let mut m = Module::default();
            let b = m.new_block();
            let x = input(&mut m, b, 0);
            let w = input(&mut m, b, 1);
            let k = m.i32(plus);
            let y = m.bin(b, Bin::Add, w, k);
            let (q, r) = divide_in(&mut m, b, x, y, Form::Legacy);
            m.terminate(b, Term::Ret);
            let (zero, ones) = (m.i32(0), m.i32(u32::MAX));
            let neg = m
                .insts
                .iter()
                .position(|inst| matches!(inst.op, Op::Bin(Bin::Sub, a, b) if a == zero && b == y))
                .expect("0 - y");
            m.insts[neg].op = Op::Bin(Bin::Xor, w, ones);
            (m, x, w, q, r)
        };
        let (before, x, w, q, r) = build(1);
        let (mut after, ..) = build(1);
        SITES.with(|s| s.set([0; 7]));
        assert!(after.revert_udiv());
        assert_eq!(SITES.with(|s| s.get()), [1, 1, 0, 0, 0, 0, 0]);
        assert!(in_order(&after));
        for (px, py) in pairs(20_000) {
            let inputs = vec![(x, u64::from(px)), (w, u64::from(py.wrapping_sub(1)))];
            let mut was = Eval::new(&before, inputs.clone(), 0);
            let mut is = Eval::new(&after, inputs, 0);
            let reverted = (is.value(q) as u32, is.value(r) as u32);
            assert_eq!(
                (was.value(q) as u32, was.value(r) as u32),
                reverted,
                "{px:#x} / {py:#x}"
            );
            assert_eq!(reverted, console(px, py), "{px:#x} / {py:#x}");
        }
        let (mut other, ..) = build(2);
        assert!(!other.revert_udiv(), "~w is not -(w + 2)");
    }

    #[test]
    fn a_reverted_divide_gives_the_same_bits_for_every_input() {
        let (before, x, y, q, r) = lowered_divide(None, None);
        let (mut after, ..) = lowered_divide(None, None);
        assert!(after.revert_udiv());
        assert!(in_order(&after));
        let has = |m: &Module, wanted: Bin| {
            made_of(
                m,
                &[q, r],
                |op| matches!(op, Op::Bin(o, ..) if *o == wanted),
            )
        };
        assert!(has(&after, Bin::UDiv) && has(&after, Bin::URem));
        let fptoui = |m: &Module| made_of(m, &[q, r], |op| matches!(op, Op::Cast(Cast::FpToUi, _)));
        assert!(
            fptoui(&before) && !fptoui(&after),
            "the reciprocal is no longer used"
        );
        for (px, py) in pairs(60_000) {
            let inputs = vec![(x, u64::from(px)), (y, u64::from(py))];
            let mut was = Eval::new(&before, inputs.clone(), 0);
            let mut is = Eval::new(&after, inputs, 0);
            assert_eq!(
                (was.value(q), was.value(r)),
                (is.value(q), is.value(r)),
                "{px:#x} / {py:#x}"
            );
        }
    }

    /// The forms this lowering writes: the scale's multiply is the console's legacy one, the scalar
    /// divide reads its estimate back from the first lane, and `v_rcp_f32`'s reciprocal is moved to
    /// the nearest float.
    #[test]
    fn each_form_the_lowering_writes_reverts_and_gives_the_same_bits_for_every_input() {
        for form in [
            Form::Legacy,
            Form::Scalar { unfolded: false },
            Form::Pixel,
            Form::Rounded,
        ] {
            let (before, x, y, q, r) = lowered_divide_as(None, None, form);
            let (mut after, ..) = lowered_divide_as(None, None, form);
            SITES.with(|s| s.set([0; 7]));
            assert!(after.revert_udiv(), "{form:?}");
            assert_eq!(SITES.with(|s| s.get()), [1, 1, 0, 0, 0, 0, 0], "{form:?}");
            assert!(in_order(&after));
            let fptoui =
                |m: &Module| made_of(m, &[q, r], |op| matches!(op, Op::Cast(Cast::FpToUi, _)));
            assert!(
                fptoui(&before) && !fptoui(&after),
                "{form:?}: the reciprocal is no longer used"
            );
            for (px, py) in pairs(30_000) {
                let inputs = vec![(x, u64::from(px)), (y, u64::from(py))];
                let mut was = Eval::new(&before, inputs.clone(), 0);
                let mut is = Eval::new(&after, inputs, 0);
                let reverted = (is.value(q) as u32, is.value(r) as u32);
                assert_eq!(
                    (was.value(q) as u32, was.value(r) as u32),
                    reverted,
                    "{form:?}: {px:#x} / {py:#x}"
                );
                assert_eq!(reverted, console(px, py), "{form:?}: {px:#x} / {py:#x}");
            }
        }
    }

    /// The scalar form's estimate is the first lane's: the sequence is the divide in a lane whose
    /// divisor is the first lane's. So it reverts where every lane that runs it has the same
    /// divisor, and is left where a lane may have another.
    #[test]
    fn a_first_lane_estimate_reverts_only_where_the_lanes_share_the_divisor() {
        let scalar = Form::Scalar { unfolded: false };
        // Whether the divide reverts with a divisor made by `make` in its block, the same in a
        // pixel program's form.
        let one_block = |make: &dyn Fn(&mut Module, usize) -> V| {
            let reverts = [scalar, Form::Pixel].map(|form| {
                let mut m = Module::default();
                let b = m.new_block();
                let x = input(&mut m, b, 0);
                let y = make(&mut m, b);
                divide_in(&mut m, b, x, y, form);
                m.terminate(b, Term::Ret);
                SITES.with(|s| s.set([0; 7]));
                let reverted = m.revert_udiv();
                // Its quotient and its remainder: each is counted where it is left.
                assert_eq!(SITES.with(|s| s.get())[6], if reverted { 0 } else { 2 });
                reverted
            });
            assert_eq!(reverts[0], reverts[1], "the pixel program's form");
            reverts[0]
        };
        let i32t = |m: &mut Module| m.int(32);
        // Shared: a constant buffer's row, the group's ID with it, the first lane's value of
        // anything, a buffer read at a shared address, and math of those.
        assert!(one_block(&|m, b| shared(m, b)));
        assert!(one_block(&|m, b| {
            let (t, axis) = (i32t(m), m.i32(0));
            let group = call(m, b, "dx.op.groupId.i32", t, GROUP_ID as u32, &[axis]);
            let row = shared(m, b);
            let sum = m.bin(b, Bin::Add, group, row);
            let k = m.i32(0xFFFF);
            call(m, b, "dx.op.binary.i32", t, UMIN as u32, &[sum, k])
        }));
        assert!(one_block(&|m, b| {
            let t = i32t(m);
            let own = input(m, b, 1);
            call(
                m,
                b,
                "dx.op.waveReadLaneFirst.i32",
                t,
                WAVE_READ_LANE_FIRST as u32,
                &[own],
            )
        }));
        assert!(one_block(&|m, b| {
            let t = i32t(m);
            let (slot, k) = (m.i32(3), m.i32(16));
            let handle = call(
                m,
                b,
                "dx.op.createHandleFromBinding",
                t,
                CREATE_HANDLE_FROM_BINDING as u32,
                &[slot],
            );
            let offset = shared(m, b);
            let at = m.bin(b, Bin::Add, offset, k);
            call(
                m,
                b,
                "dx.op.rawBufferLoad.i32",
                t,
                RAW_BUFFER_LOAD as u32,
                &[handle, at],
            )
        }));
        // A lane's own: an input, its thread's ID, a buffer read at an address of its own.
        assert!(!one_block(&|m, b| input(m, b, 1)));
        assert!(!one_block(&|m, b| {
            let (t, axis) = (i32t(m), m.i32(0));
            let thread = call(m, b, "dx.op.threadIdInGroup.i32", t, 95, &[axis]);
            let row = shared(m, b);
            m.bin(b, Bin::Add, thread, row)
        }));
        assert!(!one_block(&|m, b| {
            let t = i32t(m);
            let slot = m.i32(3);
            let handle = call(
                m,
                b,
                "dx.op.createHandleFromBinding",
                t,
                CREATE_HANDLE_FROM_BINDING as u32,
                &[slot],
            );
            let at = input(m, b, 2);
            call(
                m,
                b,
                "dx.op.rawBufferLoad.i32",
                t,
                RAW_BUFFER_LOAD as u32,
                &[handle, at],
            )
        }));

        // A join of shared values over the lanes' own paths is a lane's own.
        let mut m = Module::default();
        let (entry, left, right, join) =
            (m.new_block(), m.new_block(), m.new_block(), m.new_block());
        let x = input(&mut m, entry, 0);
        let k = m.i32(0);
        let own = input(&mut m, entry, 1);
        let c = m.cmp(entry, pred::EQ, own, k);
        m.terminate(entry, Term::CondBr(c, left, right));
        let (a, b) = (shared(&mut m, left), shared(&mut m, right));
        m.terminate(left, Term::Br(join));
        m.terminate(right, Term::Br(join));
        let t = m.int(32);
        let y = m.phi(join, t);
        m.set_phi(y, vec![(a, left), (b, right)]);
        divide_in(&mut m, join, x, y, scalar);
        m.terminate(join, Term::Ret);
        assert!(!m.revert_udiv(), "a join");

        // A buffer read in a loop the lanes leave apart: shared in each pass, but after the loop
        // each lane has its last pass's. In the loop it is shared.
        for inside in [false, true] {
            let mut m = Module::default();
            let (entry, body, after) = (m.new_block(), m.new_block(), m.new_block());
            let x = input(&mut m, entry, 0);
            m.terminate(entry, Term::Br(body));
            let t = m.int(32);
            let slot = m.i32(3);
            let handle = call(
                &mut m,
                body,
                "dx.op.createHandleFromBinding",
                t,
                CREATE_HANDLE_FROM_BINDING as u32,
                &[slot],
            );
            let at = shared(&mut m, body);
            let y = call(
                &mut m,
                body,
                "dx.op.rawBufferLoad.i32",
                t,
                RAW_BUFFER_LOAD as u32,
                &[handle, at],
            );
            if inside {
                divide_in(&mut m, body, x, y, scalar);
            }
            let (own, k) = (input(&mut m, body, 1), m.i32(7));
            let again = m.cmp(body, pred::NE, own, k);
            m.terminate(body, Term::CondBr(again, body, after));
            if !inside {
                divide_in(&mut m, after, x, y, scalar);
            }
            m.terminate(after, Term::Ret);
            assert_eq!(
                m.revert_udiv(),
                inside,
                "a read in the loop, the divide {}",
                if inside { "in it" } else { "after it" }
            );
        }
        // What no pass changes is shared after the loop too: a constant buffer's row.
        let mut m = Module::default();
        let (entry, body, after) = (m.new_block(), m.new_block(), m.new_block());
        let x = input(&mut m, entry, 0);
        m.terminate(entry, Term::Br(body));
        let y = shared(&mut m, body);
        let (own, k) = (input(&mut m, body, 1), m.i32(7));
        let again = m.cmp(body, pred::NE, own, k);
        m.terminate(body, Term::CondBr(again, body, after));
        divide_in(&mut m, after, x, y, scalar);
        m.terminate(after, Term::Ret);
        assert!(m.revert_udiv(), "a constant buffer's row after the loop");
    }

    #[test]
    fn a_constant_divisor_reverts_without_the_zero_case_and_a_zero_constant_is_left() {
        for k in [1u32, 3, 7, 10, 0x8000_0000, 0xFFFF_FFFF] {
            let (before, x, _, q, r) = lowered_divide(None, Some(k));
            let (mut after, ..) = lowered_divide(None, Some(k));
            assert!(after.revert_udiv());
            let V::Inst(qi) = q else { unreachable!() };
            assert!(matches!(
                after.insts[qi as usize].op,
                Op::Bin(Bin::UDiv, ..)
            ));
            let mut rng = Rng(u64::from(k));
            for px in EDGES.into_iter().chain((0..20_000).map(|_| rng.sized())) {
                let mut was = Eval::new(&before, vec![(x, u64::from(px))], 0);
                let mut is = Eval::new(&after, vec![(x, u64::from(px))], 0);
                assert_eq!(
                    (was.value(q), was.value(r)),
                    (is.value(q), is.value(r)),
                    "{px:#x} / {k:#x}"
                );
            }
        }
        let (mut zero, ..) = lowered_divide(None, Some(0));
        assert!(!zero.revert_udiv());
    }

    /// A constant numerator reaches the high half as a 64-bit constant once the clean-up has
    /// folded its widening; the divide is found all the same.
    #[test]
    fn a_constant_numerator_reverts_also_once_its_widening_is_folded() {
        for k in [0u32, 1, 1000, 0xFFFF_FFFF] {
            let (before, _, y, q, r) = lowered_divide(Some(k), None);
            let (mut after, ..) = lowered_divide(Some(k), None);
            // The numerator's widening, folded as the clean-up folds it.
            let i64t = after.int(64);
            let wide = after.int_const(i64t, i64::from(k));
            for inst in &mut after.insts {
                if let Op::Bin(Bin::Mul, a, _) = &mut inst.op
                    && let V::Inst(z) = *a
                    && let Op::Cast(Cast::ZExt, from) = before.insts[z as usize].op
                    && from == before.rv_existing_i32(k).unwrap()
                {
                    *a = wide;
                }
            }
            assert!(after.revert_udiv(), "{k}");
            let mut rng = Rng(u64::from(k) + 1);
            for py in EDGES.into_iter().chain((0..20_000).map(|_| rng.sized())) {
                let mut was = Eval::new(&before, vec![(y, u64::from(py))], 0);
                let mut is = Eval::new(&after, vec![(y, u64::from(py))], 0);
                assert_eq!(
                    (was.value(q), was.value(r)),
                    (is.value(q), is.value(r)),
                    "{k:#x} / {py:#x}"
                );
            }
        }
    }

    fn fmin(m: &mut Module, b: usize, x: V, y: V) -> V {
        let f32t = m.float();
        call(m, b, "dx.op.binary.f32", f32t, FMIN as u32, &[x, y])
    }

    fn fmax(m: &mut Module, b: usize, x: V, y: V) -> V {
        let f32t = m.float();
        call(m, b, "dx.op.binary.f32", f32t, FMAX as u32, &[x, y])
    }

    fn is_nan(m: &mut Module, b: usize, bits: V) -> V {
        let (mask, inf) = (m.i32(0x7FFF_FFFF), m.i32(0x7F80_0000));
        let abs = m.bin(b, Bin::And, bits, mask);
        m.cmp(b, pred::IUGT, abs, inf)
    }

    /// The median of three as `Lower::med3` writes it, after the clean-up folded the tests of its
    /// constants for a NaN: `(module, x bits, result)`. `place` is where the variable sits among
    /// the three operands.
    fn median(k0: f32, k1: f32, place: u8) -> (Module, V, V) {
        let mut m = Module::default();
        let b = m.new_block();
        let f32t = m.float();
        let bits = input(&mut m, b, 0);
        let x = m.cast(b, Cast::Bitcast, bits, f32t);
        let (c0, c1) = (m.f32(k0.to_bits()), m.f32(k1.to_bits()));
        let nan = is_nan(&mut m, b, bits);
        let (a, bb, third) = match place {
            0 => (x, c0, c1),
            1 => (c0, x, c1),
            _ => (c0, c1, x),
        };
        let lo = fmin(&mut m, b, a, bb);
        let hi = fmax(&mut m, b, a, bb);
        let t = fmin(&mut m, b, hi, third);
        let med = fmax(&mut m, b, lo, t);
        let least = fmin(&mut m, b, lo, third);
        let r = m.select(b, nan, least, med);
        m.terminate(b, Term::Ret);
        (m, bits, r)
    }

    fn floats(around: &[f32]) -> Vec<u32> {
        let mut bits: Vec<u32> = vec![
            0,
            0x8000_0000,
            1,
            0x8000_0001,
            0x007F_FFFF,
            0x0080_0000,
            0x8080_0000,
            0x3F80_0000,
            0xBF80_0000,
            0x7F7F_FFFF,
            0xFF7F_FFFF,
            0x7F80_0000,
            0xFF80_0000,
            0x7FC0_0000,
            0xFFC0_0000,
            0x7F80_0001,
            0x7FFF_FFFF,
            0xFFFF_FFFF,
            0xFF80_0001,
        ];
        for k in around {
            let at = k.to_bits();
            bits.extend([at, at.wrapping_add(1), at.wrapping_sub(1), at ^ 0x8000_0000]);
        }
        let mut rng = Rng(0xC1A4);
        bits.extend((0..40_000).map(|_| rng.next()));
        bits
    }

    #[test]
    fn a_median_with_constant_bounds_is_the_clamp_bit_for_bit_also_for_a_nan() {
        let bounds = [
            (-1.0f32, 1.0f32),
            (1.0, -1.0),
            (0.5, 4.0),
            (-8.0, -0.25),
            (3.0, 3.0),
            (1e-30, 1e30),
        ];
        for (k0, k1) in bounds {
            for place in 0..3 {
                let (before, bits, r) = median(k0, k1, place);
                let (mut after, ..) = median(k0, k1, place);
                assert!(after.revert_clamp(), "{k0} {k1} at {place}");
                assert!(in_order(&after));
                let V::Inst(ri) = r else { unreachable!() };
                assert!(
                    matches!(after.insts[ri as usize].op, Op::Call(..)),
                    "the select is the minimum now"
                );
                for x in floats(&[k0, k1]) {
                    let mut was = Eval::new(&before, vec![(bits, u64::from(x))], 0);
                    let mut is = Eval::new(&after, vec![(bits, u64::from(x))], 0);
                    assert_eq!(
                        was.value(r),
                        is.value(r),
                        "{x:#x} in [{k0}, {k1}] at {place}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_median_with_a_zero_bound_is_the_clamp_on_a_host_that_orders_the_zeros() {
        let before_bits = crate::emit::lower::set_test_host_float_bits(Some(1));
        for (k0, k1) in [
            (0.0f32, 1.0f32),
            (-1.0, 0.0),
            (-0.0, 2.0),
            (0.0, 0.0),
            (-0.0, 0.0),
            (0.0, -0.0),
            (1.0, 0.0),
        ] {
            for place in 0..3 {
                let (before, bits, r) = median(k0, k1, place);
                let (mut after, ..) = median(k0, k1, place);
                // Two zero bounds may or may not be taken; whatever is taken must give the same
                // bits.
                let reverted = after.revert_clamp();
                assert!(reverted || (k0 == 0.0 && k1 == 0.0), "{k0} {k1} at {place}");
                assert!(in_order(&after));
                for x in floats(&[k0, k1, 1.0e-40]) {
                    let mut was = Eval::new(&before, vec![(bits, u64::from(x))], 0);
                    let mut is = Eval::new(&after, vec![(bits, u64::from(x))], 0);
                    assert_eq!(
                        was.value(r),
                        is.value(r),
                        "{x:#x} in [{k0}, {k1}] at {place}"
                    );
                }
            }
        }
        crate::emit::lower::set_test_host_float_bits(before_bits);
    }

    #[test]
    fn a_median_with_a_zero_bound_or_another_shape_is_left() {
        let before_bits = crate::emit::lower::set_test_host_float_bits(Some(0));
        for (k0, k1) in [(0.0f32, 1.0f32), (-1.0, 0.0), (-0.0, 2.0)] {
            for place in 0..3 {
                let (mut m, ..) = median(k0, k1, place);
                assert!(!m.revert_clamp(), "{k0} {k1} at {place}");
            }
        }
        crate::emit::lower::set_test_host_float_bits(before_bits);
        // The NaN arm is the other bound: not the hardware's median.
        let (mut m, _, r) = median(-1.0, 1.0, 2);
        let V::Inst(ri) = r else { unreachable!() };
        let Op::Select(c, _, med) = m.insts[ri as usize].op.clone() else {
            unreachable!()
        };
        let one = m.f32(1.0f32.to_bits());
        m.insts[ri as usize].op = Op::Select(c, one, med);
        assert!(!m.revert_clamp());
        // The test is of another value than the one clamped.
        let (mut m, _, r) = median(-1.0, 1.0, 0);
        let V::Inst(ri) = r else { unreachable!() };
        let Op::Select(_, least, med) = m.insts[ri as usize].op.clone() else {
            unreachable!()
        };
        let b = m.new_block();
        let other = input(&mut m, b, 1);
        let nan = is_nan(&mut m, b, other);
        m.insts[ri as usize].op = Op::Select(nan, least, med);
        assert!(!m.revert_clamp());
    }

    /// What the instruction `user`, `v + 1`, reads in place of `v`.
    fn read_of(m: &Module, user: V) -> V {
        let V::Inst(i) = user else { unreachable!() };
        let Op::Bin(Bin::Add, a, _) = m.insts[i as usize].op else {
            unreachable!()
        };
        a
    }

    /// `(module, x, the masked values, what reads each)`: masks of a value that fits, of any value,
    /// of a field off bit 0, a 24-bit signed operand that fits and one that does not.
    fn masks() -> (Module, V, [V; 6], Vec<V>) {
        let mut m = Module::default();
        let b = m.new_block();
        let x = input(&mut m, b, 0);
        let (eight, low, k24, field) = (m.i32(8), m.i32(0xFFFF), m.i32(0xFF_FFFF), m.i32(0xFF00));
        let small = m.bin(b, Bin::And, x, low);
        // v_mul_u32_u24's operand: (a << 8) >> 8.
        let up = m.bin(b, Bin::Shl, small, eight);
        let fits = m.bin(b, Bin::LShr, up, eight);
        let wide_up = m.bin(b, Bin::Shl, x, eight);
        let wide = m.bin(b, Bin::LShr, wide_up, eight);
        // v_bfe_u32 a, 0, 24: a & 0xffffff; and a field that is not at bit 0.
        let masked = m.bin(b, Bin::And, small, k24);
        let off = m.bin(b, Bin::And, small, field);
        // v_mul_i32_i24's operand: (a << 8) >>a 8, of a value below 2^23 and of one below 2^24.
        let k23 = m.i32(0x7F_FFFF);
        let under = m.bin(b, Bin::And, x, k23);
        let s_up = m.bin(b, Bin::Shl, under, eight);
        let signed_fits = m.bin(b, Bin::AShr, s_up, eight);
        let over = m.bin(b, Bin::And, x, k24);
        let o_up = m.bin(b, Bin::Shl, over, eight);
        let signed_wide = m.bin(b, Bin::AShr, o_up, eight);
        let values = [fits, wide, masked, off, signed_fits, signed_wide];
        let one = m.i32(1);
        let users = values.iter().map(|&v| m.bin(b, Bin::Add, v, one)).collect();
        m.terminate(b, Term::Ret);
        (m, x, values, users)
    }

    #[test]
    fn a_mask_of_a_value_proven_to_fit_is_the_value_and_others_stay() {
        let (before, x, values, users) = masks();
        let (mut after, ..) = masks();
        assert!(after.revert_masks_and_bounds());
        assert!(in_order(&after));
        let small = match after.insts[match values[0] {
            V::Inst(i) => i as usize,
            _ => unreachable!(),
        }]
        .op
        {
            Op::Bin(Bin::LShr, V::Inst(up), _) => match after.insts[up as usize].op {
                Op::Bin(Bin::Shl, small, _) => small,
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };
        let [_, wide, _, off, signed_fits, signed_wide] = values;
        assert_eq!(
            read_of(&after, users[0]),
            small,
            "the 24-bit operand that fits"
        );
        assert_eq!(read_of(&after, users[1]), wide, "nothing is known of x");
        assert_eq!(
            read_of(&after, users[2]),
            small,
            "the field at bit 0 that fits"
        );
        assert_eq!(
            read_of(&after, users[3]),
            off,
            "a field that does not start at bit 0"
        );
        assert_ne!(
            read_of(&after, users[4]),
            signed_fits,
            "a signed operand below 2^23"
        );
        assert_eq!(
            read_of(&after, users[5]),
            signed_wide,
            "bit 23 may be set: the sign"
        );
        // Nothing reads what was replaced, so it is not taken again.
        assert!(!after.revert_masks_and_bounds());
        let mut rng = Rng(24);
        for px in EDGES.into_iter().chain((0..20_000).map(|_| rng.next())) {
            for &u in &users {
                let mut was = Eval::new(&before, vec![(x, u64::from(px))], 0);
                let mut is = Eval::new(&after, vec![(x, u64::from(px))], 0);
                assert_eq!(was.value(u), is.value(u), "{px:#x}");
            }
        }
    }

    #[test]
    fn a_bound_on_a_value_proven_within_it_is_the_value_and_a_tighter_one_stays() {
        let build = || {
            let mut m = Module::default();
            let b = m.new_block();
            let i32t = m.int(32);
            let x = input(&mut m, b, 0);
            let (low, wide, tight) = (m.i32(0xFFFF), m.i32(0x7FFF_FFC0), m.i32(0x7FFF));
            let small = m.bin(b, Bin::And, x, low);
            let loose = call(
                &mut m,
                b,
                "dx.op.binary.i32",
                i32t,
                UMIN as u32,
                &[small, wide],
            );
            let other_way = call(
                &mut m,
                b,
                "dx.op.binary.i32",
                i32t,
                UMIN as u32,
                &[wide, small],
            );
            let needed = call(
                &mut m,
                b,
                "dx.op.binary.i32",
                i32t,
                UMIN as u32,
                &[small, tight],
            );
            // A thread's index in its group is a small number to the range proof; its product with
            // this is not.
            let x_axis = m.i32(0);
            let lane = call(&mut m, b, "dx.op.threadIdInGroup.i32", i32t, 95, &[x_axis]);
            let four = m.i32(4);
            let offset = m.bin(b, Bin::Mul, lane, four);
            let by_lane = call(
                &mut m,
                b,
                "dx.op.binary.i32",
                i32t,
                UMIN as u32,
                &[offset, wide],
            );
            let k = m.i32(0x9E37_79B1);
            let any = m.bin(b, Bin::Mul, lane, k);
            let unknown = call(
                &mut m,
                b,
                "dx.op.binary.i32",
                i32t,
                UMIN as u32,
                &[any, wide],
            );
            let one = m.i32(1);
            let users: Vec<V> = [loose, other_way, needed, by_lane, unknown]
                .iter()
                .map(|&v| m.bin(b, Bin::Add, v, one))
                .collect();
            m.terminate(b, Term::Ret);
            (m, x, lane, [small, needed, offset, unknown], users)
        };
        let (before, x, lane, [small, needed, offset, unknown], users) = build();
        let (mut after, ..) = build();
        assert!(after.revert_masks_and_bounds());
        assert!(in_order(&after));
        assert_eq!(read_of(&after, users[0]), small);
        assert_eq!(read_of(&after, users[1]), small);
        assert_eq!(read_of(&after, users[2]), needed);
        assert_eq!(read_of(&after, users[3]), offset);
        assert_eq!(read_of(&after, users[4]), unknown);
        let mut rng = Rng(5);
        for px in EDGES.into_iter().chain((0..20_000).map(|_| rng.next())) {
            let id = u64::from(px % 1024);
            for &u in &users {
                let mut was = Eval::new(&before, vec![(x, u64::from(px)), (lane, id)], 0);
                let mut is = Eval::new(&after, vec![(x, u64::from(px)), (lane, id)], 0);
                assert_eq!(was.value(u), is.value(u), "{px:#x}");
            }
        }
    }

    #[test]
    fn a_sequence_that_differs_in_one_place_is_left_alone() {
        // One refinement step only, another scale, a signed compare: none is the lowering.
        let (mut m, _, y, q, _) = lowered_divide(None, None);
        let V::Inst(qi) = q else { unreachable!() };
        let Op::Select(c2, a2, q1) = m.insts[qi as usize].op.clone() else {
            unreachable!()
        };
        let V::Inst(ci) = c2 else { unreachable!() };
        let Op::Cmp(_, a, b) = m.insts[ci as usize].op.clone() else {
            unreachable!()
        };
        assert_eq!(a, y);
        m.insts[ci as usize].op = Op::Cmp(pred::SLE, a, b);
        assert!(!m.revert_udiv(), "a signed compare is not the lowering's");
        m.insts[ci as usize].op = Op::Cmp(pred::IULE, a, b);
        m.insts[qi as usize].op = Op::Select(c2, q1, a2);
        assert!(
            m.rv_divide(q).is_none(),
            "the arms the other way round are not the lowering's"
        );
        let (mut m, ..) = lowered_divide(None, None);
        let scale = m.f32(RCP_SCALE);
        let other = m.f32(RCP_SCALE + 1);
        for inst in &mut m.insts {
            if let Op::Bin(Bin::Mul, a, _) = &mut inst.op
                && *a == scale
            {
                *a = other;
            }
        }
        assert!(!m.revert_udiv(), "another scale is not the lowering's");
        // The high half of a signed product is not the unsigned one.
        let (mut m, ..) = lowered_divide(None, None);
        for inst in &mut m.insts {
            if let Op::Cast(op @ Cast::ZExt, _) = &mut inst.op {
                *op = Cast::SExt;
            }
        }
        assert!(!m.revert_udiv(), "a signed high half is not the lowering's");
        // The rounded reciprocal with one piece changed: another exponent bound, another step
        // size, a compare that rounds a midpoint the other way, the correction backwards.
        let changes: [(&str, fn(&mut Module, &mut Inst) -> bool); 4] = [
            ("another bound", |m, inst| {
                let top = m.i32(250);
                let other = m.i32(251);
                match &mut inst.op {
                    Op::Cmp(pred::IULE, _, k) if *k == top => {
                        *k = other;
                        true
                    }
                    _ => false,
                }
            }),
            ("another step", |m, inst| {
                let ulp = m.f32(0x3400_0000);
                let other = m.f32(0x3480_0000);
                match &mut inst.op {
                    Op::Bin(Bin::Mul, _, k) if *k == ulp => {
                        *k = other;
                        true
                    }
                    _ => false,
                }
            }),
            ("a midpoint", |_, inst| match &mut inst.op {
                Op::Cmp(p @ pred::SGT, ..) => {
                    *p = pred::SGE;
                    true
                }
                _ => false,
            }),
            ("backwards", |_, inst| match &mut inst.op {
                Op::Cmp(p @ pred::SLT, ..) => {
                    *p = pred::SGT;
                    true
                }
                _ => false,
            }),
        ];
        for (what, change) in changes {
            let (mut m, ..) = lowered_divide_as(None, None, Form::Rounded);
            let mut insts = std::mem::take(&mut m.insts);
            let changed = insts
                .iter_mut()
                .map(|inst| change(&mut m, inst))
                .filter(|&c| c)
                .count();
            m.insts = insts;
            assert_eq!(changed, 1, "{what}");
            assert!(!m.revert_udiv(), "{what} is not the lowering's");
        }
    }

    /// The scalar divide as the lowering writes it, the legacy multiply's test of its constant not
    /// yet folded: the clean-up folds that test, then reverts the divide; what is stored stays the
    /// same.
    #[test]
    fn the_clean_up_reverts_the_scalar_divide_as_the_lowering_writes_it() {
        let build = || {
            let (mut m, x, y, q, r) =
                lowered_divide_as(None, None, Form::Scalar { unfolded: true });
            m.blocks[0].term = None;
            let i32t = m.int(32);
            let void = m.void();
            let store_ty = m.func_ty(void, vec![i32t; 3]);
            m.ptr(store_ty);
            let store = m.function(
                "dx.op.bufferStore.i32",
                store_ty,
                Some(Attr::NoUnwind),
                false,
            );
            let code = m.i32(69);
            m.call(0, store, vec![code, q, r]);
            m.terminate(0, Term::Ret);
            (m, x, y)
        };
        let stored = |m: &Module, inputs: &[(V, u64)]| -> Vec<u64> {
            let at = m.blocks[0]
                .body
                .iter()
                .rev()
                .find(|&&i| {
                    matches!(&m.insts[i as usize].op,
                Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.bufferStore.i32")
                })
                .copied()
                .expect("the store");
            let Op::Call(_, args) = &m.insts[at as usize].op else {
                unreachable!()
            };
            let mut e = Eval::new(m, inputs.to_vec(), 0);
            args[1..].iter().map(|&a| e.value(a)).collect()
        };
        let (before, x, y) = build();
        let (mut after, ..) = build();
        SITES.with(|s| s.set([0; 7]));
        after.optimise(MODULE);
        assert_eq!(
            SITES.with(|s| s.get()),
            [1, 1, 0, 0, 0, 0, 0],
            "a quotient and a remainder"
        );
        assert!(in_order(&after));
        let mut rng = Rng(11);
        for _ in 0..20_000 {
            let (px, py) = (rng.sized(), rng.sized());
            let inputs = [(x, u64::from(px)), (y, u64::from(py))];
            assert_eq!(
                stored(&before, &inputs),
                stored(&after, &inputs),
                "{px:#x} / {py:#x}"
            );
        }
    }

    /// A divisor the console compiler knows to be below 256, a bit count (`s_bcnt1_i32_b32`), it
    /// converts a byte at a time (`v_cvt_f32_ubyte0`): the float is of `y & 0xff`. The clean-up
    /// drops that mask, the count fitting it, and then reverts the divide.
    #[test]
    fn the_clean_up_reverts_a_divide_by_a_bit_count_converted_a_byte_at_a_time() {
        let build = || {
            let mut m = Module::default();
            let b = m.new_block();
            let i32t = m.int(32);
            let x = input(&mut m, b, 0);
            let bits = shared(&mut m, b);
            let y = call(&mut m, b, "dx.op.unaryBits.i32", i32t, 31, &[bits]);
            let ff = m.i32(0xFF);
            let byte = m.bin(b, Bin::And, y, ff);
            let (q, r) = divide_converting(&mut m, b, x, y, byte, Form::Scalar { unfolded: true });
            let void = m.void();
            let store_ty = m.func_ty(void, vec![i32t; 3]);
            m.ptr(store_ty);
            let store = m.function(
                "dx.op.bufferStore.i32",
                store_ty,
                Some(Attr::NoUnwind),
                false,
            );
            let code = m.i32(69);
            m.call(b, store, vec![code, q, r]);
            m.terminate(b, Term::Ret);
            (m, x, bits)
        };
        let stored = |m: &Module, inputs: &[(V, u64)]| -> Vec<u64> {
            let at = m.blocks[0]
                .body
                .iter()
                .rev()
                .find(|&&i| {
                    matches!(&m.insts[i as usize].op,
                Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.bufferStore.i32")
                })
                .copied()
                .expect("the store");
            let Op::Call(_, args) = &m.insts[at as usize].op else {
                unreachable!()
            };
            let mut e = Eval::new(m, inputs.to_vec(), 0);
            args[1..].iter().map(|&a| e.value(a)).collect()
        };
        let (before, x, bits) = build();
        let (mut after, ..) = build();
        SITES.with(|s| s.set([0; 7]));
        after.optimise(MODULE);
        assert_eq!(
            SITES.with(|s| s.get()),
            [1, 1, 0, 0, 1, 0, 0],
            "the mask, then the quotient and the remainder"
        );
        assert!(in_order(&after));
        let mut rng = Rng(13);
        for _ in 0..20_000 {
            let (px, pbits) = (rng.sized(), rng.next());
            let inputs = [(x, u64::from(px)), (bits, u64::from(pbits))];
            assert_eq!(
                stored(&before, &inputs),
                stored(&after, &inputs),
                "{px:#x} / bits of {pbits:#x}"
            );
        }
    }

    /// The rules run inside the clean-up ([`Module::optimise`]): a divide, a clamp, a mask and a
    /// bound as the lowering writes them come out reverted, and what is stored stays the same.
    #[test]
    fn the_clean_up_reverts_and_keeps_every_stored_value() {
        let build = || {
            let (mut m, x, y, q, r) = lowered_divide(None, None);
            let b = 0;
            m.blocks[b].term = None;
            let i32t = m.int(32);
            let f32t = m.float();
            // The median as `Lower::med3` writes it, with its constants' NaN tests unfolded.
            let bits = input(&mut m, b, 2);
            let xf = m.cast(b, Cast::Bitcast, bits, f32t);
            let (lo_k, hi_k) = (m.f32(0.25f32.to_bits()), m.f32(4.0f32.to_bits()));
            let lo = fmin(&mut m, b, xf, lo_k);
            let hi = fmax(&mut m, b, xf, lo_k);
            let t = fmin(&mut m, b, hi, hi_k);
            let med = fmax(&mut m, b, lo, t);
            let least = fmin(&mut m, b, lo, hi_k);
            let nan_x = is_nan(&mut m, b, bits);
            let lo_bits = m.cast(b, Cast::Bitcast, lo_k, i32t);
            let nan_lo = is_nan(&mut m, b, lo_bits);
            let hi_bits = m.cast(b, Cast::Bitcast, hi_k, i32t);
            let nan_hi = is_nan(&mut m, b, hi_bits);
            let nan = m.bin(b, Bin::Or, nan_x, nan_lo);
            let nan = m.bin(b, Bin::Or, nan, nan_hi);
            let clamped = m.select(b, nan, least, med);
            let clamped = m.cast(b, Cast::Bitcast, clamped, i32t);
            // A 24-bit multiply of a 16-bit value, and its product's offset bound.
            let (eight, low, wide) = (m.i32(8), m.i32(0xFFFF), m.i32(0x7FFF_FFC0));
            let small = m.bin(b, Bin::And, x, low);
            let up = m.bin(b, Bin::Shl, small, eight);
            let operand = m.bin(b, Bin::LShr, up, eight);
            let product = m.bin(b, Bin::Mul, operand, operand);
            let bounded = call(
                &mut m,
                b,
                "dx.op.binary.i32",
                i32t,
                UMIN as u32,
                &[small, wide],
            );
            // What is kept: a call with an effect.
            let void = m.void();
            let store_ty = m.func_ty(void, vec![i32t; 6]);
            m.ptr(store_ty);
            let store = m.function(
                "dx.op.bufferStore.i32",
                store_ty,
                Some(Attr::NoUnwind),
                false,
            );
            let code = m.i32(69);
            m.call(b, store, vec![code, q, r, clamped, product, bounded]);
            m.terminate(b, Term::Ret);
            (m, x, y, bits)
        };
        let stored = |m: &Module, inputs: &[(V, u64)]| -> Vec<u64> {
            let at = m.blocks[0]
                .body
                .iter()
                .rev()
                .find(|&&i| {
                    matches!(&m.insts[i as usize].op,
                Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.bufferStore.i32")
                })
                .copied()
                .expect("the store");
            let Op::Call(_, args) = &m.insts[at as usize].op else {
                unreachable!()
            };
            let mut e = Eval::new(m, inputs.to_vec(), 0);
            args[1..].iter().map(|&a| e.value(a)).collect()
        };
        let (before, x, y, bits) = build();
        let (mut after, ..) = build();
        SITES.with(|s| s.set([0; 7]));
        after.optimise(MODULE);
        assert_eq!(
            SITES.with(|s| s.get()),
            [1, 1, 1, 0, 1, 1, 0],
            "a quotient, a remainder, a clamp, a mask, a bound"
        );
        assert!(in_order(&after));
        let mut rng = Rng(7);
        let floats = floats(&[0.25, 4.0]);
        for n in 0..20_000 {
            let (px, py) = (rng.sized(), rng.sized());
            let f = floats[n % floats.len()];
            let inputs = [(x, u64::from(px)), (y, u64::from(py)), (bits, u64::from(f))];
            assert_eq!(
                stored(&before, &inputs),
                stored(&after, &inputs),
                "{px:#x} {py:#x} {f:#x}"
            );
        }
    }
}
