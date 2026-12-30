//! `LARP_FAST_MULTIPLY`'s tests.

use super::super::fast::Fast;
use super::*;

/// An input like [`Code::input`], but from a buffer whose values may be infinite.
fn loaded(c: &mut Code, n: u32) -> V {
    let (t, n) = (c.m.int(32), c.m.i32(n));
    let x = c.call("dx.op.bufferLoad.i32", Attr::ReadOnly, t, 68, &[n]);
    c.float(x)
}

/// `f` of two inputs of the stage and two loaded values, before the pass and after it.
fn made(f: impl Fn(&mut Code, [V; 4])) -> (Module, Module, Fast) {
    let build = || {
        let mut c = Code::new();
        let of = [c.input(0), c.input(1), loaded(&mut c, 2), loaded(&mut c, 3)];
        f(&mut c, of);
        let mut m = c.finish();
        m.optimise(MODULE);
        m
    };
    let (before, mut after) = (build(), build());
    let done = after.fast_multiplies();
    assert!(after.is_well_formed());
    after.optimise(DEAD);
    (before, after, done)
}

const NUMBERS: [f32; 9] = [0.0, -0.0, 1.0, -1.0, 0.3, -7.5, 1e-3, 900.0, 60000.0];

/// What a run came by that the pass does not answer for.
#[derive(Default)]
struct Odd {
    /// A NaN, but for the products [`Code::legacy`] leaves aside.
    nan: bool,
    /// An infinity.
    infinity: bool,
    /// One that was loaded: what stands for it is not as large, and may be made small again.
    loaded: bool,
    /// One over -0 or its root: large, and not large and below zero, with the pass.
    below: bool,
    /// An infinity or a NaN put together from bits.
    bits: bool,
    /// A finite number past 2^14.
    large: bool,
    /// Per word stored, whether it is a float.
    floats: Vec<bool>,
}

/// What came up in a run of `m`, `seen` by [`run`].
fn odd(m: &Module, seen: &[(u32, u64)]) -> Odd {
    let aside: Vec<V> = (m.blocks.iter().flat_map(|b| &b.body))
        .filter_map(|&i| Some(m.legacy_site(i)?.product))
        .collect();
    let mut now = vec![0; m.insts.len()];
    let mut odd = Odd::default();
    for &(i, bits) in seen {
        now[i as usize] = bits;
        let inst = &m.insts[i as usize];
        if let Op::Call(f, args) = &inst.op
            && m.funcs[*f as usize].name == "dx.op.bufferStore.i32"
        {
            let float = matches!(args[1], V::Inst(x)
                if matches!(m.insts[x as usize].op, Op::Cast(Cast::Bitcast, _)));
            odd.floats.push(float);
        }
        // (The low byte of an infinity, by [`Code::byte`].)
        if let Op::Bin(Bin::And, V::Inst(x), k) = inst.op {
            odd.bits |= m.int_value(k) == Some(0xFF) && now[x as usize] << 33 == 0xFF << 56;
        }
        if !matches!(m.types[inst.ty.0 as usize], TypeDef::Float) || aside.contains(&V::Inst(i)) {
            continue;
        }
        let x = f32::from_bits(bits as u32);
        odd.nan |= x.is_nan();
        odd.infinity |= x.is_infinite();
        odd.large |= x.is_finite() && x.abs() > 16384.0;
        match &inst.op {
            Op::Bin(Bin::SDiv, _, d) => {
                let d = match *d {
                    V::Inst(d) => now[d as usize] as u32,
                    d => m.rv_float_bits(d).expect("a constant"),
                };
                odd.below |= d == 0x8000_0000;
            }
            Op::Call(_, args) if m.int_value(args[0]) == Some(25) => {
                odd.below |= x == f32::NEG_INFINITY;
            }
            Op::Cast(Cast::Bitcast, V::Inst(from)) if !x.is_finite() => {
                let op = &m.insts[*from as usize].op;
                odd.bits |= matches!(op, Op::Bin(..));
                odd.loaded |= matches!(op, Op::Call(..));
            }
            _ => {}
        }
    }
    odd
}

/// Whether what the pass left stores what it has to, `want` being what the program did, which came
/// by `odd`: no NaN where there was none, a zero where there was one, and the same but for a
/// zero's sign without an infinity on the way.
fn sound(odd: &Odd, want: &[u32], got: &[u32]) -> bool {
    let usual = !odd.infinity && !odd.nan;
    want.iter()
        .zip(got)
        .zip(&odd.floats)
        .all(|((&want, &got), float)| {
            if !float {
                // (Or a float through a phi: which zero it is may differ.)
                return want == got || (want | got) << 1 == 0 || !usual;
            }
            let (want, got) = (f32::from_bits(want), f32::from_bits(got));
            // (One over the root of what stands for an infinity is 4e-6, and not 0.)
            let same = want == got || (want - got).abs() < 1e-4;
            let zero = want == 0.0 && !odd.below && !odd.loaded;
            want.is_nan() || same || !(usual || zero || got.is_nan())
        })
}

/// Runs both for ordinary numbers, and with infinities for what is loaded ([`sound`]).
fn ran(f: impl Fn(&mut Code, [V; 4])) -> Fast {
    let (before, after, done) = made(f);
    let loads = NUMBERS.iter().copied().chain([f32::INFINITY]);
    for host in HOSTS {
        for (x, y) in NUMBERS.iter().flat_map(|&x| NUMBERS.map(|y| (x, y))) {
            for z in loads.clone() {
                for w in [0.0, 2.0, f32::INFINITY] {
                    let inputs = [x, y, z, w].map(f32::to_bits);
                    let ((want, seen), (got, _)) =
                        (run(&before, &inputs, host), run(&after, &inputs, host));
                    let on = format!("{x} {y} {z} {w} on {host:?}");
                    assert!(
                        sound(&odd(&before, &seen), &want, &got),
                        "{want:x?} became {got:x?}: {on}"
                    );
                }
            }
        }
    }
    done
}

fn plain(f: impl Fn(&mut Code, [V; 4])) -> [u32; 3] {
    let done = ran(f);
    [done.plain, done.kept, done.guarded]
}

/// What the tests are there for: `normalize`, a mean and a power, each of zero.
#[test]
fn zero_times_what_zero_makes_infinite_is_zero() {
    // v * rsq(dot(v, v))
    assert_eq!(
        plain(|c, [x, y, ..]| {
            let d = c.bin(Bin::Mul, y, y);
            let d = c.fmad(x, x, d);
            let r = c.unary(25, d);
            let (x, y) = (c.legacy(x, r), c.legacy(y, r));
            c.store(x);
            c.store(y)
        }),
        [2, 0, 1]
    );
    // sum * rcp(count)
    assert_eq!(
        plain(|c, [x, y, ..]| {
            let one = c.k(1.0);
            let r = c.bin(Bin::SDiv, one, y);
            for x in [x, y] {
                let x = c.legacy(x, r);
                c.store(x)
            }
        }),
        [2, 0, 1]
    );
    // exp2(exponent * log2(base))
    assert_eq!(
        plain(|c, [x, y, ..]| {
            let x = c.unary(6, x);
            let l = c.unary(23, x);
            let (a, b) = (c.legacy(y, l), c.legacy(x, l));
            for l in [a, b] {
                let p = c.unary(21, l);
                c.store(p)
            }
        }),
        [2, 0, 1]
    );
}

/// 0 * 1/(k - depth), as a program of the title has it (`08ef61b38bdc988b`), and of a numerator
/// that is not a constant.
#[test]
fn a_quotient_by_a_difference_of_equals_is_guarded() {
    assert_eq!(
        plain(|c, [x, y, z, _]| {
            let one = c.k(1.0);
            let d = c.bin(Bin::Sub, one, x);
            let (q, p) = (c.bin(Bin::SDiv, one, d), c.bin(Bin::SDiv, z, d));
            let (q, p) = (c.legacy(q, y), c.legacy(p, y));
            c.store(q);
            c.store(p)
        }),
        [2, 0, 3]
    );
}

#[test]
fn what_is_loaded_may_be_infinite_and_is_guarded() {
    let of = |f: fn(&mut Code, [V; 4]) -> [V; 2]| {
        plain(move |c, of| {
            let [a, b] = f(c, of);
            let (p, q) = (c.legacy(a, b), c.legacy(b, a));
            let r = c.bin(Bin::Add, p, q);
            c.store(r)
        })
    };
    assert_eq!(of(|_, [x, _, z, _]| [x, z]), [2, 0, 1]);
    // An input of the stage is finite.
    assert_eq!(of(|_, [x, y, ..]| [x, y]), [2, 0, 0]);
    // As it comes through other operations. (The maximum of two zeros is put together by bits.)
    assert_eq!(
        of(|c, [x, y, z, w]| {
            let z = c.max_min(true, z, w);
            let z = c.fmad(y, y, z);
            [x, z]
        }),
        [2, 0, 3]
    );
}

/// A single multiply is not worth a guard, or more than one.
#[test]
fn a_program_is_left_as_it_is_where_the_guards_are_as_long() {
    let done = ran(|c, [x, _, z, w]| {
        let (z, w) = (c.unary(21, z), c.unary(21, w));
        let q = c.bin(Bin::SDiv, z, w);
        let r = c.legacy(x, q);
        c.store(r)
    });
    assert_eq!((done.plain, done.kept), (0, 1));
}

/// Where the program asks for an infinity or a NaN, it gets one, and the multiply its tests.
#[test]
fn what_the_program_asks_for_stays() {
    let one_over = |c: &mut Code, x: V| {
        let one = c.k(1.0);
        c.bin(Bin::SDiv, one, x)
    };
    let asks: [fn(&mut Code, V) -> V; 3] = [
        |c, x| {
            let inf = c.k(f32::INFINITY);
            c.m.cmp(c.at, pred::OEQ, x, inf)
        },
        |c, x| {
            let (x, exponent) = (c.bits(x), c.m.i32(0x7F80_0000));
            let x = c.bin(Bin::And, x, exponent);
            c.m.cmp(c.at, pred::EQ, x, exponent)
        },
        |c, x| {
            let huge = c.k(1e30);
            c.m.cmp(c.at, pred::OGT, x, huge)
        },
    ];
    for (n, ask) in asks.into_iter().enumerate() {
        let (before, after, done) = made(|c, [x, y, ..]| {
            let q = one_over(c, x);
            let asked = ask(c, q);
            let (three, four) = (c.k(3.0), c.k(4.0));
            let r = c.m.select(c.at, asked, three, four);
            c.store(r);
            let (a, b) = (c.legacy(q, y), c.legacy(y, q));
            let r = c.bin(Bin::Add, a, b);
            c.store(r)
        });
        assert_eq!((done.plain, done.kept), (0, 2), "{n}");
        let inputs = [0.0f32, 0.0, 0.0, 0.0].map(f32::to_bits);
        for host in HOSTS {
            assert_eq!(run(&before, &inputs, host).0, run(&after, &inputs, host).0);
        }
    }
    // Of a product with a root that may be of a number below zero.
    let (.., done) = made(|c, [x, y, ..]| {
        let root = c.unary(24, x);
        let nan = c.is_nan(root);
        let r = c.m.select(c.at, nan, y, root);
        let (a, b) = (c.legacy(root, y), c.legacy(y, r));
        c.store(a);
        c.store(b)
    });
    assert_eq!(done.plain, 0);
}

/// A plain product of zeros may be -0.
#[test]
fn a_zeros_sign_read_as_bits_stays() {
    let done = ran(|c, [x, y, ..]| {
        let r = c.legacy(x, y);
        let (bits, sign) = (c.bits(r), c.m.i32(0x8000_0000));
        let sign = c.bin(Bin::And, bits, sign);
        let one = c.k(1.0);
        let one = c.bits(one);
        let r = c.bin(Bin::Or, sign, one);
        let r = c.float(r);
        c.store(r);
        let r = c.legacy(y, y);
        let r = c.legacy(x, r);
        c.store(r)
    });
    assert_eq!((done.plain, done.kept), (2, 1));
}

/// Three of what stands for infinities multiplied are finite, and times a zero a zero.
#[test]
fn three_infinities_multiplied_are_finite() {
    for n in 1..=3 {
        let done = ran(move |c, [x, y, ..]| {
            let one = c.k(1.0);
            let q = c.bin(Bin::SDiv, one, x);
            let mut p = q;
            for _ in 1..n {
                p = c.bin(Bin::Mul, p, q);
            }
            for _ in 0..3 {
                let r = c.legacy(p, y);
                let r = c.unary(7, r);
                c.store(r);
                p = c.neg(p);
            }
        });
        assert_eq!((done.plain, done.kept), (3, 0), "{n}");
    }
}

/// What packs a color into bits leaves the sign's out, and a maximum with a number above zero is
/// no zero.
#[test]
fn a_zeros_sign_is_not_read_where_its_bit_is_left_out() {
    let done = ran(|c, [x, y, ..]| {
        let (nine, tiny, scale) = (c.m.i32(9), c.k(1e-4), c.m.i32(0x0780_4000));
        let k = c.m.i32(0x1FF);
        let r = c.legacy(x, y);
        let bits = c.bits(r);
        let low = c.bin(Bin::And, bits, k);
        let high = c.bin(Bin::Shl, bits, nine);
        let r = c.binary(FMAX, r, tiny);
        let bits = c.bits(r);
        let exponent = c.bin(Bin::Add, bits, scale);
        for r in [low, high, exponent] {
            c.store(r)
        }
    });
    assert_eq!((done.plain, done.kept), (1, 0));
}

/// [`random_program`], the last two of its inputs loaded.
fn random_loads(seed: u64) -> Module {
    let mut m = random_program(seed);
    let int = m.int(32);
    let load = m.dx_func("bufferLoad.i32", Attr::ReadOnly, int, &[int]);
    for i in 0..m.insts.len() {
        if let Op::Call(f, args) = &m.insts[i].op
            && m.funcs[*f as usize].name == "dx.op.loadInput.i32"
            && m.int_value(args[1]) >= Some(2)
        {
            m.insts[i].op = Op::Call(load, args.clone());
        }
    }
    m.optimise(MODULE);
    m
}

/// Whether finite numbers multiplied came to an infinity in a run of `m`.
fn overflows(m: &Module, seen: &[(u32, u64)]) -> bool {
    let mut now = vec![0; m.insts.len()];
    seen.iter().any(|&(i, bits)| {
        now[i as usize] = bits;
        let finite = |v: V| match v {
            V::Inst(x) => f32::from_bits(now[x as usize] as u32).is_finite(),
            _ => true,
        };
        let op = &m.insts[i as usize].op;
        let made = match op {
            &Op::Bin(Bin::Mul, a, b) => finite(a) && finite(b),
            Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.tertiary.f32" => {
                args[1..].iter().all(|&v| finite(v))
            }
            _ => false,
        };
        made && f32::from_bits(bits as u32).is_infinite()
    })
}

/// Whether every float constant `m` reads is one a program has.
fn usual_constants(m: &Module) -> bool {
    let mut usual = true;
    for &i in m.blocks.iter().flat_map(|b| b.phis.iter().chain(&b.body)) {
        super::super::super::for_each_operand(&m.insts[i as usize].op, |v| {
            let x = m.rv_float_bits(v).map_or(0.0, f32::from_bits).abs();
            usual &= x == 0.0 || (1e-6..1e4).contains(&x);
        });
        // (The bits of an infinity or a NaN from any lane.)
        if let Op::Call(_, args) = &m.insts[i as usize].op {
            usual &= !args.iter().any(|&v| m.int_value(v) >= Some(0x7F80_0000));
        }
    }
    usual
}

/// Random programs on every kind of host, over ordinary numbers and loaded infinities. Returns
/// how many multiplies are plain in them, how many runs were looked at, and in how many of these
/// something else was stored than has to be.
fn random_programs(seeds: std::ops::Range<u64>) -> (u32, u32, u32) {
    let (mut plain, mut runs, mut over, mut other) = (0, 0, 0, 0);
    for seed in seeds {
        let (before, mut after) = (random_loads(seed), random_loads(seed));
        let done = after.fast_multiplies();
        if done.plain == 0 || !usual_constants(&before) {
            continue;
        }
        plain += done.plain;
        assert!(after.is_well_formed());
        after.optimise(DEAD);
        let mut rng = Rng(seed ^ 0xFA57);
        for round in 0..44 {
            let mut inputs = [(); 4].map(|()| rng.of(&NUMBERS) * rng.of(&[1.0, 1.0, 0.37, -2.6]));
            for x in &mut inputs[2..] {
                if rng.below(4) == 0 {
                    *x = f32::INFINITY;
                }
            }
            let (host, bits) = (HOSTS[round % HOSTS.len()], inputs.map(f32::to_bits));
            let (want, seen) = run(&before, &bits, host);
            let odd = odd(&before, &seen);
            if odd.nan || odd.bits || odd.large {
                continue;
            }
            let (got, seen) = run(&after, &bits, host);
            // What stands for an infinity is too large again when enough of them are multiplied,
            // which the pass takes for granted not to happen.
            if overflows(&after, &seen) {
                over += 1;
                continue;
            }
            runs += 1;
            if !sound(&odd, &want, &got) {
                println!("{want:x?} became {got:x?}: seed {seed}, {inputs:?}, {host:?}");
                other += 1;
            }
        }
    }
    assert!(over * 100 < runs, "{over} of {runs}");
    (plain, runs, other)
}

#[test]
fn random_programs_store_what_they_have_to() {
    let (plain, runs, other) = random_programs(0..6_000);
    assert!(plain > 1_000 && runs > 20_000, "{plain} {runs}");
    assert_eq!(other, 0);
}

/// The same over many more programs, for when the pass changes. What stands for an infinity gives
/// something else in a few: 1 times a quotient by zero over itself, and a root of what is below
/// zero then.
#[test]
#[ignore = "a minute"]
fn many_random_programs_store_what_they_have_to() {
    let (plain, runs, other) = random_programs(6_000..100_000);
    println!("{plain} {runs} {other}");
    assert!(other * 10_000 < runs, "{other} of {runs}");
}

/// Once more over a module changes nothing.
#[test]
fn nothing_is_left_for_a_second_time() {
    let (_, mut after, done) = made(|c, [x, y, z, _]| {
        for a in [x, y] {
            let r = c.legacy(a, z);
            c.store(r)
        }
    });
    assert_eq!(done.plain, 2);
    assert_eq!(after.fast_multiplies(), Fast::default());
}
