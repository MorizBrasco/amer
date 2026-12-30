//! [`super::LEGACY`]: the console's legacy multiply (`v_mul_legacy_f32` and the products of
//! `v_mac_legacy_f32` and `v_mad_legacy_f32`: 0 times anything is +0) as a plain product where the
//! program gives the same with either. DXIL has no such operation, so `Lower::legacy_mul` writes
//! `a == 0 || b == 0 ? +0 : a * b`. The plain product differs from that in two cases only:
//!
//! - a zero times an infinity or a NaN, which is a NaN and not +0;
//! - a zero whose product has its sign bit set, which is -0 and not +0.
//!
//! The first cannot happen where a factor is never zero or the other always finite. What a value
//! can be is a range proven from the code alone ([`Range`]). Whatever comes from outside it (a
//! buffer, a texture, an input, a half, another lane by its number) can be anything, an infinity
//! or a NaN too, and a multiply of two such values stays as it is. For the second, everything that
//! reads the product, through any number of steps, must be blind to it ([`Sign`]): an exponential,
//! a comparison, a sum with what is never zero, a conversion to an integer. What is stored or
//! output is not.
//!
//! The idea is larp-more-better's (`flm3.rs`, `flm_bounds.rs`), which by default also takes what
//! is loaded for finite and any zero for the other. Neither is proven, so not done here.
//!
//! Drivers bend the rules of floats where nobody looks, and the tests hide it. What Mesa does (it
//! runs these programs under Proton) is allowed for, on every host:
//!
//! - It may change a zero's sign anywhere (`x + 0.0` is `x`, `|x|` is `-x` for an `x` never above
//!   0), and leave a denormal as it is on a host that reads it as a zero. So no proof here rests on
//!   a zero's sign, and what is blind to it must be blind to a denormal too.
//! - It leaves out a product by 1, and rounds one by another power of two once with the sum it is
//!   in, or on the instruction before it. So where it can know a factor to be a power of two
//!   ([`Module::known_to_drivers`]) the multiply stays as it is.
//! - It takes `exp2(log2(x))` for `x`, also where that is negative ([`Range::unary`]).
//!
//! A NaN is one value here, whatever its other bits. A multiply that needs one of its two tests
//! keeps both: drivers for AMD know the whole as their own legacy multiply.

use super::{Bin, Cast, Module, Op, Term, TypeDef, V, map_operands, mask, pred, resolve};

mod fast;

/// The least normal float: a host may read anything smaller as a zero.
const TINY: f32 = f32::MIN_POSITIVE;
/// How far the hosts' special functions may be off, relative (D3D allows them a few units in the
/// last place).
const SLACK: f64 = 1.0 / 1024.0;
/// Rounds over the module before a range that still grows gives the pass up, and the round from
/// which a loop's growing bound goes straight to its limit.
const ROUNDS: u32 = 24;
const WIDEN: u32 = 3;

#[cfg(test)]
thread_local! {
    /// How many multiplies the pass made plain on this thread.
    pub(crate) static DONE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// What a 32-bit value can be, its bits read as a float: anything from `lo` to `hi`, and a NaN
/// where `nan`. A zero in it is a zero of either sign or a denormal of either.
#[derive(Clone, Copy, Debug)]
struct Range {
    lo: f32,
    hi: f32,
    nan: bool,
}

impl Range {
    const ANY: Self = Self {
        lo: f32::NEG_INFINITY,
        hi: f32::INFINITY,
        nan: true,
    };
    const ZERO: Self = Self {
        lo: 0.0,
        hi: 0.0,
        nan: false,
    };
    const ONE: Self = Self {
        lo: 1.0,
        hi: 1.0,
        nan: false,
    };

    /// With the zero a host may make of a denormal in it: no bound is one, or a -0.
    fn new(lo: f32, hi: f32, nan: bool) -> Self {
        let lo = match lo {
            _ if lo > -TINY && lo < 0.0 => -TINY,
            _ if lo >= 0.0 && lo < TINY => 0.0,
            _ => lo,
        };
        let hi = match hi {
            _ if hi > 0.0 && hi < TINY => TINY,
            _ if hi <= 0.0 && hi > -TINY => 0.0,
            _ => hi,
        };
        Self { lo, hi, nan }
    }

    /// From bounds that are exact, or off by a double's rounding: the floats around them, which
    /// hold the exact value and the nearest float to it.
    fn around(lo: f64, hi: f64, nan: bool) -> Self {
        if lo.is_nan() || hi.is_nan() {
            return Self::ANY;
        }
        let (mut below, mut above) = (lo as f32, hi as f32);
        if f64::from(below) > lo {
            below = below.next_down();
        }
        if f64::from(above) < hi {
            above = above.next_up();
        }
        Self::new(below, above, nan)
    }

    fn of(bits: u32) -> Self {
        let k = f32::from_bits(bits);
        if k.is_nan() {
            Self::ANY
        } else {
            Self::new(k, k, false)
        }
    }

    fn same(self, o: Self) -> bool {
        (self.lo, self.hi, self.nan) == (o.lo, o.hi, o.nan)
    }

    /// Either of two.
    fn or(self, o: Self) -> Self {
        Self::new(self.lo.min(o.lo), self.hi.max(o.hi), self.nan || o.nan)
    }

    fn finite(self) -> bool {
        !self.nan && self.lo > f32::NEG_INFINITY && self.hi < f32::INFINITY
    }

    /// Whether `v == 0` never holds, whatever the host makes of a denormal (it does not hold for
    /// a NaN).
    fn never_zero(self) -> bool {
        self.lo > 0.0 || self.hi < 0.0
    }

    /// Whether a power of two, of either sign, is in it.
    fn power_of_two(self) -> bool {
        let r = self.abs();
        let below = f32::from_bits(r.hi.min(f32::MAX).to_bits() & 0x7F80_0000);
        below > 0.0 && below >= r.lo
    }

    fn neg(self) -> Self {
        Self::new(-self.hi, -self.lo, self.nan)
    }

    fn abs(self) -> Self {
        if self.lo >= 0.0 {
            self
        } else if self.hi <= 0.0 {
            self.neg()
        } else {
            Self::new(0.0, self.hi.max(-self.lo), self.nan)
        }
    }

    fn add(self, o: Self) -> Self {
        let inf = f32::INFINITY;
        let nan = self.nan
            || o.nan
            || (self.hi == inf && o.lo == -inf)
            || (self.lo == -inf && o.hi == inf);
        Self::around(
            f64::from(self.lo) + f64::from(o.lo),
            f64::from(self.hi) + f64::from(o.hi),
            nan,
        )
    }

    fn mul(self, o: Self) -> Self {
        let infinite = |r: Self| r.lo == f32::NEG_INFINITY || r.hi == f32::INFINITY;
        if (!self.never_zero() && infinite(o)) || (!o.never_zero() && infinite(self)) {
            return Self::ANY;
        }
        let of = |x: f32, y: f32| f64::from(x) * f64::from(y);
        let corners = [
            of(self.lo, o.lo),
            of(self.lo, o.hi),
            of(self.hi, o.lo),
            of(self.hi, o.hi),
        ];
        Self::around(
            corners.into_iter().fold(f64::INFINITY, f64::min),
            corners.into_iter().fold(f64::NEG_INFINITY, f64::max),
            self.nan || o.nan,
        )
    }

    /// The quotient, on a host that may multiply by a rounded reciprocal (a zero for a divisor
    /// whose reciprocal is a denormal).
    fn div(self, o: Self) -> Self {
        if !self.finite() || !o.never_zero() {
            return Self::ANY;
        }
        let (n, d) = (self.abs(), o.abs());
        let hi = f64::from(n.hi) / f64::from(d.lo) * (1.0 + SLACK);
        let lo = if f64::from(d.hi) > 2f64.powi(125) {
            0.0
        } else {
            f64::from(n.lo) / f64::from(d.hi) * (1.0 - SLACK)
        };
        let size = Self::around(lo, hi, o.nan);
        if self.lo < 0.0 && self.hi > 0.0 {
            size.or(size.neg())
        } else if (self.lo < 0.0) == (o.lo < 0.0) {
            size
        } else {
            size.neg()
        }
    }

    /// `FMax`: of a NaN and a number the number.
    fn max(self, o: Self) -> Self {
        let mut lo = self.lo.max(o.lo);
        if self.nan {
            lo = lo.min(o.lo);
        }
        if o.nan {
            lo = lo.min(self.lo);
        }
        Self::new(lo, self.hi.max(o.hi), self.nan && o.nan)
    }

    fn min(self, o: Self) -> Self {
        self.neg().max(o.neg()).neg()
    }

    /// `dx.op.unary.f32` with this code.
    fn unary(self, code: i64) -> Self {
        let (lo, hi) = (f64::from(self.lo), f64::from(self.hi));
        let negative = self.nan || self.lo < 0.0;
        match code {
            // FAbs.
            6 => self.abs(),
            // Saturate: a NaN gives 0.
            7 => self.max(Self::ZERO).min(Self::ONE),
            // Cos, Sin: over the angles D3D asks for a result of (100 pi).
            12 | 13 if self.finite() && lo >= -314.0 && hi <= 314.0 => {
                Self::around(-1.0 - SLACK, 1.0 + SLACK, false)
            }
            // Exp (of 2). Of a logarithm that is a NaN the driver may give what that is of.
            21 if !self.nan => Self::around(
                if lo < -125.0 {
                    0.0
                } else {
                    lo.exp2() * (1.0 - SLACK)
                },
                if hi >= 127.0 {
                    f64::INFINITY
                } else {
                    hi.exp2() * (1.0 + SLACK)
                },
                false,
            ),
            // Frc.
            22 => Self::new(0.0, 1.0, !self.finite()),
            // Log (of 2): of a zero, minus infinity.
            23 => {
                let log = |x: f64| x.max(f64::from(TINY)).log2();
                Self::around(
                    if self.lo > 0.0 {
                        log(lo) - SLACK * 128.0
                    } else {
                        f64::NEG_INFINITY
                    },
                    log(hi) + SLACK * 128.0,
                    negative,
                )
            }
            // Sqrt.
            24 => Self::around(
                lo.max(0.0).sqrt() * (1.0 - SLACK),
                hi.max(0.0).sqrt() * (1.0 + SLACK),
                negative,
            ),
            // Rsqrt: of a zero, an infinity of its sign.
            25 if self.lo > 0.0 => Self::around(
                hi.sqrt().recip() * (1.0 - SLACK),
                lo.sqrt().recip() * (1.0 + SLACK),
                self.nan,
            ),
            // The roundings to a whole number.
            26..=29 => Self::new(self.lo.floor(), self.hi.ceil(), self.nan),
            _ => Self::ANY,
        }
    }
}

/// The `dx.op` functions the proofs know, by function.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Known {
    Unary,
    Binary,
    Tertiary,
    /// Of a value, whether it is a NaN, an infinity, finite or normal.
    Special,
    /// The first lane's value.
    First,
    /// Any other of nothing but its operands.
    Pure,
    Other,
}

const FMAX: i64 = 35;
const FMIN: i64 = 36;
const FMAD: i64 = 46;

/// What is read of a value: anything of it (`any`); and, where it is a zero or a denormal, which
/// of these it is (`zero`).
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Sign {
    zero: bool,
    any: bool,
}

impl Sign {
    const READ: Self = Self {
        zero: true,
        any: true,
    };

    fn or(self, o: Self) -> Self {
        Self {
            zero: self.zero || o.zero,
            any: self.any || o.any,
        }
    }

    /// All of an operand, where anything of the result.
    fn all(self) -> Self {
        Self {
            zero: self.any,
            any: self.any,
        }
    }

    /// Of an operand anything but which zero it is.
    fn blind(self) -> Self {
        Self {
            zero: false,
            any: self.any,
        }
    }
}

/// A legacy multiply as `Lower::legacy_mul` writes it: `select(tests, +0, product)`.
#[derive(Clone, Copy)]
struct Site {
    product: V,
    factors: [V; 2],
    /// Whether each factor is tested for zero.
    tested: [bool; 2],
}

impl Module {
    /// [`super::LEGACY`].
    pub(super) fn plain_legacy_multiplies(&mut self) {
        if self.blocks.is_empty() {
            return;
        }
        let order = self.dominator_tree().order;
        let mut sites = Vec::new();
        for &b in &order {
            for &i in &self.blocks[b].body {
                if let Some(site) = self.legacy_site(i) {
                    sites.push((i, site));
                }
            }
        }
        if sites.is_empty() {
            return;
        }
        let known = self.known_funcs();
        let Some(ranges) = self.float_ranges(&order, &known) else {
            return;
        };
        let signs = self.signs_read(&order, &known, &ranges);
        let constant = self.known_to_drivers(&order, &known);
        // Every fact holds in the module as it is and with any of the multiplies below plain
        // ([`Self::float_range`] of a site, [`Self::read_signs`]), so each is decided alone.
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut done = 0;
        for (i, site) in sites {
            let [a, b] = site.factors.map(|v| self.range_of(v, &ranges));
            // Whether a zero for `x` gives a zero: it is not asked for, never one, or `y` finite.
            let zero =
                |k: usize, x: Range, y: Range| !site.tested[k] || x.never_zero() || y.finite();
            let power = |v: V, r: Range| {
                r.power_of_two()
                    && match v {
                        V::Inst(i) => constant[i as usize],
                        _ => true,
                    }
            };
            if !signs[i as usize].zero
                && zero(0, a, b)
                && zero(1, b, a)
                && !power(site.factors[0], a)
                && !power(site.factors[1], b)
            {
                repl[i as usize] = Some(site.product);
                done += 1;
            }
        }
        if done != 0 {
            let (blocks, insts) = (&self.blocks, &mut self.insts);
            for &i in blocks
                .iter()
                .flat_map(|blk| blk.phis.iter().chain(&blk.body))
            {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        #[cfg(test)]
        DONE.with(|d| d.set(d.get() + done));
    }

    fn known_funcs(&self) -> Vec<Known> {
        self.funcs
            .iter()
            .map(|f| match f.name.as_str() {
                "dx.op.unary.f32" => Known::Unary,
                "dx.op.binary.f32" => Known::Binary,
                "dx.op.tertiary.f32" => Known::Tertiary,
                "dx.op.isSpecialFloat.f32" => Known::Special,
                "dx.op.waveReadLaneFirst.i32" | "dx.op.waveReadLaneFirst.f32" => Known::First,
                "dx.op.legacyF16ToF32"
                | "dx.op.unary.i32"
                | "dx.op.unaryBits.i32"
                | "dx.op.binary.i32" => Known::Pure,
                _ => Known::Other,
            })
            .collect()
    }

    /// Per instruction of the reached blocks: whether a driver may come to know its value, made of
    /// constants alone. Also where that is one arm of a select or a join: it may take the arms
    /// apart, or the first pass of a loop.
    fn known_to_drivers(&self, order: &[usize], known: &[Known]) -> Vec<bool> {
        let mut constant = vec![false; self.insts.len()];
        loop {
            let mut changed = false;
            for &b in order {
                for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    let is = |v: V| match v {
                        V::Const(_) => true,
                        V::Inst(i) => constant[i as usize],
                        _ => false,
                    };
                    let new = match &self.insts[i as usize].op {
                        &Op::Bin(_, a, b) | &Op::Cmp(_, a, b) => is(a) && is(b),
                        &Op::Cast(_, x) => is(x),
                        &Op::Select(_, t, f) => {
                            // Not for a zero that takes the place of some values.
                            let arm = |v: V| is(v) && self.word_k(v) != Some(0);
                            arm(t) || arm(f) || (is(t) && is(f))
                        }
                        Op::Phi(incoming) => incoming.iter().any(|&(v, _)| is(v)),
                        Op::Call(f, args) => {
                            known[*f as usize] != Known::Other && args.iter().all(|&v| is(v))
                        }
                        _ => false,
                    };
                    if new && !constant[i as usize] {
                        constant[i as usize] = true;
                        changed = true;
                    }
                }
            }
            if !changed {
                return constant;
            }
        }
    }

    /// The legacy multiply whose result instruction `i` is.
    fn legacy_site(&self, i: u32) -> Option<Site> {
        let Op::Select(c, zero, product) = self.insts[i as usize].op else {
            return None;
        };
        if self.rv_float_bits(zero) != Some(0) {
            return None;
        }
        let V::Inst(p) = product else { return None };
        let Op::Bin(Bin::Mul, a, b) = self.insts[p as usize].op else {
            return None;
        };
        let V::Inst(t) = c else { return None };
        let mut site = Site {
            product,
            factors: [a, b],
            tested: [false; 2],
        };
        let tests = match self.insts[t as usize].op {
            Op::Bin(Bin::Or, x, y) => [Some(x), Some(y)],
            _ => [Some(c), None],
        };
        for test in tests.into_iter().flatten() {
            let V::Inst(t) = test else { return None };
            let Op::Cmp(pred::OEQ, x, k) = self.insts[t as usize].op else {
                return None;
            };
            if self.rv_float_bits(k)? & 0x7FFF_FFFF != 0 || !site.factors.contains(&x) {
                return None;
            }
            for (k, &v) in site.factors.iter().enumerate() {
                site.tested[k] |= v == x;
            }
        }
        Some(site)
    }

    /// The two values a host minimum or maximum picks from, and which it is (`max`).
    fn min_max(&self, v: V, known: &[Known]) -> Option<(bool, V, V)> {
        let V::Inst(i) = v else { return None };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        let &[code, a, b] = args.as_slice() else {
            return None;
        };
        match (known[*f as usize], self.int_value(code)?) {
            (Known::Binary, FMAX) => Some((true, a, b)),
            (Known::Binary, FMIN) => Some((false, a, b)),
            _ => None,
        }
    }

    /// The bits of a 32-bit constant.
    fn word_k(&self, v: V) -> Option<u32> {
        match self.int_k(v) {
            Some((32, k)) => Some(k as u32),
            Some(_) => None,
            None => self.rv_float_bits(v),
        }
    }

    /// Whether `select(c, t, f)` is a minimum or maximum with the console's order of zeros, as
    /// `Lower::max_min` writes it: `f` is the host's of `a` and `b`, and where both are zeros `t`,
    /// the `or` or `and` of their bits, stands in for it. Also with the `or` and the `and` folded
    /// where one of the two is +0.
    fn picks_zeros(&self, c: V, t: V, f: V, known: &[Known]) -> bool {
        let Some((max, a, b)) = self.min_max(self.rv_bits(f), known) else {
            return false;
        };
        let (a, b) = (self.rv_bits(a), self.rv_bits(b));
        let (ka, kb) = (self.word_k(a), self.word_k(b));
        let same = |x: V, y: V, ky: Option<u32>| x == y || (ky.is_some() && self.word_k(x) == ky);
        let joined = |v: V, op: Bin| {
            let v = self.rv_bits(v);
            if let V::Inst(i) = v
                && let Op::Bin(o, x, y) = self.insts[i as usize].op
                && o == op
            {
                let (x, y) = (self.rv_bits(x), self.rv_bits(y));
                if (same(x, a, ka) && same(y, b, kb)) || (same(x, b, kb) && same(y, a, ka)) {
                    return true;
                }
            }
            match (op, ka, kb) {
                (Bin::Or, _, Some(0)) => same(v, a, ka),
                (Bin::Or, Some(0), _) => same(v, b, kb),
                (Bin::And, _, Some(0)) | (Bin::And, Some(0), _) => self.word_k(v) == Some(0),
                _ => false,
            }
        };
        let V::Inst(c) = c else { return false };
        let Op::Cmp(pred::EQ, size, none) = self.insts[c as usize].op else {
            return false;
        };
        let V::Inst(size) = size else { return false };
        let Op::Bin(Bin::And, x, y) = self.insts[size as usize].op else {
            return false;
        };
        let either = match (self.word_k(x), self.word_k(y)) {
            (_, Some(0x7FFF_FFFF)) => x,
            (Some(0x7FFF_FFFF), _) => y,
            _ => return false,
        };
        self.word_k(none) == Some(0)
            && joined(either, Bin::Or)
            && joined(t, if max { Bin::And } else { Bin::Or })
    }

    fn range_of(&self, v: V, ranges: &[Option<Range>]) -> Range {
        match v {
            V::Const(_) => self.word_k(v).map_or(Range::ANY, Range::of),
            V::Inst(i) => ranges[i as usize].unwrap_or(Range::ANY),
            _ => Range::ANY,
        }
    }

    /// The range of every 32-bit value of the reached blocks (`order`): the least fixed point from
    /// nothing up, so what a loop carries is what every pass of it can carry. None where it is not
    /// found in [`ROUNDS`].
    fn float_ranges(&self, order: &[usize], known: &[Known]) -> Option<Vec<Option<Range>>> {
        let mut ranges: Vec<Option<Range>> = vec![None; self.insts.len()];
        for round in 0..ROUNDS {
            let mut changed = false;
            for &b in order {
                for &p in &self.blocks[b].phis {
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        continue;
                    };
                    let old = ranges[p as usize];
                    let mut new = old;
                    for &(v, _) in incoming {
                        // Not computed yet (a loop's next value), or in a block nothing reaches.
                        if matches!(v, V::Inst(i) if ranges[i as usize].is_none()) {
                            continue;
                        }
                        let r = self.range_of(v, &ranges);
                        new = Some(new.map_or(r, |n| n.or(r)));
                    }
                    let Some(mut new) = new else { continue };
                    if let Some(old) = old {
                        if old.same(new) {
                            continue;
                        }
                        if round >= WIDEN {
                            if new.lo != old.lo {
                                new.lo = if new.lo >= 0.0 {
                                    0.0
                                } else {
                                    f32::NEG_INFINITY
                                };
                            }
                            if new.hi != old.hi {
                                new.hi = if new.hi <= 0.0 { 0.0 } else { f32::INFINITY };
                            }
                        }
                    }
                    ranges[p as usize] = Some(new);
                    changed = true;
                }
                for &i in &self.blocks[b].body {
                    let new = self.float_range(i, known, &ranges);
                    if ranges[i as usize].is_none_or(|old| !old.same(new)) {
                        ranges[i as usize] = Some(new);
                        changed = true;
                    }
                }
            }
            if !changed {
                return Some(ranges);
            }
        }
        None
    }

    /// What instruction `i` can give, its operands being in `ranges`.
    fn float_range(&self, i: u32, known: &[Known], ranges: &[Option<Range>]) -> Range {
        let inst = &self.insts[i as usize];
        let float = match self.types[inst.ty.0 as usize] {
            TypeDef::Float => true,
            TypeDef::Int(32) => false,
            _ => return Range::ANY,
        };
        let of = |v: V| self.range_of(v, ranges);
        match &inst.op {
            &Op::Bin(op, a, b) if float => match op {
                Bin::Add => of(a).add(of(b)),
                Bin::Sub => of(a).add(of(b).neg()),
                Bin::Mul => of(a).mul(of(b)),
                Bin::SDiv => of(a).div(of(b)),
                _ => Range::ANY,
            },
            // Integer operations on a float's sign bit.
            &Op::Bin(op, a, b) => {
                let (x, k) = match (self.word_k(a), self.word_k(b)) {
                    (_, Some(k)) => (a, k),
                    (Some(k), _) => (b, k),
                    _ => return Range::ANY,
                };
                match (op, k) {
                    (Bin::And, 0x7FFF_FFFF) => of(x).abs(),
                    (Bin::Or, 0x8000_0000) => of(x).abs().neg(),
                    (Bin::Xor, 0x8000_0000) => of(x).neg(),
                    _ => Range::ANY,
                }
            }
            &Op::Cast(op, x) => match (op, &self.types[self.type_of(x).0 as usize]) {
                (Cast::Bitcast, TypeDef::Float | TypeDef::Int(32)) => of(x),
                (Cast::UiToFp | Cast::SiToFp, &TypeDef::Int(bits)) if bits <= 32 => {
                    let max = self.unsigned_max(x, bits, 4);
                    let half = (mask(bits) >> 1) + 1;
                    if op == Cast::UiToFp || max < half {
                        Range::around(0.0, max as f64, false)
                    } else {
                        Range::around(-(half as f64), half as f64, false)
                    }
                }
                _ => Range::ANY,
            },
            &Op::Select(c, t, f) => {
                if let Some(site) = self.legacy_site(i) {
                    // With its tests or plain: a NaN only from a factor (it is made plain only
                    // where a zero gives a zero). Not so where a test is missing (the clean-up's
                    // of a constant denormal, which a host may read as a zero).
                    let [a, b] = site.factors.map(of);
                    let mut r = a.mul(b).or(Range::ZERO);
                    if (site.tested[0] || a.never_zero()) && (site.tested[1] || b.never_zero()) {
                        r.nan = a.nan || b.nan;
                    }
                    return r;
                }
                if self.picks_zeros(c, t, f, known) {
                    return of(f);
                }
                // The median of three (`Lower::med3`): one arm where an operand is a NaN.
                if let Some(x) = self.rv_nan_test(c) {
                    return self
                        .range_under_nan(t, x, known, ranges, 4)
                        .unwrap_or(Range::ANY)
                        .or(of(f));
                }
                of(t).or(of(f))
            }
            Op::Call(f, args) => {
                let code = args.first().and_then(|&c| self.int_value(c));
                match (known[*f as usize], code, &args[args.len().min(1)..]) {
                    (Known::Unary, Some(code), &[x]) => of(x).unary(code),
                    (Known::Binary, Some(FMAX), &[a, b]) => of(a).max(of(b)),
                    (Known::Binary, Some(FMIN), &[a, b]) => of(a).min(of(b)),
                    // Rounded once or twice, as the host has it: the range of the product holds
                    // the exact one too.
                    (Known::Tertiary, Some(FMAD), &[a, b, c]) => of(a).mul(of(b)).add(of(c)),
                    (Known::First, _, &[x]) => of(x),
                    _ => Range::ANY,
                }
            }
            _ => Range::ANY,
        }
    }

    /// What `v`, minimums and maximums over the value with the bits `x`, can be where `x` is a NaN;
    /// None where it is that NaN.
    fn range_under_nan(
        &self,
        v: V,
        x: V,
        known: &[Known],
        ranges: &[Option<Range>],
        depth: u32,
    ) -> Option<Range> {
        if self.rv_bits(v) == x {
            return None;
        }
        if depth > 0
            && let Some((max, a, b)) = self.min_max(v, known)
        {
            let of = |v: V| self.range_under_nan(v, x, known, ranges, depth - 1);
            return match (of(a), of(b)) {
                (Some(a), Some(b)) => Some(if max { a.max(b) } else { a.min(b) }),
                (a, b) => a.or(b),
            };
        }
        Some(self.range_of(v, ranges))
    }

    /// Per instruction of the reached blocks what is read of its result: whether what is stored,
    /// output, loaded by, or branched on would be different, from the readers back.
    fn signs_read(&self, order: &[usize], known: &[Known], ranges: &[Option<Range>]) -> Vec<Sign> {
        let mut signs = vec![Sign::default(); self.insts.len()];
        let mut work = Vec::new();
        for &b in order {
            let blk = &self.blocks[b];
            work.extend(blk.phis.iter().chain(&blk.body).copied());
            if let Some(Term::CondBr(V::Inst(c), ..)) = blk.term {
                signs[c as usize] = Sign::READ;
            }
        }
        while let Some(i) = work.pop() {
            let result = signs[i as usize];
            self.read_signs(i, result, known, ranges, |v, read| {
                if let V::Inst(v) = v {
                    let old = signs[v as usize];
                    let new = old.or(read);
                    if new != old {
                        signs[v as usize] = new;
                        work.push(v);
                    }
                }
            });
        }
        signs
    }

    /// What instruction `i` reads of each operand, `result` being read of its own result. Several
    /// operands may be another zero or denormal at once: each is let through (`result`) only where
    /// the result is then another zero or denormal too, and nothing else.
    fn read_signs(
        &self,
        i: u32,
        result: Sign,
        known: &[Known],
        ranges: &[Option<Range>],
        mut reads: impl FnMut(V, Sign),
    ) {
        let inst = &self.insts[i as usize];
        let float = matches!(self.types[inst.ty.0 as usize], TypeDef::Float);
        match &inst.op {
            &Op::Bin(op, a, b) if float => match op {
                // Lost in a sum with what is never one.
                Bin::Add | Bin::Sub => {
                    for (x, other) in [(a, b), (b, a)] {
                        let lost = self.range_of(other, ranges).never_zero();
                        reads(x, if lost { result.blind() } else { result });
                    }
                }
                Bin::Mul => {
                    reads(a, result);
                    reads(b, result);
                }
                Bin::SDiv => {
                    reads(a, result);
                    reads(b, result.all());
                }
                _ => {
                    reads(a, result.all());
                    reads(b, result.all());
                }
            },
            // The sign bit cleared, set or changed, or anything else.
            &Op::Bin(op, a, b) => {
                for (x, other) in [(a, b), (b, a)] {
                    let sign = matches!(
                        (op, self.word_k(other)),
                        (Bin::And, Some(0x7FFF_FFFF)) | (Bin::Or | Bin::Xor, Some(0x8000_0000))
                    );
                    reads(x, if sign { result } else { result.all() });
                }
            }
            &Op::Cast(op, x) => {
                let from = &self.types[self.type_of(x).0 as usize];
                let to = &self.types[inst.ty.0 as usize];
                reads(
                    x,
                    match (op, from, to) {
                        (Cast::Bitcast, TypeDef::Float, TypeDef::Int(32))
                        | (Cast::Bitcast, TypeDef::Int(32), TypeDef::Float) => result,
                        (Cast::FpToUi | Cast::FpToSi, ..) => result.blind(),
                        _ => result.all(),
                    },
                );
            }
            // All compare equal as floats, and none is a NaN.
            &Op::Cmp(p, a, b) => {
                let blind = p <= pred::TRUE || self.rv_nan_test(V::Inst(i)).is_some();
                let read = if blind { result.blind() } else { result.all() };
                reads(a, read);
                reads(b, read);
            }
            &Op::Select(c, t, f) => {
                // A minimum or maximum: what stands in for two zeros is itself a zero there, and
                // what the host gives where one of them is a denormal instead a zero or a denormal.
                let zeros = self.picks_zeros(c, t, f, known).then_some(Sign {
                    zero: result.zero,
                    any: result.zero,
                });
                reads(c, zeros.unwrap_or(result.all()));
                reads(t, zeros.unwrap_or(result));
                reads(f, result);
            }
            Op::Phi(incoming) => incoming.iter().for_each(|&(v, _)| reads(v, result)),
            Op::Call(f, args) => {
                let code = args.first().and_then(|&c| self.int_value(c));
                let read = match (known[*f as usize], code) {
                    // FAbs, Saturate; FMax, FMin; FMad.
                    (Known::Unary, Some(6 | 7))
                    | (Known::Binary, Some(FMAX | FMIN))
                    | (Known::Tertiary, Some(FMAD))
                    | (Known::First, _) => result,
                    // Cos, Exp: 1 for all. Whether it is a NaN, an infinity, finite or normal.
                    (Known::Unary, Some(12 | 21)) | (Known::Special, Some(8..=11)) => {
                        result.blind()
                    }
                    (Known::Other, _) => Sign::READ,
                    _ => result.all(),
                };
                args.iter().for_each(|&v| reads(v, read));
            }
            op => super::for_each_operand(op, |v| reads(v, Sign::READ)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Term, Ty};
    use super::super::{ALL, DEAD, LEGACY, MODULE};
    use super::*;

    mod fast;

    /// How a host does what D3D12 leaves open.
    #[derive(Clone, Copy, Debug)]
    struct Host {
        /// Denormals read and written as zeros.
        flush: bool,
        /// Which of two zeros a minimum or maximum gives: the first, the second, a +0 or a -0
        /// where one of them is that, or by order (-0 below +0).
        tie: u8,
        /// `FMad` rounds once.
        fused: bool,
        /// Units in the last place a special function is off by.
        off: i32,
        /// Bends the rules as the drivers known to do: a sum with a zero, and a product with or a
        /// quotient by 1 or -1, is the other value as it is; a minimum or maximum gives the value
        /// it picks as it is; a product by a power of two is rounded once with the sum it is in.
        loose: bool,
    }

    const fn host(flush: bool, tie: u8, fused: bool, off: i32, loose: bool) -> Host {
        Host {
            flush,
            tie,
            fused,
            off,
            loose,
        }
    }

    const HOSTS: [Host; 11] = [
        host(true, 0, true, 0, false),
        host(true, 1, false, 2, false),
        host(true, 2, true, -2, false),
        host(false, 3, false, 1, false),
        host(false, 1, true, -1, false),
        host(false, 0, false, 0, false),
        host(true, 0, false, 0, true),
        host(true, 4, true, 1, true),
        host(true, 1, false, 0, true),
        host(false, 4, true, 0, true),
        host(false, 3, false, -1, true),
    ];

    impl Host {
        fn read(self, x: f32) -> f32 {
            if self.flush && x.is_subnormal() {
                0.0f32.copysign(x)
            } else {
                x
            }
        }

        fn write(self, x: f32) -> u32 {
            if x.is_nan() {
                0x7FC0_0000
            } else {
                self.read(x).to_bits()
            }
        }

        /// Which of the two values, as they come, a minimum or maximum gives.
        fn pick(self, max: bool, a: f32, b: f32) -> f32 {
            let (x, y) = (self.read(a), self.read(b));
            if x.is_nan() {
                b
            } else if y.is_nan() {
                a
            } else if x == y {
                let plus = match self.tie {
                    0 => return a,
                    1 => return b,
                    2 => true,
                    3 => false,
                    _ => max,
                };
                if y.is_sign_positive() == plus && x.is_sign_positive() != plus {
                    b
                } else {
                    a
                }
            } else if (x > y) == max {
                a
            } else {
                b
            }
        }

        /// The bits of a result that is one of the operands.
        fn moved(self, x: f32) -> u32 {
            if x.is_nan() || !self.loose {
                self.write(x)
            } else {
                x.to_bits()
            }
        }

        /// `a op b`, as they come.
        fn arithmetic(self, op: Bin, a: f32, b: f32) -> u32 {
            let (x, y) = (self.read(a), self.read(b));
            if self.loose {
                match op {
                    Bin::Add if y == 0.0 => return self.moved(a),
                    Bin::Add if x == 0.0 => return self.moved(b),
                    Bin::Sub if y == 0.0 => return self.moved(a),
                    Bin::Sub if x == 0.0 => return self.moved(-b),
                    Bin::Mul | Bin::SDiv if y.abs() == 1.0 => return self.moved(a * y),
                    Bin::Mul if x.abs() == 1.0 => return self.moved(b * x),
                    _ => {}
                }
            }
            self.write(match op {
                Bin::Add => x + y,
                Bin::Sub => x - y,
                Bin::Mul => x * y,
                Bin::SDiv => x / y,
                _ => panic!("float {op:?}"),
            })
        }

        /// Of a value as it comes, its bits.
        fn unary(self, code: i64, x: f32) -> u32 {
            if code == 7 {
                return self.moved(self.pick(false, self.pick(true, x, 0.0), 1.0));
            }
            let x = self.read(x);
            let special = |r: f64| {
                let r = r as f32;
                if r.is_normal() {
                    f32::from_bits(r.to_bits().wrapping_add_signed(self.off))
                } else {
                    r
                }
            };
            let wide = f64::from(x);
            self.write(match code {
                12 => special(wide.cos()),
                13 => special(wide.sin()),
                21 => special(wide.exp2()),
                22 => x - x.floor(),
                23 if x == 0.0 => f32::NEG_INFINITY,
                23 => special(wide.log2()),
                24 => special(wide.sqrt()),
                25 => special(1.0 / wide.sqrt()),
                26 => x.round_ties_even(),
                27 => x.floor(),
                28 => x.ceil(),
                29 => x.trunc(),
                _ => panic!("unary {code}"),
            })
        }
    }

    /// Whether a driver may know `v`, made of constants.
    fn fixed(m: &Module, v: V, depth: u32) -> bool {
        let V::Inst(i) = v else { return true };
        let is = |v: V| depth > 0 && fixed(m, v, depth - 1);
        match &m.insts[i as usize].op {
            &Op::Bin(_, a, b) => is(a) && is(b),
            &Op::Cast(_, x) => is(x),
            &Op::Select(_, t, f) => is(t) && is(f),
            Op::Phi(incoming) => incoming.iter().any(|&(v, _)| is(v)),
            Op::Call(f, args) => {
                m.funcs[*f as usize].name != "dx.op.loadInput.i32" && args.iter().all(|&v| is(v))
            }
            _ => false,
        }
    }

    /// The factors of `v`, the product of a value and a power of two, 1 or more, that a driver may
    /// know, or such a product's negative or magnitude.
    fn scaled(m: &Module, v: V, value: &impl Fn(V) -> u64) -> Option<(f32, f32)> {
        let V::Inst(i) = v else { return None };
        let float = |v: V| f32::from_bits(value(v) as u32);
        match &m.insts[i as usize].op {
            &Op::Bin(Bin::Mul, a, b) if m.type_of(a) == m.type_of(v) => {
                let k = |v: V| {
                    let k = float(v);
                    (k.is_normal() && k.to_bits() << 9 == 0 && k.abs() >= 1.0 && fixed(m, v, 4))
                        .then_some(k)
                };
                k(b).map(|k| (float(a), k)).or(k(a).map(|k| (float(b), k)))
            }
            &Op::Bin(Bin::Sub, z, x) if m.rv_float_bits(z) == Some(0x8000_0000) => {
                scaled(m, x, value).map(|(x, k)| (-x, k))
            }
            Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.unary.f32" => {
                (m.int_value(args[0]) == Some(6)).then_some(())?;
                scaled(m, args[1], value).map(|(x, k)| (x.abs(), k.abs()))
            }
            _ => None,
        }
    }

    /// Runs `m`: what it stores, and every value it computes (instruction, bits) in order.
    fn run(m: &Module, inputs: &[u32], host: Host) -> (Vec<u32>, Vec<(u32, u64)>) {
        run_with(m, inputs, host, &Noise::default())
    }

    /// What a driver may make of a zero or a denormal: any other, by chance.
    #[derive(Default)]
    struct Noise {
        /// None at all where 0.
        salt: u32,
        /// In the results of these instructions; None for every one, and an exponential of a
        /// logarithm is what that is of.
        at: Option<Vec<bool>>,
    }

    impl Noise {
        fn chance(&self, step: usize) -> u32 {
            let x = (self.salt ^ step as u32).wrapping_mul(0x9E37_79B9);
            (x ^ x >> 15).wrapping_mul(0x85EB_CA6B) >> 7
        }

        fn of(&self, i: u32, step: usize, host: Host, bits: u32) -> u32 {
            let here = self.salt != 0 && self.at.as_ref().is_none_or(|at| at[i as usize]);
            let x = f32::from_bits(bits);
            if !here || !(x == 0.0 || (host.flush && x.is_subnormal())) {
                return bits;
            }
            let chance = self.chance(step);
            match chance & 6 {
                0 if host.flush => (chance << 31) | (chance >> 3 & 0x7F_FFFF),
                _ => chance << 31,
            }
        }
    }

    fn run_with(
        m: &Module,
        inputs: &[u32],
        host: Host,
        noise: &Noise,
    ) -> (Vec<u32>, Vec<(u32, u64)>) {
        let mut vals: Vec<Option<u64>> = vec![None; m.insts.len()];
        let (mut stored, mut seen) = (Vec::new(), Vec::new());
        let (mut at, mut from) = (0usize, usize::MAX);
        loop {
            let value = |vals: &[Option<u64>], v: V| match v {
                V::Const(_) => m
                    .int_k(v)
                    .map(|k| k.1)
                    .or(m.rv_float_bits(v).map(u64::from))
                    .expect("a known constant"),
                V::Inst(i) => vals[i as usize].expect("a computed value"),
                _ => panic!("no value for {v:?}"),
            };
            let joins: Vec<(u32, u64)> = m.blocks[at]
                .phis
                .iter()
                .map(|&p| {
                    let Op::Phi(incoming) = &m.insts[p as usize].op else {
                        unreachable!()
                    };
                    let v = incoming.iter().find(|x| x.1 == from).expect("an edge").0;
                    (p, value(&vals, v))
                })
                .collect();
            for (p, bits) in joins {
                vals[p as usize] = Some(bits);
                seen.push((p, bits));
            }
            for &i in &m.blocks[at].body {
                let inst = &m.insts[i as usize];
                let get = |v: V| value(&vals, v);
                let word = |v: V| get(v) as u32;
                let raw = |v: V| f32::from_bits(word(v));
                let float = |v: V| host.read(raw(v));
                let is_float = |v: V| matches!(m.types[m.type_of(v).0 as usize], TypeDef::Float);
                let bits: u64 = match &inst.op {
                    &Op::Bin(op, a, b) if matches!(m.types[inst.ty.0 as usize], TypeDef::Float) => {
                        let once = host.loose
                            && matches!(op, Bin::Add | Bin::Sub)
                            && float(a) != 0.0
                            && float(b) != 0.0;
                        let scaled = |v: V| scaled(m, v, &get).filter(|_| once);
                        let minus = if op == Bin::Sub { -1.0 } else { 1.0 };
                        u64::from(if let Some((x, k)) = scaled(a) {
                            host.write(host.read(x).mul_add(k, float(b) * minus))
                        } else if let Some((x, k)) = scaled(b) {
                            host.write(host.read(x * minus).mul_add(k, float(a)))
                        } else {
                            host.arithmetic(op, raw(a), raw(b))
                        })
                    }
                    &Op::Bin(op, a, b) => {
                        let bits = m.int_bits(inst.ty).expect("an integer");
                        let (a, b) = (get(a), get(b));
                        mask(bits)
                            & match op {
                                Bin::Add => a.wrapping_add(b),
                                Bin::Sub => a.wrapping_sub(b),
                                Bin::Mul => a.wrapping_mul(b),
                                Bin::And => a & b,
                                Bin::Or => a | b,
                                Bin::Xor => a ^ b,
                                Bin::Shl => a << b,
                                Bin::LShr => a >> b,
                                _ => panic!("integer {op:?}"),
                            }
                    }
                    &Op::Cast(op, x) => match op {
                        Cast::Bitcast | Cast::ZExt => get(x),
                        Cast::FpToUi => u64::from(float(x) as u32),
                        Cast::FpToSi => u64::from(float(x) as i32 as u32),
                        Cast::UiToFp => u64::from((word(x) as f32).to_bits()),
                        Cast::SiToFp => u64::from((word(x) as i32 as f32).to_bits()),
                        _ => panic!("cast {op:?}"),
                    },
                    &Op::Cmp(p, a, b) if is_float(a) => {
                        let (a, b) = (float(a), float(b));
                        u64::from(if a.is_nan() || b.is_nan() {
                            p & 8 != 0
                        } else {
                            (p & 1 != 0 && a == b) || (p & 2 != 0 && a > b) || (p & 4 != 0 && a < b)
                        })
                    }
                    &Op::Cmp(p, a, b) => {
                        let (a, b) = (get(a), get(b));
                        u64::from(match p {
                            pred::EQ => a == b,
                            pred::NE => a != b,
                            pred::IUGT => a > b,
                            pred::IULT => a < b,
                            pred::IUGE => a >= b,
                            _ => panic!("compare {p}"),
                        })
                    }
                    &Op::Select(c, t, f) => {
                        if get(c) & 1 != 0 {
                            get(t)
                        } else {
                            get(f)
                        }
                    }
                    Op::Call(f, args) => {
                        let code = m.int_value(args[0]).expect("a code");
                        match (m.funcs[*f as usize].name.as_str(), &args[1..]) {
                            ("dx.op.loadInput.i32" | "dx.op.bufferLoad.i32", &[n]) => {
                                u64::from(inputs[word(n) as usize])
                            }
                            ("dx.op.bufferStore.i32", &[x]) => {
                                stored.push(word(x));
                                0
                            }
                            // The sign bit cleared, nothing else.
                            ("dx.op.unary.f32", &[x]) if code == 6 => {
                                u64::from(word(x) & 0x7FFF_FFFF)
                            }
                            ("dx.op.unary.f32", &[x]) => {
                                let of = m.rv_dx(m.rv_bits(x), "dx.op.unary.f32");
                                match of {
                                    Some((23, &[of]))
                                        if code == 21
                                            && noise.salt != 0
                                            && noise.at.is_none()
                                            && noise.chance(seen.len()) & 1 != 0 =>
                                    {
                                        get(of)
                                    }
                                    _ => u64::from(host.unary(code, raw(x))),
                                }
                            }
                            ("dx.op.binary.f32", &[a, b]) => {
                                u64::from(host.moved(host.pick(code == FMAX, raw(a), raw(b))))
                            }
                            ("dx.op.tertiary.f32", &[a, b, c]) => {
                                let (a, b, c) = (float(a), float(b), float(c));
                                u64::from(host.write(if host.fused {
                                    a.mul_add(b, c)
                                } else {
                                    host.read(a * b) + c
                                }))
                            }
                            ("dx.op.waveReadLaneFirst.i32", &[x]) => get(x),
                            (name, _) => panic!("call {name}"),
                        }
                    }
                    op => panic!("no value for {op:?}"),
                };
                let bits = if matches!(m.types[inst.ty.0 as usize], TypeDef::Float) {
                    u64::from(noise.of(i, seen.len(), host, bits as u32))
                } else {
                    bits
                };
                vals[i as usize] = Some(bits);
                seen.push((i, bits));
            }
            let next = match m.blocks[at].term.expect("an end") {
                Term::Ret => return (stored, seen),
                Term::Br(t) => t,
                Term::CondBr(c, t, f) => {
                    if value(&vals, c) & 1 != 0 {
                        t
                    } else {
                        f
                    }
                }
            };
            (from, at) = (at, next);
        }
    }

    /// Writes code as `Lower` does.
    struct Code {
        m: Module,
        at: usize,
    }

    impl Code {
        fn new() -> Self {
            let mut m = Module::default();
            let at = m.new_block();
            Self { m, at }
        }

        fn call(&mut self, name: &str, attr: Attr, ret: Ty, code: u32, args: &[V]) -> V {
            let i32t = self.m.int(32);
            let params = std::iter::once(i32t)
                .chain(args.iter().map(|&a| self.m.type_of(a)))
                .collect();
            let ty = self.m.func_ty(ret, params);
            self.m.ptr(ty);
            let f = self.m.function(name, ty, Some(attr), false);
            let mut all = vec![self.m.i32(code)];
            all.extend_from_slice(args);
            self.m.call(self.at, f, all)
        }

        fn k(&mut self, x: f32) -> V {
            self.m.f32(x.to_bits())
        }

        fn input(&mut self, n: u32) -> V {
            let (t, n) = (self.m.int(32), self.m.i32(n));
            let x = self.call("dx.op.loadInput.i32", Attr::ReadNone, t, 4, &[n]);
            self.float(x)
        }

        fn store(&mut self, x: V) {
            let x = self.bits(x);
            let void = self.m.void();
            self.call("dx.op.bufferStore.i32", Attr::NoUnwind, void, 69, &[x]);
        }

        fn float(&mut self, x: V) -> V {
            let t = self.m.float();
            self.m.cast(self.at, Cast::Bitcast, x, t)
        }

        fn bits(&mut self, x: V) -> V {
            let t = self.m.int(32);
            if self.m.type_of(x) == t {
                x
            } else {
                self.m.cast(self.at, Cast::Bitcast, x, t)
            }
        }

        fn bin(&mut self, op: Bin, a: V, b: V) -> V {
            self.m.bin(self.at, op, a, b)
        }

        fn unary(&mut self, code: u32, x: V) -> V {
            let t = self.m.float();
            self.call("dx.op.unary.f32", Attr::ReadNone, t, code, &[x])
        }

        fn binary(&mut self, code: i64, a: V, b: V) -> V {
            let t = self.m.float();
            self.call("dx.op.binary.f32", Attr::ReadNone, t, code as u32, &[a, b])
        }

        fn fmad(&mut self, a: V, b: V, c: V) -> V {
            let t = self.m.float();
            self.call(
                "dx.op.tertiary.f32",
                Attr::ReadNone,
                t,
                FMAD as u32,
                &[a, b, c],
            )
        }

        fn first(&mut self, x: V) -> V {
            let (t, x) = (self.m.int(32), self.bits(x));
            let r = self.call("dx.op.waveReadLaneFirst.i32", Attr::NoUnwind, t, 118, &[x]);
            self.float(r)
        }

        /// `Lower::legacy_mul`.
        fn legacy(&mut self, a: V, b: V) -> V {
            let m = self.bin(Bin::Mul, a, b);
            let zero = self.k(0.0);
            let az = self.m.cmp(self.at, pred::OEQ, a, zero);
            let bz = self.m.cmp(self.at, pred::OEQ, b, zero);
            let z = self.bin(Bin::Or, az, bz);
            self.m.select(self.at, z, zero, m)
        }

        /// `Lower::max_min`.
        fn max_min(&mut self, max: bool, a: V, b: V) -> V {
            let r = self.binary(if max { FMAX } else { FMIN }, a, b);
            let (ia, ib) = (self.bits(a), self.bits(b));
            let either = self.bin(Bin::Or, ia, ib);
            let magnitude = self.m.i32(0x7FFF_FFFF);
            let either = self.bin(Bin::And, either, magnitude);
            let zero = self.m.i32(0);
            let zeros = self.m.cmp(self.at, pred::EQ, either, zero);
            let sign = self.bin(if max { Bin::And } else { Bin::Or }, ia, ib);
            let signed = self.float(sign);
            self.m.select(self.at, zeros, signed, r)
        }

        fn is_nan(&mut self, x: V) -> V {
            let (x, magnitude, inf) = (
                self.bits(x),
                self.m.i32(0x7FFF_FFFF),
                self.m.i32(0x7F80_0000),
            );
            let x = self.bin(Bin::And, x, magnitude);
            self.m.cmp(self.at, pred::IUGT, x, inf)
        }

        /// `Lower::med3`.
        fn med3(&mut self, a: V, b: V, third: V) -> V {
            let lo = self.binary(FMIN, a, b);
            let hi = self.binary(FMAX, a, b);
            let t = self.binary(FMIN, hi, third);
            let median = self.binary(FMAX, lo, t);
            let least = self.binary(FMIN, lo, third);
            let (na, nb, nc) = (self.is_nan(a), self.is_nan(b), self.is_nan(third));
            let nan = self.bin(Bin::Or, na, nb);
            let nan = self.bin(Bin::Or, nan, nc);
            self.m.select(self.at, nan, least, median)
        }

        fn neg(&mut self, x: V) -> V {
            let z = self.k(-0.0);
            self.bin(Bin::Sub, z, x)
        }

        /// The low byte of a value's bits as a float.
        fn byte(&mut self, x: V) -> V {
            let (x, ff, t) = (self.bits(x), self.m.i32(0xFF), self.m.float());
            let x = self.bin(Bin::And, x, ff);
            self.m.cast(self.at, Cast::UiToFp, x, t)
        }

        fn finish(mut self) -> Module {
            self.m.terminate(self.at, Term::Ret);
            self.m
        }
    }

    const EDGES: [u32; 36] = [
        0,
        0x8000_0000,
        1,
        0x8000_0001,
        0x007F_FFFF,
        0x807F_FFFF,
        0x0080_0000,
        0x8080_0000,
        0x0080_0001,
        0x0100_0000,
        0x8100_0000,
        0x3F80_0000,
        0xBF80_0000,
        0x3F7F_FFFF,
        0x3F80_0001,
        0x3F00_0000,
        0xBF00_0000,
        0x4000_0000,
        0xC000_0000,
        0x4380_0000,
        0x3B80_8081,
        0x5F80_0000,
        0xDF80_0000,
        0x1F80_0000,
        0x9F80_0000,
        0x7E80_0000,
        0x7F7F_FFFF,
        0xFF7F_FFFF,
        0x7F80_0000,
        0xFF80_0000,
        0x7FC0_0000,
        0xFFC0_0001,
        0x7F80_0001,
        0x4F7F_FFFE,
        0x2F80_0000,
        0xAF80_0000,
    ];

    /// `f` of every pair of edge values, before and after the pass on every host: the same bits.
    /// Returns how many multiplies the pass made plain.
    fn check(passes: u32, f: impl Fn(&mut Code, V, V)) -> u32 {
        let build = || {
            let mut c = Code::new();
            let (x, y) = (c.input(0), c.input(1));
            f(&mut c, x, y);
            c.finish()
        };
        let (mut before, mut after) = (build(), build());
        before.optimise(passes & !LEGACY);
        DONE.with(|d| d.set(0));
        after.optimise(passes | LEGACY);
        let done = DONE.with(|d| d.get());
        for host in HOSTS {
            for x in EDGES {
                for y in EDGES {
                    let (want, got) = (run(&before, &[x, y], host).0, run(&after, &[x, y], host).0);
                    assert_eq!(want, got, "{x:#010x}, {y:#010x} on {host:?}");
                }
            }
        }
        done
    }

    /// As the lowering writes it, and after the clean-up.
    fn both(f: impl Fn(&mut Code, V, V)) -> u32 {
        let done = check(MODULE, &f);
        assert_eq!(done, check(DEAD, &f));
        done
    }

    type Read = fn(&mut Code, V, V);

    /// Stored through `2^v`, which is 1 for every zero.
    fn blind(c: &mut Code, r: V) {
        let r = c.unary(21, r);
        c.store(r)
    }

    /// What comes from outside can be an infinity or a NaN.
    #[test]
    fn a_multiply_of_two_loaded_values_stays() {
        assert_eq!(
            both(|c, x, y| {
                let r = c.legacy(x, y);
                blind(c, r)
            }),
            0
        );
        // `normalize`: the reciprocal root of a zero is an infinity.
        assert_eq!(
            both(|c, x, _| {
                let d = c.bin(Bin::Mul, x, x);
                let r = c.unary(25, d);
                let r = c.legacy(x, r);
                blind(c, r)
            }),
            0
        );
        // `pow` with a loaded exponent; by itself.
        assert_eq!(
            both(|c, x, y| {
                let l = c.unary(23, x);
                let l = c.legacy(l, y);
                blind(c, l)
            }),
            0
        );
        assert_eq!(
            both(|c, x, _| {
                let r = c.legacy(x, x);
                blind(c, r)
            }),
            0
        );
    }

    #[test]
    fn a_multiply_by_a_constant_is_plain_where_every_reader_is_blind_to_a_zeros_sign() {
        let by = |k: f32, read: Read| {
            both(move |c: &mut Code, x: V, y: V| {
                let k = c.k(k);
                let r = c.legacy(x, k);
                read(c, r, y)
            })
        };
        let blinds: [Read; 9] = [
            |c, r, _| blind(c, r),
            |c, r, _| {
                let t = c.m.int(32);
                let r = c.m.cast(c.at, Cast::FpToSi, r, t);
                c.store(r)
            },
            |c, r, _| {
                let one = c.k(1.0);
                let r = c.bin(Bin::Sub, one, r);
                c.store(r)
            },
            |c, r, y| {
                let q = c.m.cmp(c.at, pred::OLT, r, y);
                let r = c.m.select(c.at, q, y, r);
                blind(c, r)
            },
            |c, r, y| {
                let q = c.is_nan(r);
                let r = c.m.select(c.at, q, y, y);
                c.store(r)
            },
            // Through what gives a zero for a zero.
            |c, r, y| {
                let r = c.unary(6, r);
                let r = c.neg(r);
                let r = c.bin(Bin::Mul, r, y);
                let r = c.unary(7, r);
                let r = c.bin(Bin::Add, r, y);
                blind(c, r)
            },
            |c, r, y| {
                let r = c.max_min(true, r, y);
                let r = c.max_min(false, y, r);
                blind(c, r)
            },
            |c, r, y| {
                let one = c.k(1.0);
                let r = c.med3(r, y, one);
                blind(c, r)
            },
            |c, r, y| {
                let r = c.fmad(y, r, r);
                let r = c.first(r);
                let two = c.k(2.0);
                let r = c.bin(Bin::Add, two, r);
                c.store(r)
            },
        ];
        for (n, read) in blinds.into_iter().enumerate() {
            assert_eq!(by(0.45, read), 1, "reader {n}");
            assert_eq!(by(-3.0, read), 1, "reader {n}");
        }
        // An infinity or a NaN for a constant, or a zero.
        for k in [f32::INFINITY, f32::NAN, 0.0] {
            assert_eq!(by(k, blinds[0]), 0, "{k}");
        }
        let readers: [Read; 14] = [
            |c, r, _| c.store(r),
            |c, r, _| {
                let one = c.k(1.0);
                let r = c.bin(Bin::SDiv, one, r);
                c.store(r)
            },
            |c, r, _| {
                let r = c.unary(25, r);
                blind(c, r)
            },
            // A driver may leave these out, or take them for one another.
            |c, r, _| {
                let zero = c.k(0.0);
                let r = c.bin(Bin::Add, r, zero);
                c.store(r)
            },
            |c, r, _| {
                let zero = c.k(0.0);
                let r = c.bin(Bin::Sub, zero, r);
                c.store(r)
            },
            |c, r, _| {
                let r = c.unary(6, r);
                c.store(r)
            },
            |c, r, _| {
                let r = c.unary(7, r);
                c.store(r)
            },
            // Lost in a sum, but not in one with what may be a zero or a denormal.
            |c, r, y| {
                let r = c.bin(Bin::Add, r, y);
                c.store(r)
            },
            |c, r, y| {
                let r = c.max_min(true, r, y);
                c.store(r)
            },
            |c, r, y| {
                let r = c.fmad(y, r, y);
                c.store(r)
            },
            // Either arm of a select.
            |c, r, y| {
                let q = c.m.cmp(c.at, pred::OLT, r, y);
                let r = c.m.select(c.at, q, r, y);
                c.store(r)
            },
            |c, r, y| {
                let q = c.m.cmp(c.at, pred::OGE, r, y);
                let r = c.m.select(c.at, q, y, r);
                c.store(r)
            },
            // Its bits: put on another value and that passed on, or compared.
            |c, r, _| {
                let (r, k, three) = (c.bits(r), c.k(1.0), c.k(3.0));
                let k = c.bits(k);
                let r = c.bin(Bin::Or, r, k);
                let r = c.float(r);
                let r = c.bin(Bin::Mul, r, three);
                blind(c, r)
            },
            |c, r, y| {
                let (r, y) = (c.bits(r), c.bits(y));
                let q = c.m.cmp(c.at, pred::EQ, r, y);
                let r = c.m.select(c.at, q, r, y);
                let r = c.float(r);
                blind(c, r)
            },
        ];
        for (n, read) in readers.into_iter().enumerate() {
            assert_eq!(by(0.45, read), 0, "reader {n}");
        }
    }

    /// What is branched on is read whatever it decides.
    #[test]
    fn a_branch_reads_the_bits_it_compares() {
        let on = |bits: bool| {
            both(move |c, x, y| {
                let (k, zero, b0) = (c.k(0.45), c.k(0.0), c.m.i32(0));
                let r = c.legacy(x, k);
                let q = if bits {
                    let r = c.bits(r);
                    c.m.cmp(c.at, pred::EQ, r, b0)
                } else {
                    c.m.cmp(c.at, pred::OEQ, r, zero)
                };
                let (then, join) = (c.m.new_block(), c.m.new_block());
                c.m.terminate(c.at, Term::CondBr(q, then, join));
                c.at = then;
                c.store(y);
                c.m.terminate(then, Term::Br(join));
                c.at = join;
            })
        };
        assert_eq!(on(false), 1);
        assert_eq!(on(true), 0);
    }

    /// A driver may leave out a product by 1, and round one by another power of two with what is
    /// around it.
    #[test]
    fn a_multiply_by_what_a_driver_may_know_as_a_power_of_two_stays() {
        let by = |k: fn(&mut Code, V) -> V| {
            both(move |c: &mut Code, x: V, y: V| {
                // `exp2(log2(x) * 1)` is an `x` then.
                let (l, k) = (c.unary(23, x), k(c, y));
                let r = c.legacy(l, k);
                blind(c, r);
                let r = c.legacy(k, x);
                let r = c.unary(6, r);
                let r = c.bin(Bin::Sub, y, r);
                blind(c, r)
            })
        };
        let powers: [fn(&mut Code, V) -> V; 11] = [
            |c, _| c.k(1.0),
            |c, _| c.k(-1.0),
            |c, _| c.k(2.0),
            |c, _| c.k(-0.25),
            |c, _| {
                let k = c.k(256.0);
                c.neg(k)
            },
            |c, _| {
                let (k, half) = (c.k(1.0), c.k(0.5));
                c.bin(Bin::SDiv, k, half)
            },
            |c, _| {
                let k = c.k(1.0);
                c.unary(21, k)
            },
            |c, _| {
                let k = c.k(2.0);
                c.first(k)
            },
            |c, _| {
                let k = c.m.i32(4);
                let t = c.m.float();
                c.m.cast(c.at, Cast::UiToFp, k, t)
            },
            |c, y| {
                let (zero, one) = (c.k(0.0), c.k(1.0));
                let q = c.m.cmp(c.at, pred::OLT, y, zero);
                c.m.select(c.at, q, one, zero)
            },
            |c, y| {
                let (four, b) = (c.k(4.0), c.byte(y));
                let q = c.m.cmp(c.at, pred::OLT, y, four);
                c.m.select(c.at, q, b, four)
            },
        ];
        for (n, k) in powers.into_iter().enumerate() {
            assert_eq!(by(k), 0, "factor {n}");
        }
        let others: [fn(&mut Code, V) -> V; 3] = [
            |c, _| c.k(3.0),
            |c, _| {
                let (k, half) = (c.k(1.5), c.k(0.5));
                c.bin(Bin::SDiv, k, half)
            },
            // Between 1 and 2, but by what is loaded.
            |c, y| {
                let one = c.k(1.0);
                let y = c.unary(7, y);
                c.bin(Bin::Add, y, one)
            },
        ];
        for (n, k) in others.into_iter().enumerate() {
            assert_eq!(by(k), 2, "factor {n}");
        }
        // One that a loop of two passes changes from 1 to 2.
        assert_eq!(
            both(|c, x, _| {
                let (f32t, i32t) = (c.m.float(), c.m.int(32));
                let (one, four, n0, n1) = (c.k(1.0), c.k(4.0), c.m.i32(0), c.m.i32(1));
                let (body, out, before) = (c.m.new_block(), c.m.new_block(), c.at);
                c.m.terminate(before, Term::Br(body));
                c.at = body;
                let (k, n) = (c.m.phi(body, f32t), c.m.phi(body, i32t));
                let l = c.unary(23, x);
                let r = c.legacy(l, k);
                blind(c, r);
                let next = c.bin(Bin::Add, k, one);
                let next = c.binary(FMIN, next, four);
                let again = c.bin(Bin::Add, n, n1);
                let more = c.m.cmp(body, pred::EQ, n, n0);
                for (phi, first, then) in [(k, one, next), (n, n0, again)] {
                    let V::Inst(p) = phi else { unreachable!() };
                    c.m.insts[p as usize].op = Op::Phi(vec![(first, before), (then, body)]);
                }
                c.m.terminate(body, Term::CondBr(more, body, out));
                c.at = out;
            }),
            0
        );
    }

    #[test]
    fn a_multiply_of_values_within_bounds_is_plain() {
        let of = |a: Read2, b: Read2| {
            check(MODULE, move |c: &mut Code, x: V, y: V| {
                let (x, y) = (a(c, x), b(c, y));
                let r = c.legacy(x, y);
                blind(c, r)
            })
        };
        type Read2 = fn(&mut Code, V) -> V;
        let raw: Read2 = |_, x| x;
        let bounded: [Read2; 6] = [
            |c, x| c.unary(7, x),
            |c, x| {
                let x = c.unary(7, x);
                let one = c.k(1.0);
                c.bin(Bin::Sub, one, x)
            },
            // Clamped, also from a NaN.
            |c, x| {
                let (zero, one) = (c.k(0.0), c.k(1.0));
                c.med3(x, zero, one)
            },
            |c, x| {
                let (low, high) = (c.k(-5.0), c.k(5.0));
                let x = c.max_min(true, x, low);
                c.max_min(false, x, high)
            },
            |c, x| c.byte(x),
            |c, x| {
                let (x, k) = (c.byte(x), c.k(1.0e-3));
                let x = c.bin(Bin::Add, x, k);
                c.unary(25, x)
            },
        ];
        for (n, a) in bounded.into_iter().enumerate() {
            assert_eq!(of(a, bounded[(n + 1) % 6]), 1, "{n}");
            // A zero of it may be times an infinity; the last is never one.
            assert_eq!(of(raw, a), u32::from(n == 5), "{n}");
        }
        // Never zero, and so by anything that is not infinite; times it, by nothing loaded.
        let least: Read2 = |c, x| {
            let (x, k) = (c.byte(x), c.k(0.5));
            c.bin(Bin::Add, x, k)
        };
        assert_eq!(of(raw, least), 1);
        // Neither bounded nor never zero.
        let unbounded: [Read2; 5] = [
            |c, x| {
                let k = c.k(5.0);
                c.max_min(true, x, k)
            },
            // The minimum lets a negative infinity through: the reciprocal of a zero of either
            // sign, the exponential of a logarithm the driver leaves out.
            |c, x| {
                let (x, one, three) = (c.byte(x), c.k(1.0), c.k(3.0));
                let x = c.bin(Bin::SDiv, one, x);
                c.max_min(false, x, three)
            },
            |c, x| {
                let (x, three) = (c.byte(x), c.k(3.0));
                let x = c.unary(25, x);
                c.max_min(false, x, three)
            },
            |c, x| {
                let three = c.k(3.0);
                let x = c.unary(23, x);
                let x = c.unary(21, x);
                c.max_min(false, x, three)
            },
            |c, x| {
                let (x, big) = (c.byte(x), c.k(3.0e38));
                c.bin(Bin::Mul, x, big)
            },
        ];
        for (n, a) in unbounded.into_iter().enumerate() {
            assert_eq!(of(a, bounded[0]), 0, "{n}");
        }
    }

    /// What a loop adds up has no bound; what it clamps on every pass has one.
    #[test]
    fn a_loop_is_bounded_by_what_every_pass_can_carry() {
        let sum = |clamped: bool| {
            move |c: &mut Code, x: V, y: V| {
                let (f32t, i32t) = (c.m.float(), c.m.int(32));
                let (big, zero, n0) = (c.k(3.0e38), c.k(0.0), c.m.i32(0));
                let step = c.unary(7, x);
                let step = c.bin(Bin::Mul, step, big);
                let y = c.byte(y);
                let (body, out) = (c.m.new_block(), c.m.new_block());
                let before = c.at;
                c.m.terminate(before, Term::Br(body));
                c.at = body;
                let (acc, n) = (c.m.phi(body, f32t), c.m.phi(body, i32t));
                let next = c.bin(Bin::Add, acc, step);
                let next = if clamped { c.unary(7, next) } else { next };
                let one = c.m.i32(1);
                let n1 = c.bin(Bin::Add, n, one);
                let four = c.m.i32(4);
                let more = c.m.cmp(body, pred::IULT, n1, four);
                for (phi, first, then) in [(acc, zero, next), (n, n0, n1)] {
                    let V::Inst(p) = phi else { unreachable!() };
                    c.m.insts[p as usize].op = Op::Phi(vec![(first, before), (then, body)]);
                }
                c.m.terminate(body, Term::CondBr(more, body, out));
                c.at = out;
                let r = c.legacy(next, y);
                blind(c, r)
            }
        };
        assert_eq!(both(sum(true)), 1);
        assert_eq!(both(sum(false)), 0);
    }

    /// The switch: `LARP_SHADER_OPT=127` is every pass but this one.
    #[test]
    fn the_pass_is_on_unless_switched_off() {
        assert_eq!(ALL, 255);
        assert_ne!(MODULE & LEGACY, 0);
        let sites = |passes: u32| {
            let mut c = Code::new();
            let (x, k) = (c.input(0), c.k(0.45));
            let r = c.legacy(x, k);
            blind(&mut c, r);
            let mut m = c.finish();
            m.optimise(passes);
            m.blocks[0]
                .body
                .iter()
                .filter(|&&i| m.legacy_site(i).is_some())
                .count()
        };
        assert_eq!((sites(ALL), sites(127)), (0, 1));
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let x = self.0 >> 18 ^ self.0;
            ((x >> 27) as u32).rotate_right((self.0 >> 59) as u32)
        }
        fn below(&mut self, n: usize) -> usize {
            self.next() as usize % n
        }
        fn of<T: Copy>(&mut self, from: &[T]) -> T {
            from[self.below(from.len())]
        }
        /// An edge value, or any bits, or a value of a usual size.
        fn word(&mut self) -> u32 {
            match self.below(8) {
                0..=4 => self.of(&EDGES),
                5 => self.next(),
                _ => ((self.next() as i32 as f32) * 2f32.powi(-(self.below(40) as i32) - 10))
                    .to_bits(),
            }
        }
    }

    /// Values to pick from while writing a random program: floats, and conditions.
    struct Pool {
        floats: Vec<V>,
        bools: Vec<V>,
    }

    impl Pool {
        fn float(&self, rng: &mut Rng) -> V {
            // The newest ones more often: longer chains.
            let n = self.floats.len();
            if rng.below(2) == 0 {
                self.floats[n - 1 - rng.below(n.min(4))]
            } else {
                rng.of(&self.floats)
            }
        }
    }

    fn random_steps(c: &mut Code, rng: &mut Rng, pool: &mut Pool, steps: usize) {
        for _ in 0..steps {
            let (a, b, d) = (pool.float(rng), pool.float(rng), pool.float(rng));
            let r = match rng.below(30) {
                0..=5 => c.legacy(a, b),
                6 | 7 => {
                    let k = if rng.below(2) == 0 {
                        c.k(rng.of(&[1.0, 2.0, -0.5, 0.45, 3.0, -1.5]))
                    } else {
                        c.m.f32(rng.word())
                    };
                    if rng.below(2) == 0 {
                        c.legacy(a, k)
                    } else {
                        c.legacy(k, a)
                    }
                }
                8 => {
                    let m = c.legacy(a, b);
                    c.bin(Bin::Add, m, d)
                }
                9 => c.bin(Bin::Add, a, b),
                10 => c.bin(Bin::Sub, a, b),
                11 => c.bin(Bin::Mul, a, b),
                12 => {
                    let one = c.k(1.0);
                    c.bin(Bin::SDiv, if rng.below(3) == 0 { a } else { one }, b)
                }
                13 => c.neg(a),
                14..=16 => c.unary(7, a),
                17 => c.max_min(rng.below(2) == 0, a, b),
                18 => {
                    let k =
                        c.m.f32(rng.of(&[0, 0x8000_0000, 0x3F80_0000, 0x322B_CC77, 0xBF80_0000]));
                    c.max_min(rng.below(2) == 0, a, k)
                }
                19 => c.binary(rng.of(&[FMAX, FMIN]), a, b),
                20 => {
                    let mut ks = [
                        c.k(rng.of(&[0.0, -0.0, 0.25])),
                        c.k(rng.of(&[1.0, 4.0, -1.0])),
                        a,
                    ];
                    ks.swap(2, rng.below(3));
                    c.med3(ks[0], ks[1], ks[2])
                }
                21 => c.unary(rng.of(&[6, 21, 22, 23, 24, 25, 26, 27, 28, 29]), a),
                22 => {
                    let whole = c.unary(26, a);
                    let part = c.bin(Bin::Sub, a, whole);
                    c.unary(rng.of(&[12, 13]), part)
                }
                23 => c.fmad(a, b, d),
                24 => c.byte(a),
                25 => {
                    let (x, t, f) = (c.bits(a), c.m.int(32), c.m.float());
                    match rng.below(4) {
                        0 => c.m.cast(c.at, Cast::SiToFp, x, f),
                        1 => c.m.cast(c.at, Cast::UiToFp, x, f),
                        _ => {
                            let x = c.m.cast(c.at, rng.of(&[Cast::FpToUi, Cast::FpToSi]), a, t);
                            c.m.cast(c.at, Cast::UiToFp, x, f)
                        }
                    }
                }
                26 => {
                    // The bits, by masks of the sign and others.
                    let (x, y) = (c.bits(a), c.bits(b));
                    let k =
                        c.m.i32(rng.of(&[0x7FFF_FFFF, 0x8000_0000, 0xFFFF_0000, 0x7F80_0000]));
                    let y = if rng.below(3) == 0 { y } else { k };
                    let r = c.bin(rng.of(&[Bin::And, Bin::Or, Bin::Xor, Bin::And]), x, y);
                    c.float(r)
                }
                27 => c.first(a),
                28 => {
                    let cond = match rng.below(6) {
                        0 => {
                            let (x, y) = (c.bits(a), c.bits(b));
                            c.m.cmp(c.at, rng.of(&[pred::EQ, pred::NE, pred::IUGT]), x, y)
                        }
                        1 | 2 => c.is_nan(a),
                        _ => {
                            let p = rng.of(&[
                                pred::OEQ,
                                pred::OGT,
                                pred::OGE,
                                pred::OLT,
                                pred::ULE,
                                pred::UNE,
                            ]);
                            c.m.cmp(c.at, p, a, b)
                        }
                    };
                    pool.bools.push(cond);
                    if rng.below(2) == 0 {
                        continue;
                    }
                    c.m.select(c.at, cond, b, d)
                }
                _ => match pool.bools.is_empty() {
                    true => continue,
                    false => {
                        let cond = rng.of(&pool.bools);
                        c.m.select(c.at, cond, a, b)
                    }
                },
            };
            pool.floats.push(r);
        }
    }

    /// A random program over four inputs: straight code, then maybe a loop, then maybe a branch,
    /// and stores of a few of its values, some through what does not read a zero's sign.
    fn random_program(seed: u64) -> Module {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let rng = &mut rng;
        let mut c = Code::new();
        let mut pool = Pool {
            floats: Vec::new(),
            bools: Vec::new(),
        };
        for n in 0..4 {
            let x = c.input(n);
            pool.floats.push(x);
            if rng.below(2) == 0 {
                let x = c.unary(7, x);
                pool.floats.push(x);
            }
        }
        let k = c.m.f32(rng.word());
        pool.floats.push(k);
        let steps = 3 + rng.below(12);
        random_steps(&mut c, rng, &mut pool, steps);
        if rng.below(3) == 0 {
            let (f32t, i32t) = (c.m.float(), c.m.int(32));
            let (body, out, before) = (c.m.new_block(), c.m.new_block(), c.at);
            c.m.terminate(before, Term::Br(body));
            c.at = body;
            let first = [pool.float(rng), pool.float(rng)];
            let (n0, one, limit) = (c.m.i32(0), c.m.i32(1), c.m.i32(1 + rng.below(4) as u32));
            let phis = [c.m.phi(body, f32t), c.m.phi(body, f32t)];
            let n = c.m.phi(body, i32t);
            pool.floats.extend(phis);
            let steps = 2 + rng.below(8);
            random_steps(&mut c, rng, &mut pool, steps);
            let next = [pool.float(rng), pool.float(rng)];
            let n1 = c.bin(Bin::Add, n, one);
            let more = c.m.cmp(body, pred::IULT, n1, limit);
            for (phi, first, then) in [
                (phis[0], first[0], next[0]),
                (phis[1], first[1], next[1]),
                (n, n0, n1),
            ] {
                let V::Inst(p) = phi else { unreachable!() };
                c.m.insts[p as usize].op = Op::Phi(vec![(first, before), (then, body)]);
            }
            c.m.terminate(body, Term::CondBr(more, body, out));
            c.at = out;
            let steps = rng.below(5);
            random_steps(&mut c, rng, &mut pool, steps);
        }
        if rng.below(3) == 0 && !pool.bools.is_empty() {
            let f32t = c.m.float();
            let cond = rng.of(&pool.bools);
            let (then, join, before) = (c.m.new_block(), c.m.new_block(), c.at);
            let other = pool.float(rng);
            c.m.terminate(before, Term::CondBr(cond, then, join));
            c.at = then;
            let (floats, bools) = (pool.floats.len(), pool.bools.len());
            let steps = 1 + rng.below(6);
            random_steps(&mut c, rng, &mut pool, steps);
            let inside = pool.float(rng);
            pool.floats.truncate(floats);
            pool.bools.truncate(bools);
            c.m.terminate(then, Term::Br(join));
            c.at = join;
            let phi = c.m.phi(join, f32t);
            let V::Inst(p) = phi else { unreachable!() };
            c.m.insts[p as usize].op = Op::Phi(vec![(other, before), (inside, then)]);
            pool.floats.push(phi);
            let steps = 1 + rng.below(5);
            random_steps(&mut c, rng, &mut pool, steps);
        }
        for _ in 0..1 + rng.below(3) {
            let x = pool.float(rng);
            let x = match rng.below(9) {
                0..=2 => c.unary(21, x),
                3 => c.unary(6, x),
                4 => {
                    let t = c.m.int(32);
                    c.m.cast(c.at, Cast::FpToSi, x, t)
                }
                5 | 6 => {
                    let k = c.k(1.0);
                    c.bin(Bin::Add, x, k)
                }
                _ => x,
            };
            c.store(x);
        }
        c.finish()
    }

    /// Random programs, on every kind of host: they store the same bits with the pass as without
    /// it, and without it whatever zero or denormal is put for that of a multiply it made plain;
    /// and every value they compute, whatever the driver makes of any zero, is in its range.
    fn random_programs(seeds: std::ops::Range<u64>) -> u32 {
        DONE.with(|d| d.set(0));
        for seed in seeds {
            // As the lowering writes it, and as the other passes leave it.
            let earlier = if seed % 2 == 0 { 0 } else { MODULE & !LEGACY };
            let (mut before, mut after) = (random_program(seed), random_program(seed));
            before.optimise(earlier);
            after.optimise(earlier);
            let order = before.dominator_tree().order;
            let known = before.known_funcs();
            let Some(ranges) = before.float_ranges(&order, &known) else {
                continue;
            };
            let done = DONE.with(|d| d.get());
            after.plain_legacy_multiplies();
            let done = DONE.with(|d| d.get()) != done;
            if !done && seed % 8 != 0 {
                continue;
            }
            let used = |m: &Module| {
                let mut used = vec![false; m.insts.len()];
                for &i in m.blocks.iter().flat_map(|b| b.phis.iter().chain(&b.body)) {
                    super::super::for_each_operand(&m.insts[i as usize].op, |v| {
                        if let V::Inst(v) = v {
                            used[v as usize] = true;
                        }
                    });
                }
                used
            };
            let plain: Vec<bool> = used(&before)
                .into_iter()
                .zip(used(&after))
                .map(|(before, after)| before && !after)
                .collect();
            let mut rng = Rng(seed ^ 0x5EED);
            for round in 0..44 {
                let inputs = [(); 4].map(|()| rng.word());
                let host = HOSTS[round % HOSTS.len()];
                let (want, values) = run(&before, &inputs, host);
                let (got, others) = run(&after, &inputs, host);
                assert_eq!(want, got, "seed {seed}, inputs {inputs:08x?}, {host:?}");
                let salt = rng.next() | 1;
                if done {
                    let at = Some(plain.clone());
                    let (got, _) = run_with(&before, &inputs, host, &Noise { salt, at });
                    assert_eq!(
                        want, got,
                        "seed {seed}, {inputs:08x?}, {host:?}, noise {salt}"
                    );
                }
                let (_, wild) = run_with(&before, &inputs, host, &Noise { salt, at: None });
                for (i, bits) in values.into_iter().chain(others).chain(wild) {
                    let ty = before.insts[i as usize].ty;
                    if !matches!(
                        before.types[ty.0 as usize],
                        TypeDef::Float | TypeDef::Int(32)
                    ) {
                        continue;
                    }
                    let (x, r) = (
                        host.read(f32::from_bits(bits as u32)),
                        ranges[i as usize].expect("a reached value"),
                    );
                    assert!(
                        if x.is_nan() {
                            r.nan
                        } else {
                            r.lo <= x && x <= r.hi
                        },
                        "seed {seed}, inputs {inputs:08x?}, {host:?}: {x:?} ({bits:#010x}) of {i} {:?} not in {r:?}",
                        before.insts[i as usize].op
                    );
                }
            }
        }
        DONE.with(|d| d.get())
    }

    #[test]
    fn random_programs_store_the_same_bits_with_the_pass() {
        let done = random_programs(0..3_000);
        assert!(done > 300, "{done:?}");
    }

    /// The same over many more programs, for when the pass changes.
    #[test]
    #[ignore = "minutes"]
    fn many_random_programs_store_the_same_bits_with_the_pass() {
        let from: u64 = std::env::var("SEED")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(3_000);
        let done = random_programs(from..from + 1_000_000);
        println!("{done:?}");
    }
}
