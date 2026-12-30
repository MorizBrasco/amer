//! `LARP_FAST_MULTIPLY` (off by default, NVIDIA cards alone): the console's legacy multiply as a
//! plain one also where the program is not proven to give the same with it, which leaves out most
//! of the tests [`super`] has to keep. A plain product is a NaN, and not +0, where a zero meets an
//! infinity, and a NaN is a black or green spot. So the infinities are taken away where they are
//! made or read: a large power of two ([`Origin::power`]) is there instead, which what follows
//! takes for one, and zero times it is zero.
//!
//! - A quotient gets a test of its divisor for a zero, a reciprocal root and a logarithm a bound
//!   for what a zero gives, and an exponential one for its result, unless what goes in is proven
//!   to be within bounds.
//! - A value read from a texture, a buffer, group memory, a half or another lane gets a bound for
//!   an infinity. (A 16-bit float target holds one for all above 65504.)
//! - Only where such a value can come to a multiply that is made plain, and only in a program that
//!   gets shorter by it.
//!
//! Some multiplies keep their tests:
//!
//! - where a NaN can come from a root or logarithm of a number that may be below zero;
//! - where the infinity must stay one, as the program asks for it (`isinf`, `isfinite`, a compare
//!   with infinity or a number about as large, its bits);
//! - where a zero's sign is read as bits: a plain product may give -0 where the console has +0.
//!
//! What is left to trust, or differs where a program comes by an infinity:
//!
//! - Constants, interpolated inputs, ray hits and 32-bit words of buffers are finite, and nothing
//!   read is a NaN or minus infinity.
//! - Finite numbers do not grow past 2^128 on the way to a zero, nor do what stands for infinities:
//!   three of them multiplied are finite, and four are not.
//! - Nobody minds the sign of a zero that is stored or handed to another lane. One over -0 is
//!   large, and not large and below zero.
//! - What stands for an infinity can be made small again: 1/0 times 0.0 is 0 still, but the
//!   quotient times its own reciprocal is 1, and not 0.
//!
//! None of that is proven, so this is a switch.
//!
//! The idea is that of patch 11 of "Fidelity, a third faster", which takes what is read for finite
//! and does away with every test.

use super::super::super::{Attr, Inst};
use super::*;

/// 2^-72, whose reciprocal root is 2^36.
const TINY_SQUARE: u32 = 0x1B80_0000;
const INFINITY: u32 = 0x7F80_0000;
/// How far a proof of [`Module::not_negative`] looks.
const DEPTH: u32 = 6;

/// What [`Module::fast_multiplies`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Fast {
    /// Multiplies made plain.
    pub plain: u32,
    /// Multiplies that keep their tests.
    pub kept: u32,
    /// Values that are never infinite now.
    pub guarded: u32,
}

/// Where an infinity or a NaN comes from, and what is done about it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Origin {
    /// A quotient by zero: a test of the divisor.
    Quotient,
    /// A reciprocal root of zero or less: never of less than [`TINY_SQUARE`].
    Root,
    /// A square root of less than zero: of zero.
    BelowZero,
    /// A logarithm of zero or less: never below what stands for minus infinity.
    Logarithm,
    /// An exponential that is too large: never above what stands for one.
    Exponential,
    /// Read as it is: never above what stands for one.
    Read,
}

impl Origin {
    /// The power of two in place of an infinity. Large enough for one everywhere the title
    /// compares, and small enough for three of them multiplied to be finite still.
    fn power(self) -> u8 {
        match self {
            Self::Quotient | Self::Root | Self::Logarithm => 36,
            // (Shadow filters take exponentials up to 2^60.)
            Self::Exponential => 64,
            // (Past 4 thousand million nothing in a texture is a quantity.)
            Self::Read => 32,
            Self::BelowZero => 0,
        }
    }
}

/// The bits of 2^`power`.
fn bits(power: u8) -> u32 {
    (u32::from(power) + 127) << 23
}

/// What a value can still be, with the guards.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
struct Left {
    infinity: bool,
    nan: bool,
}

impl Left {
    /// Whether zero times it is zero.
    fn harmless(self) -> bool {
        !self.infinity && !self.nan
    }
}

/// Where the infinities and NaNs in an instruction's result can come from.
#[derive(Default)]
struct Flow {
    origin: Option<Origin>,
    /// The operands whose own come through.
    from: Vec<V>,
    /// Whether an infinity that comes through can become a NaN.
    mixes: bool,
    /// An operand whose NaN alone comes through.
    nan_from: Option<V>,
}

impl Flow {
    fn through(from: &[V]) -> Self {
        Self {
            from: from.to_vec(),
            ..Self::default()
        }
    }

    fn mixed(from: &[V]) -> Self {
        Self {
            mixes: true,
            ..Self::through(from)
        }
    }

    fn origin(origin: Origin) -> Self {
        Self {
            origin: Some(origin),
            ..Self::default()
        }
    }
}

impl Module {
    /// The legacy multiplies left with their tests made plain (the module's notes), after the
    /// other passes. Once for a module.
    pub(crate) fn fast_multiplies(&mut self) -> Fast {
        let mut done = Fast::default();
        if self.blocks.is_empty() {
            return done;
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
            return done;
        }
        done.kept = sites.len() as u32;
        let known = self.known_funcs();
        let Some(ranges) = self.float_ranges(&order, &known) else {
            return done;
        };
        let raw = self.integers(&order, &known);
        let flows: Vec<Flow> = (0..self.insts.len() as u32)
            .map(|i| match ranges[i as usize] {
                Some(r) if !r.finite() => self.flow(i, &known, &ranges, &raw),
                _ => Flow::default(),
            })
            .collect();

        // The infinities that can come to a zero, less those the program asks for.
        let (infinity, nan) = self.asked_for(&order, &known);
        let mut exact = self.back(&flows, infinity, true);
        // (Only a guard that takes a NaN away, or can, matters to a test for one.)
        for (i, asked) in self.back(&flows, nan, true).into_iter().enumerate() {
            exact[i] |= asked;
        }
        let meets = |site: &Site| {
            let [a, b] = site.factors;
            let zero = |k: usize, x: V| site.tested[k] && !self.range_of(x, &ranges).never_zero();
            [zero(0, a).then_some(b), zero(1, b).then_some(a)]
        };
        let reached = |sites: &[(u32, Site)]| {
            self.back(
                &flows,
                sites.iter().flat_map(|(_, s)| meets(s)).flatten().collect(),
                true,
            )
        };
        let near = reached(&sites);
        let mut guard: Vec<Option<Origin>> = (0..self.insts.len())
            .map(|i| {
                flows[i].origin.filter(|o| {
                    // (A quotient's also hides which zero is below it.)
                    !exact[i] && (near[i] || matches!(o, Origin::Quotient | Origin::Root))
                })
            })
            .collect();

        // What is still infinite or a NaN with those guards.
        let mut left: Vec<Left> = flows
            .iter()
            .zip(&guard)
            .map(|(f, g)| {
                let origin = f.origin.filter(|_| g.is_none());
                Left {
                    infinity: origin.is_some_and(|o| o != Origin::BelowZero),
                    nan: matches!(
                        origin,
                        Some(Origin::Root | Origin::BelowZero | Origin::Logarithm)
                    ),
                }
            })
            .collect();
        let of = |v: V, left: &[Left]| match v {
            // (An integer constant is one where a register held a number and later a float.)
            V::Const(_) if self.is_float(v) => {
                let r = self.range_of(v, &ranges);
                Left {
                    infinity: !r.finite(),
                    nan: r.nan,
                }
            }
            V::Inst(i) => left[i as usize],
            _ => Left::default(),
        };
        loop {
            let mut changed = false;
            for &b in &order {
                for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    let flow = &flows[i as usize];
                    let mut new = left[i as usize];
                    for &v in &flow.from {
                        let v = of(v, &left);
                        new.infinity |= v.infinity;
                        new.nan |= v.nan || (flow.mixes && v.infinity);
                    }
                    new.nan |= flow.nan_from.is_some_and(|v| of(v, &left).nan);
                    if new != left[i as usize] {
                        left[i as usize] = new;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }

        let signs = self.zero_signs_read(&order, &known, &ranges, &guard);
        sites.retain(|(i, site)| {
            !signs[*i as usize].zero
                && !meets(site)
                    .into_iter()
                    .flatten()
                    .any(|v| !of(v, &left).harmless())
        });
        if sites.is_empty() {
            return done;
        }
        let near = reached(&sites);
        for (i, g) in guard.iter_mut().enumerate() {
            if !near[i] && !matches!(g, Some(Origin::Quotient | Origin::Root)) {
                *g = None;
            }
        }
        if self.tests_saved(&order, &sites) <= self.guards_cost(&guard) {
            return done;
        }
        done.plain = sites.len() as u32;
        done.kept -= done.plain;
        done.guarded = guard.iter().flatten().count() as u32;

        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        for (i, site) in &sites {
            repl[*i as usize] = Some(site.product);
        }
        self.read_instead(|v| resolve(&repl, v));
        self.add_guards(&guard, &known);
        done
    }

    /// How many instructions go with the tests of `sites`.
    fn tests_saved(&self, order: &[usize], sites: &[(u32, Site)]) -> usize {
        let mut gone = vec![false; self.insts.len()];
        for (i, _) in sites {
            gone[*i as usize] = true;
        }
        // From the readers back: what only such a select, or the `or` for it, reads.
        let mut read = vec![false; self.insts.len()];
        let mut saved = 0;
        for &b in order.iter().rev() {
            let blk = &self.blocks[b];
            if let Some(Term::CondBr(V::Inst(c), ..)) = blk.term {
                read[c as usize] = true;
            }
            for &i in blk.body.iter().rev().chain(&blk.phis) {
                let op = &self.insts[i as usize].op;
                let test = match op {
                    Op::Bin(Bin::Or, ..) => {
                        matches!(
                            self.types[self.insts[i as usize].ty.0 as usize],
                            TypeDef::Int(1)
                        )
                    }
                    Op::Cmp(pred::OEQ, ..) => true,
                    _ => false,
                };
                if gone[i as usize] || (test && !read[i as usize]) {
                    saved += 1;
                    // (The product a select picks is read by what read the select.)
                    if let &Op::Select(_, _, V::Inst(product)) = op {
                        read[product as usize] = true;
                    }
                } else {
                    super::super::for_each_operand(op, |v| {
                        if let V::Inst(v) = v {
                            read[v as usize] = true;
                        }
                    });
                }
            }
        }
        saved
    }

    /// How many instructions the guards add.
    fn guards_cost(&self, guard: &[Option<Origin>]) -> usize {
        let cost = |(i, g): (usize, &Option<Origin>)| match (g, &self.insts[i].op) {
            (None, _) => 0,
            (Some(Origin::Quotient), Op::Bin(_, n, _)) if self.float_k(*n).is_none() => 3,
            (Some(Origin::Quotient), _) => 2,
            _ => 1,
        };
        guard.iter().enumerate().map(cost).sum()
    }

    /// Per 32-bit integer, whether it can be other than the bits of a float the program computed
    /// or takes as finite: what is loaded, and what integer operations give.
    fn integers(&self, order: &[usize], known: &[Known]) -> Vec<bool> {
        let mut raw = vec![false; self.insts.len()];
        loop {
            let mut changed = false;
            for &b in order {
                for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    let inst = &self.insts[i as usize];
                    if raw[i as usize]
                        || !matches!(self.types[inst.ty.0 as usize], TypeDef::Int(32))
                    {
                        continue;
                    }
                    let is = |v: V| matches!(v, V::Inst(i) if raw[i as usize]);
                    let new = match &inst.op {
                        &Op::Cast(Cast::Bitcast, x) => self.read(x, known),
                        &Op::Select(_, t, f) => is(t) || is(f),
                        Op::Phi(incoming) => incoming.iter().any(|&(v, _)| is(v)),
                        Op::Call(f, args)
                            if known[*f as usize] == Known::First || self.other_lane(*f) =>
                        {
                            args[1..].iter().any(|&v| is(v))
                        }
                        Op::Bin(..) if self.sign_changed(i).is_some() => {
                            self.sign_changed(i).is_some_and(is)
                        }
                        _ => !self.taken_as_finite(i),
                    };
                    raw[i as usize] = new;
                    changed |= new;
                }
            }
            if !changed {
                return raw;
            }
        }
    }

    /// Where the infinities and NaNs of instruction `i` can come from, its result not being
    /// proven finite.
    fn flow(&self, i: u32, known: &[Known], ranges: &[Option<Range>], raw: &[bool]) -> Flow {
        let inst = &self.insts[i as usize];
        let float = match self.types[inst.ty.0 as usize] {
            TypeDef::Float => true,
            TypeDef::Int(32) => false,
            _ => return Flow::default(),
        };
        let range = |v: V| self.range_of(v, ranges);
        match &inst.op {
            &Op::Bin(op, a, b) if float => match op {
                Bin::Add | Bin::Sub | Bin::Mul => Flow::mixed(&[a, b]),
                Bin::SDiv => Flow {
                    origin: (!range(b).never_zero()).then_some(Origin::Quotient),
                    nan_from: Some(b),
                    ..Flow::mixed(&[a])
                },
                _ => Flow::origin(Origin::Read),
            },
            &Op::Bin(..) => Flow::through(self.sign_changed(i).as_slice()),
            &Op::Cast(op, x) => match (op, &self.types[self.type_of(x).0 as usize]) {
                (Cast::Bitcast, TypeDef::Float | TypeDef::Int(32)) => Flow {
                    origin: matches!(x, V::Inst(x) if raw[x as usize]).then_some(Origin::Read),
                    ..Flow::through(&[x])
                },
                (Cast::UiToFp | Cast::SiToFp, _) => Flow::default(),
                _ if !float => Flow::default(),
                _ => Flow::origin(Origin::Read),
            },
            &Op::Select(_, t, f) => Flow::through(&[t, f]),
            Op::Phi(incoming) => {
                Flow::through(&incoming.iter().map(|&(v, _)| v).collect::<Vec<_>>())
            }
            Op::Call(f, args) => {
                let code = args.first().and_then(|&c| self.int_value(c));
                match (known[*f as usize], code, &args[args.len().min(1)..]) {
                    // (Its guard also takes an infinity that comes through.)
                    (Known::Unary, Some(21), &[x]) => Flow {
                        origin: (range(x).hi >= 64.0).then_some(Origin::Exponential),
                        nan_from: Some(x),
                        ..Flow::default()
                    },
                    (Known::Unary, Some(23), &[x]) => Flow {
                        origin: (range(x).lo <= 0.0).then_some(Origin::Logarithm),
                        ..Flow::mixed(&[x])
                    },
                    (Known::Unary, Some(24), &[x]) => Flow {
                        origin: (!self.not_negative(x, ranges, DEPTH)).then_some(Origin::BelowZero),
                        ..Flow::mixed(&[x])
                    },
                    // (Of an infinity it is a zero.)
                    (Known::Unary, Some(25), &[x]) => Flow {
                        origin: (range(x).lo <= 0.0).then_some(Origin::Root),
                        nan_from: Some(x),
                        ..Flow::default()
                    },
                    (Known::Unary, Some(12 | 13 | 22), xs) | (Known::Tertiary, Some(FMAD), xs) => {
                        Flow::mixed(xs)
                    }
                    (Known::Unary, Some(6 | 26..=29), xs)
                    | (Known::Binary, Some(FMAX | FMIN), xs)
                    | (Known::First, _, xs) => Flow::through(xs),
                    _ if self.other_lane(*f) => Flow::through(&args[1..]),
                    _ if !float || self.taken_as_finite(i) => Flow::default(),
                    _ => Flow::origin(Origin::Read),
                }
            }
            _ if !float || self.taken_as_finite(i) => Flow::default(),
            _ => Flow::origin(Origin::Read),
        }
    }

    /// Whether float `v` is what a load, or anything else not known here, gave, and not computed.
    fn read(&self, v: V, known: &[Known]) -> bool {
        let V::Inst(i) = v else { return false };
        match &self.insts[i as usize].op {
            Op::Extract(..) | Op::Load(_) => !self.taken_as_finite(i),
            Op::Call(f, _) => known[*f as usize] == Known::Other && !self.taken_as_finite(i),
            _ => false,
        }
    }

    /// What function `f` is called without `dx.op.`.
    fn named(&self, f: u32) -> &str {
        let name = self.funcs[f as usize].name.as_str();
        name.strip_prefix("dx.op.").unwrap_or(name)
    }

    /// Whether function `f` gives what another lane has.
    fn other_lane(&self, f: u32) -> bool {
        ["waveReadLaneAt.", "quadReadLaneAt.", "quadOp."]
            .iter()
            .any(|n| self.named(f).starts_with(n))
    }

    /// Whether instruction `i` is a constant the title set, an input of the stage, a hit of a ray
    /// or 32 bits of a buffer.
    fn taken_as_finite(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Extract(V::Inst(whole), _) => self.taken_as_finite(*whole),
            Op::Call(f, _) => [
                "cbufferLoadLegacy.",
                "loadInput.",
                "attributeAtVertex.",
                "rawBufferLoad.",
                "rayQuery_",
            ]
            .iter()
            .any(|n| self.named(*f).starts_with(n)),
            _ => false,
        }
    }

    /// The float whose bits, with another sign, integer instruction `i` gives.
    fn sign_changed(&self, i: u32) -> Option<V> {
        let Op::Bin(op, a, b) = self.insts[i as usize].op else {
            return None;
        };
        let (x, k) = match (self.word_k(a), self.word_k(b)) {
            (_, Some(k)) => (a, k),
            (Some(k), _) => (b, k),
            _ => return None,
        };
        matches!(
            (op, k),
            (Bin::And, 0x7FFF_FFFF) | (Bin::Or | Bin::Xor, 0x8000_0000)
        )
        .then_some(x)
    }

    /// The float whose bits integer `v` is. (Not of one that a register held on some of the ways
    /// here: those are nearly always other numbers.)
    fn bits_of(&self, v: V) -> Option<V> {
        let V::Inst(i) = v else { return None };
        match &self.insts[i as usize].op {
            &Op::Cast(Cast::Bitcast, x) => self.is_float(x).then_some(x),
            // (The first lane's.)
            Op::Call(f, args) if self.named(*f).starts_with("waveReadLaneFirst.") => {
                self.bits_of(args[1])
            }
            _ => self.bits_of(self.sign_changed(i)?),
        }
    }

    /// Whether float `v` is 0 or more, or a NaN.
    fn not_negative(&self, v: V, ranges: &[Option<Range>], depth: u32) -> bool {
        if self.range_of(v, ranges).lo >= 0.0 {
            return true;
        }
        let V::Inst(i) = v else { return false };
        let Some(depth) = depth.checked_sub(1) else {
            return false;
        };
        let is = |v: V| self.not_negative(v, ranges, depth);
        match &self.insts[i as usize].op {
            &Op::Bin(Bin::Mul, a, b) => a == b || (is(a) && is(b)),
            &Op::Bin(Bin::Add, a, b) if self.is_float(v) => is(a) && is(b),
            &Op::Bin(Bin::SDiv, a, b) if self.is_float(v) => is(a) && is(b),
            &Op::Select(_, t, f) => is(t) && is(f),
            &Op::Cast(Cast::Bitcast, x) => is(x),
            Op::Call(f, args) if self.funcs[*f as usize].name.ends_with(".f32") => {
                let name = self.funcs[*f as usize].name.as_str();
                match (name, self.int_value(args[0]), &args[1..]) {
                    ("dx.op.unary.f32", Some(6 | 7 | 21 | 24 | 25), _) => true,
                    ("dx.op.binary.f32", Some(FMAX), &[a, b]) => is(a) || is(b),
                    ("dx.op.binary.f32", Some(FMIN), &[a, b]) => is(a) && is(b),
                    ("dx.op.tertiary.f32", Some(FMAD), &[a, b, c]) => {
                        (a == b || (is(a) && is(b))) && is(c)
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn is_float(&self, v: V) -> bool {
        matches!(self.types[self.type_of(v).0 as usize], TypeDef::Float)
    }

    /// Per instruction, whether an infinity or, with `nan`, a NaN in its result can come to one of
    /// `to`.
    fn back(&self, flows: &[Flow], to: Vec<V>, nan: bool) -> Vec<bool> {
        let mut on = vec![false; flows.len()];
        let mut work = to;
        while let Some(v) = work.pop() {
            let V::Inst(i) = v else { continue };
            if !std::mem::replace(&mut on[i as usize], true) {
                work.extend(&flows[i as usize].from);
                work.extend(flows[i as usize].nan_from.filter(|_| nan));
            }
        }
        on
    }

    /// The values the program asks whether they are infinite or a NaN, and those it asks for a NaN
    /// alone.
    fn asked_for(&self, order: &[usize], known: &[Known]) -> (Vec<V>, Vec<V>) {
        let (mut infinity, mut nan) = (Vec::new(), Vec::new());
        // The tests of a median (`Lower::med3`) are not the program's own.
        let mut medians = vec![false; self.insts.len()];
        let picks = |v: V| self.min_max(self.rv_bits(v), known).is_some();
        for &b in order {
            for &i in &self.blocks[b].body {
                let Op::Select(c, t, f) = self.insts[i as usize].op else {
                    continue;
                };
                if !picks(t) || !picks(f) {
                    continue;
                }
                // One test, or any of up to three.
                let mut tests = vec![c];
                while let Some(c) = tests.pop() {
                    let V::Inst(c) = c else { continue };
                    medians[c as usize] = true;
                    if let Op::Bin(Bin::Or, a, b) = self.insts[c as usize].op {
                        tests.extend([a, b]);
                    }
                }
            }
        }
        for &b in order {
            for &i in &self.blocks[b].body {
                if let Some(x) = self.rv_nan_test(V::Inst(i)) {
                    if !medians[i as usize] {
                        nan.push(x);
                    }
                    continue;
                }
                match &self.insts[i as usize].op {
                    Op::Call(f, args) if known[*f as usize] == Known::Special => {
                        infinity.push(args[1])
                    }
                    // Compared with infinity or a number about as large, or its exponent's bits
                    // taken alone.
                    &(Op::Cmp(_, a, c) | Op::Bin(Bin::And, a, c)) => {
                        let float = self.is_float(a);
                        for (x, k) in [(a, c), (c, a)] {
                            if self.word_k(k).map(|k| k & 0x7FFF_FFFF).is_some_and(|k| {
                                k == INFINITY || (float && k >= bits(Origin::Read.power()))
                            }) {
                                infinity.push(self.bits_of(x).unwrap_or(x));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        (infinity, nan)
    }

    /// [`Self::signs_read`] for a card that keeps a denormal's or a zero's sign through an
    /// operation: only what takes the bits apart or hands them on inside the program reads which
    /// zero it is, and a quotient or root without a guard.
    fn zero_signs_read(
        &self,
        order: &[usize],
        known: &[Known],
        ranges: &[Option<Range>],
        guard: &[Option<Origin>],
    ) -> Vec<Sign> {
        let blind = |f: u32| {
            [
                "sample",
                "textureGather",
                "textureLoad",
                "textureStore",
                "storeOutput",
                "bufferStore",
                "rawBufferStore",
                "legacyF32ToF16",
                "calculateLOD",
                "rayQuery_TraceRayInline",
                "wave",
                "quad",
            ]
            .iter()
            .any(|n| self.named(f).starts_with(n))
        };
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
            let mut reads = |v: V, read: Sign| {
                if let V::Inst(v) = v {
                    let old = signs[v as usize];
                    let new = old.or(read);
                    if new != old {
                        signs[v as usize] = new;
                        work.push(v);
                    }
                }
            };
            let safe = |x: V| guard[i as usize].is_some() || self.range_of(x, ranges).never_zero();
            let whole = self.is_float(V::Inst(i)) && self.range_of(V::Inst(i), ranges).never_zero();
            match &self.insts[i as usize].op {
                &Op::Bin(Bin::SDiv, a, b) if self.is_float(V::Inst(i)) && safe(b) => {
                    reads(a, result);
                    reads(b, result.blind());
                }
                // A sum or maximum that is not a zero is the same with either.
                &Op::Bin(Bin::Add | Bin::Sub, a, b) if whole => {
                    reads(a, result.blind());
                    reads(b, result.blind());
                }
                Op::Call(f, args) if whole && known[*f as usize] == Known::Binary => {
                    args.iter().for_each(|&v| reads(v, result.blind()));
                }
                Op::Call(f, args) => {
                    let code = args.first().and_then(|&c| self.int_value(c));
                    let read = match (known[*f as usize], code) {
                        // The fraction, and what gives the same for either.
                        (Known::Unary, Some(12 | 21 | 22 | 23)) => result.blind(),
                        (Known::Unary, Some(25)) if safe(args[1]) => result.blind(),
                        (Known::Unary, Some(13 | 24 | 26..=29)) => result,
                        (Known::Other, _) if blind(*f) => Sign::READ.blind(),
                        (Known::Pure, _) => {
                            for &v in args {
                                let float = self.bits_of(v).is_some();
                                reads(
                                    v,
                                    if float {
                                        result.all()
                                    } else {
                                        result.all().blind()
                                    },
                                );
                            }
                            continue;
                        }
                        _ => {
                            self.read_signs(i, result, known, ranges, reads);
                            continue;
                        }
                    };
                    args.iter().for_each(|&v| reads(v, read));
                }
                Op::Store(_, v) => reads(*v, Sign::READ.blind()),
                // An integer's reader reads a float's sign only where that is what it is given
                // ([`Self::bits_of`]).
                op => {
                    let numbers = match op {
                        Op::Cmp(p, ..) => *p > pred::TRUE,
                        Op::Bin(..) => !self.is_float(V::Inst(i)) && self.sign_changed(i).is_none(),
                        Op::Cast(c, _) => *c != Cast::Bitcast,
                        _ => false,
                    };
                    // What leaves the sign's bit out reads the same of either zero.
                    let without = match *op {
                        Op::Bin(Bin::And, a, b) => [a, b]
                            .iter()
                            .any(|&k| self.word_k(k).is_some_and(|k| k >> 31 == 0)),
                        Op::Bin(Bin::Shl, _, by) => self.word_k(by).is_some_and(|k| k & 31 != 0),
                        // (To a half as `legacyF32ToF16`: a stored zero.)
                        Op::Cast(c, _) => matches!(c, Cast::Trunc | Cast::FpTrunc),
                        _ => false,
                    };
                    self.read_signs(i, result, known, ranges, |v, read| {
                        let float = !numbers || self.is_float(v) || self.bits_of(v).is_some();
                        reads(
                            v,
                            if float && !without {
                                read
                            } else {
                                read.blind()
                            },
                        );
                    });
                }
            }
        }
        signs
    }

    /// Reads `with(v)` in the place of each operand `v` of the instructions there are.
    fn read_instead(&mut self, with: impl Fn(V) -> V) {
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for &i in blocks
            .iter()
            .flat_map(|blk| blk.phis.iter().chain(&blk.body))
        {
            map_operands(&mut insts[i as usize].op, &with);
        }
    }

    /// Puts the guards in ([`Origin`]). All that reads the value as a float then reads the guard's
    /// result; what is read is still stored and compared as it is.
    fn add_guards(&mut self, guard: &[Option<Origin>], known: &[Known]) {
        let first = self.insts.len();
        let float = self.float();
        let flag = self.int(1);
        let (zero, huge) = (self.f32(0), self.f32(bits(Origin::Quotient.power())));
        let mut repl: Vec<Option<V>> = vec![None; first];
        let mut before: Vec<Vec<u32>> = vec![Vec::new(); first];
        let mut after = before.clone();
        for (i, origin) in guard.iter().enumerate() {
            let Some(origin) = *origin else { continue };
            let result = V::Inst(i as u32);
            let make = |m: &mut Self, list: &mut Vec<u32>, ty, op| {
                list.push(m.insts.len() as u32);
                m.insts.push(Inst { ty, op });
                V::Inst(m.insts.len() as u32 - 1)
            };
            let bound = |m: &mut Self, list: &mut Vec<u32>, code: i64, x: V, k: u32| {
                let f = m.dx_func("binary.f32", Attr::ReadNone, float, &[float, float]);
                let args = vec![m.i32(code as u32), x, m.f32(k)];
                make(m, list, float, Op::Call(f, args))
            };
            match (origin, self.insts[i].op.clone()) {
                (Origin::Quotient, Op::Bin(_, n, d)) => {
                    let list = &mut after[i];
                    let instead = match self.float_k(n).filter(|&n| n != 0.0) {
                        Some(n) => self.f32(bits(origin.power()) | n.to_bits() & 0x8000_0000),
                        // (Of a zero over a zero 0, as a legacy multiply by the reciprocal.)
                        None => make(self, list, float, Op::Bin(Bin::Mul, n, huge)),
                    };
                    let none = make(self, list, flag, Op::Cmp(pred::OEQ, d, zero));
                    repl[i] = Some(make(self, list, float, Op::Select(none, instead, result)));
                }
                (Origin::Root | Origin::BelowZero, Op::Call(f, args)) => {
                    let least = if origin == Origin::Root {
                        TINY_SQUARE
                    } else {
                        0
                    };
                    let x = bound(self, &mut before[i], FMAX, args[1], least);
                    self.insts[i].op = Op::Call(f, vec![args[0], x]);
                }
                (Origin::Logarithm, _) => {
                    let least = bits(origin.power()) | 0x8000_0000;
                    repl[i] = Some(bound(self, &mut after[i], FMAX, result, least));
                }
                _ => {
                    repl[i] = Some(bound(
                        self,
                        &mut after[i],
                        FMIN,
                        result,
                        bits(origin.power()),
                    ))
                }
            }
        }
        // The guards' own operands, the values they guard aside.
        for list in before.iter().chain(&after) {
            for &j in list {
                let op = &mut self.insts[j as usize].op;
                if let Op::Bin(Bin::Mul, V::Inst(x), _) = op {
                    *op = Op::Bin(Bin::Mul, repl[*x as usize].unwrap_or(V::Inst(*x)), huge);
                }
            }
        }
        for &j in before.iter().flatten() {
            if let Op::Call(_, args) = &mut self.insts[j as usize].op
                && let V::Inst(x) = args[1]
            {
                args[1] = repl[x as usize].unwrap_or(args[1]);
            }
        }
        repl.resize(self.insts.len(), None);
        let (blocks, insts) = (&mut self.blocks, &mut self.insts);
        for blk in blocks {
            for &j in blk.phis.iter().chain(&blk.body) {
                let op = &mut insts[j as usize].op;
                let as_read = match op {
                    Op::Cast(..) | Op::Cmp(..) | Op::Store(..) => true,
                    Op::Call(f, _) => known.get(*f as usize).is_none_or(|&k| k == Known::Other),
                    _ => false,
                };
                map_operands(op, |v| match v {
                    V::Inst(i) if as_read && guard.get(i as usize) == Some(&Some(Origin::Read)) => {
                        v
                    }
                    _ => resolve(&repl, v),
                });
            }
            let body = std::mem::take(&mut blk.body);
            for i in body {
                blk.body.append(&mut before[i as usize]);
                blk.body.push(i);
                blk.body.append(&mut after[i as usize]);
            }
        }
    }
}
