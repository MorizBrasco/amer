//! Runs one thread group of a compute module on the CPU, for the tests of what the threads of
//! a group give each other: the threads go on in a random order between the points they wait
//! for each other at, and an access of group memory by two host waves that no barrier orders is
//! an error whether or not the order made a difference this time. So is a load of a buffer view
//! one host wave stored to and another loads with no barrier between (not two stores).

use std::collections::HashMap;

use super::{Bin, Cast, Const, Module, Op, Rmw, Term, Ty, TypeDef, V, pred};

thread_local! {
    /// The words of the program's user data in the run of each seed, for a test that says them;
    /// each is its own number otherwise.
    pub(crate) static USER_WORDS: std::cell::RefCell<Vec<Vec<u32>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// How a group is run.
#[derive(Clone, Copy)]
pub(crate) struct Group {
    pub threads: u32,
    /// The lanes of a host wave.
    pub wave: u32,
    pub seed: u64,
}

/// What a run gave.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Ran {
    /// Per thread (by its index in the host's group): the values it stored to views, in order.
    pub stored: Vec<Vec<u32>>,
    /// The group barriers each thread passed.
    pub meets: u32,
}

/// A value: its bits, or those of its fields.
#[derive(Clone, Debug)]
enum Val {
    One(u64),
    Many(Vec<u64>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Runs,
    /// At this barrier or wave operation.
    Meets(u32),
    Asks(u32),
    Ended,
}

struct Thread {
    regs: Vec<Option<Val>>,
    block: usize,
    at: usize,
    state: State,
}

/// The host waves (a bit each) that accessed a dword since the last barrier: with plain writes
/// (and the last value written), atomics and reads.
#[derive(Clone, Copy, Default)]
struct Since {
    wrote: u64,
    value: u32,
    atomic: u64,
    read: u64,
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n
    }
}

fn low(bits: u32) -> u64 {
    if bits >= 64 { !0 } else { (1 << bits) - 1 }
}

fn signed(bits: u32, x: u64) -> i64 {
    ((x << (64 - bits)) as i64) >> (64 - bits)
}

struct Run<'a> {
    m: &'a Module,
    /// [`USER_WORDS`] of this run.
    words: Option<Vec<u32>>,
    wave: u32,
    /// Per thread: its host wave and lane. (A host may give a wave any threads of the group.)
    lanes: Vec<(u32, u32)>,
    threads: Vec<Thread>,
    shared: Vec<Vec<u32>>,
    since: Vec<Vec<Since>>,
    /// The dwords stored through views, by their byte (one memory for all views), and what
    /// accessed them since the last barrier.
    views: HashMap<u64, (u32, Since)>,
    ran: Ran,
}

impl Module {
    /// Runs the module's `main` for one group; an error says what no host promises.
    pub(crate) fn run_group(&self, group: Group) -> Result<Ran, String> {
        let mut rng = Rng(group.seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        // threads dealt to the lanes of the waves at random
        let mut deal: Vec<u32> = (0..group.threads).collect();
        for n in (1..deal.len()).rev() {
            deal.swap(n, rng.below(n + 1));
        }
        let shared: Vec<Vec<u32>> = self
            .globals
            .iter()
            .map(|g| match (&self.types[g.ty.0 as usize], g.init) {
                (&TypeDef::Array(n, _), None) => {
                    (0..n).map(|_| rng.below(1 << 30) as u32).collect()
                }
                (_, Some(init)) => match &self.consts[init as usize].1 {
                    Const::Aggregate(of) => of.iter().map(|&c| self.const_bits(c) as u32).collect(),
                    _ => Vec::new(),
                },
                _ => Vec::new(),
            })
            .collect();
        let mut run = Run {
            m: self,
            words: USER_WORDS.with_borrow(|all| all.get(group.seed as usize).cloned()),
            wave: group.wave,
            lanes: deal
                .iter()
                .map(|&n| (n / group.wave, n % group.wave))
                .collect(),
            threads: (0..group.threads)
                .map(|_| Thread {
                    regs: vec![None; self.insts.len()],
                    block: 0,
                    at: 0,
                    state: State::Runs,
                })
                .collect(),
            since: shared
                .iter()
                .map(|g| vec![Since::default(); g.len()])
                .collect(),
            views: HashMap::new(),
            shared,
            ran: Ran {
                stored: vec![Vec::new(); group.threads as usize],
                meets: 0,
            },
        };
        let mut left = 40_000_000u64;
        loop {
            let runs: Vec<usize> = (0..run.threads.len())
                .filter(|&t| run.threads[t].state == State::Runs)
                .collect();
            if runs.is_empty() {
                if run.answer_waves()? {
                    continue;
                }
                if run.threads.iter().all(|t| t.state == State::Ended) {
                    return Ok(run.ran);
                }
                run.meet()?;
                continue;
            }
            let t = runs[rng.below(runs.len())];
            for _ in 0..=rng.below(40) {
                if run.threads[t].state != State::Runs {
                    break;
                }
                run.step(t)?;
                left = left.checked_sub(1).ok_or("the group does not end")?;
            }
        }
    }

    fn const_bits(&self, c: u32) -> u64 {
        match &self.consts[c as usize].1 {
            Const::Int(x) => *x as u64 & low(self.bits(self.consts[c as usize].0)),
            Const::Float(f) => u64::from(*f),
            _ => 0,
        }
    }

    fn bits(&self, ty: Ty) -> u32 {
        match self.types[ty.0 as usize] {
            TypeDef::Int(bits) => bits,
            TypeDef::Half => 16,
            TypeDef::Double => 64,
            _ => 32,
        }
    }
}

impl Run<'_> {
    fn value(&self, t: usize, v: V) -> Result<Val, String> {
        Ok(match v {
            V::Const(c) => Val::One(self.m.const_bits(c)),
            // a pointer: the global, and the dword in it
            V::Global(g) => Val::One(u64::from(g) << 32),
            V::Func(_) => Val::One(0),
            V::Inst(i) => self.threads[t].regs[i as usize]
                .clone()
                .ok_or(format!("%{i} read before it is made"))?,
        })
    }

    fn one(&self, t: usize, v: V) -> Result<u64, String> {
        match self.value(t, v)? {
            Val::One(x) => Ok(x),
            Val::Many(_) => Err("a number expected".into()),
        }
    }

    /// The dword `ptr` leads to, noted as accessed by thread `t`.
    fn dword(&mut self, t: usize, ptr: V, write: Option<Option<u32>>) -> Result<&mut u32, String> {
        let p = self.one(t, ptr)?;
        let (g, n) = ((p >> 32) as usize, p as u32 as usize);
        let wave = self.lanes[t].0;
        if self.m.globals[g].init.is_none() {
            let s = self.since[g]
                .get_mut(n)
                .ok_or(format!("dword {n} of {}", self.shared[g].len()))?;
            let me = 1u64 << wave;
            let race = match write {
                // (waves that write one value do not race)
                Some(Some(x)) => {
                    let race = s.wrote & !me != 0 && s.value != x || (s.atomic | s.read) & !me != 0;
                    (s.wrote, s.value) = (s.wrote | me, x);
                    race
                }
                Some(None) => {
                    s.atomic |= me;
                    (s.wrote | s.read) & !me != 0
                }
                None => {
                    s.read |= me;
                    (s.wrote | s.atomic) & !me != 0
                }
            };
            if race {
                return Err(format!("two host waves race for dword {n}"));
            }
        }
        self.shared[g].get_mut(n).ok_or(format!("dword {n}"))
    }

    /// The next instruction of thread `t`.
    fn step(&mut self, t: usize) -> Result<(), String> {
        let m = self.m;
        let (b, at) = (self.threads[t].block, self.threads[t].at);
        let Some(&i) = m.blocks[b].body.get(at) else {
            return self.leave(t);
        };
        let inst = &m.insts[i as usize];
        let bits = m.bits(inst.ty);
        let r = match &inst.op {
            Op::Bin(op, a, c) => {
                let (x, y) = (self.one(t, *a)?, self.one(t, *c)?);
                let n = y.min(63) as u32;
                Val::One(
                    match (&m.types[inst.ty.0 as usize], op) {
                        (TypeDef::Float, _) => {
                            let (x, y) = (f32::from_bits(x as u32), f32::from_bits(y as u32));
                            u64::from((float(*op, x.into(), y.into())? as f32).to_bits())
                        }
                        (TypeDef::Double, _) => {
                            float(*op, f64::from_bits(x), f64::from_bits(y))?.to_bits()
                        }
                        (_, Bin::Add) => x.wrapping_add(y),
                        (_, Bin::Sub) => x.wrapping_sub(y),
                        (_, Bin::Mul) => x.wrapping_mul(y),
                        (_, Bin::And) => x & y,
                        (_, Bin::Or) => x | y,
                        (_, Bin::Xor) => x ^ y,
                        (_, Bin::Shl) => x << n,
                        (_, Bin::LShr) => x >> n,
                        (_, Bin::AShr) => (signed(bits, x) >> n) as u64,
                        (_, Bin::UDiv) => x.checked_div(y).ok_or("a division by zero")?,
                        (_, Bin::URem) => x.checked_rem(y).ok_or("a division by zero")?,
                        (_, Bin::SDiv) => return Err("a signed division".into()),
                    } & low(bits),
                )
            }
            Op::Cast(op, v) => {
                let (x, from) = (self.one(t, *v)?, m.bits(m.type_of(*v)));
                Val::One(match op {
                    Cast::Trunc | Cast::ZExt | Cast::Bitcast => x & low(bits),
                    Cast::SExt => signed(from, x) as u64 & low(bits),
                    Cast::FpToSi if from == 32 => f32::from_bits(x as u32) as i32 as u64 & low(bits),
                    Cast::UiToFp if bits == 32 => (x as f32).to_bits().into(),
                    _ => return Err("a cast of floats".into()),
                })
            }
            Op::Cmp(p, a, c) => {
                let from = m.bits(m.type_of(*a));
                let (x, y) = (self.one(t, *a)?, self.one(t, *c)?);
                let (sx, sy) = (signed(from, x), signed(from, y));
                Val::One(u64::from(match *p {
                    pred::EQ => x == y,
                    pred::NE => x != y,
                    pred::IUGT => x > y,
                    pred::IUGE => x >= y,
                    pred::IULT => x < y,
                    pred::IULE => x <= y,
                    pred::SGT => sx > sy,
                    pred::SGE => sx >= sy,
                    pred::SLT => sx < sy,
                    pred::SLE => sx <= sy,
                    p => return Err(format!("comparison {p}")),
                }))
            }
            Op::Select(c, a, d) => self.value(t, if self.one(t, *c)? != 0 { *a } else { *d })?,
            Op::Extract(a, n) => match self.value(t, *a)? {
                Val::Many(of) => Val::One(of[*n as usize]),
                Val::One(_) => return Err("a field of a number".into()),
            },
            Op::Gep(_, p, index) => {
                let (p, n) = (
                    self.one(t, *p)?,
                    self.one(t, *index.last().ok_or("no index")?)?,
                );
                Val::One(p + (n & 0xFFFF_FFFF))
            }
            Op::Load(p) => Val::One(u64::from(*self.dword(t, *p, None)?)),
            Op::Store(p, v) => {
                let x = self.one(t, *v)? as u32;
                *self.dword(t, *p, Some(Some(x)))? = x;
                Val::One(0)
            }
            Op::AtomicRmw(op, p, v) => {
                let x = self.one(t, *v)? as u32;
                let d = self.dword(t, *p, Some(None))?;
                let old = *d;
                let (so, sx) = (old as i32, x as i32);
                *d = match op {
                    Rmw::Xchg => x,
                    Rmw::Add => old.wrapping_add(x),
                    Rmw::Sub => old.wrapping_sub(x),
                    Rmw::And => old & x,
                    Rmw::Or => old | x,
                    Rmw::Xor => old ^ x,
                    Rmw::Max => so.max(sx) as u32,
                    Rmw::Min => so.min(sx) as u32,
                    Rmw::UMax => old.max(x),
                    Rmw::UMin => old.min(x),
                };
                Val::One(u64::from(old))
            }
            Op::CmpXchg(p, is, new) => {
                let (is, new) = (self.one(t, *is)? as u32, self.one(t, *new)? as u32);
                let d = self.dword(t, *p, Some(None))?;
                let old = *d;
                if old == is {
                    *d = new;
                }
                Val::Many(vec![u64::from(old), u64::from(old == is)])
            }
            Op::Call(f, args) => match self.call(t, i, &m.funcs[*f as usize].name, args)? {
                Some(r) => r,
                None => return Ok(()),
            },
            Op::Phi(_) => return Err("a join inside a block".into()),
        };
        self.threads[t].regs[i as usize] = Some(r);
        self.threads[t].at += 1;
        Ok(())
    }

    /// Thread `t` leaves its block.
    fn leave(&mut self, t: usize) -> Result<(), String> {
        let b = self.threads[t].block;
        let to = match self.m.blocks[b].term.ok_or("a block without an end")? {
            Term::Ret => {
                self.threads[t].state = State::Ended;
                return Ok(());
            }
            Term::Br(to) => to,
            Term::CondBr(c, yes, no) => {
                if self.one(t, c)? != 0 {
                    yes
                } else {
                    no
                }
            }
        };
        let mut joined = Vec::new();
        for &p in &self.m.blocks[to].phis {
            let Op::Phi(from) = &self.m.insts[p as usize].op else {
                unreachable!()
            };
            let &(v, _) = from
                .iter()
                .find(|x| x.1 == b)
                .ok_or(format!("%{p} without a value from {b}"))?;
            joined.push((p, self.value(t, v)?));
        }
        let thread = &mut self.threads[t];
        for (p, v) in joined {
            thread.regs[p as usize] = Some(v);
        }
        (thread.block, thread.at) = (to, 0);
        Ok(())
    }

    /// A call: its result, or `None` where the thread waits for others in it.
    fn call(&mut self, t: usize, i: u32, name: &str, args: &[V]) -> Result<Option<Val>, String> {
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        let base = name.split('.').next().unwrap_or(name);
        let arg = |n: usize| self.one(t, args[n]);
        let one = |x: u32| Ok(Some(Val::One(u64::from(x))));
        match base {
            "waveGetLaneIndex" => one(self.lanes[t].1),
            _ if base.starts_with("wave") => {
                self.threads[t].state = State::Asks(i);
                Ok(None)
            }
            "barrier" => {
                if arg(1)? & 1 == 0 {
                    return one(0);
                }
                self.threads[t].state = State::Meets(i);
                Ok(None)
            }
            "flattenedThreadIdInGroup" => one(t as u32),
            "threadIdInGroup" | "threadId" => one(if arg(1)? == 0 { t as u32 } else { 0 }),
            "groupId" => one(0),
            "createHandleFromBinding" | "createHandleFromHeap" => one(0),
            "annotateHandle" => Ok(Some(self.value(t, args[1])?)),
            "cbufferLoadLegacy" => {
                let row = arg(2)? as u32;
                let word = |n: u32| match &self.words {
                    Some(all) => all.get(n as usize).copied().unwrap_or(0),
                    None => n,
                };
                Ok(Some(Val::Many(
                    (0..4).map(|k| u64::from(word(4 * row + k))).collect(),
                )))
            }
            "bufferLoad" | "getDimensions" => Ok(Some(Val::Many(vec![0; 5]))),
            "rawBufferLoad" => {
                let mask = arg(4)?;
                let mut out = vec![0; 5];
                for k in (0..4).filter(|k| mask >> k & 1 != 0) {
                    out[k] = self.view(t, args, k as u64, None)?.into();
                }
                Ok(Some(Val::Many(out)))
            }
            "rawBufferStore" => {
                let mask = arg(8)?;
                for k in (0..4).filter(|k| mask >> k & 1 != 0) {
                    let x = self.one(t, args[4 + k])? as u32;
                    self.view(t, args, k as u64, Some(x))?;
                    self.ran.stored[t].push(x);
                }
                one(0)
            }
            "unaryBits" => {
                let (op, x) = (arg(0)?, arg(1)? as u32);
                one(match op {
                    30 => x.reverse_bits(),
                    31 => x.count_ones(),
                    32 if x != 0 => x.trailing_zeros(),
                    33 if x != 0 => x.leading_zeros(),
                    32 | 33 => u32::MAX,
                    _ => return Err(format!("bit operation {op}")),
                })
            }
            "unary" if name.ends_with(".f32") => {
                let (op, x) = (arg(0)?, f32::from_bits(arg(1)? as u32));
                one(match op {
                    7 => x.clamp(0.0, 1.0),
                    27 => x.floor(),
                    _ => return Err(format!("unary operation {op}")),
                }
                .to_bits())
            }
            "binary" if name.ends_with(".i32") => {
                let (op, x, y) = (arg(0)?, arg(1)? as u32, arg(2)? as u32);
                one(match op {
                    37 => (x as i32).max(y as i32) as u32,
                    38 => (x as i32).min(y as i32) as u32,
                    39 => x.max(y),
                    40 => x.min(y),
                    _ => return Err(format!("binary operation {op}")),
                })
            }
            "makeDouble" => Ok(Some(Val::One(arg(1)? | arg(2)? << 32))),
            "splitDouble" => {
                let x = arg(1)?;
                Ok(Some(Val::Many(vec![x & 0xFFFF_FFFF, x >> 32])))
            }
            _ => Err(format!("a call of {name}")),
        }
    }

    /// A load, or a store of `x`, of the dword `k` past the address a raw buffer call takes.
    fn view(&mut self, t: usize, args: &[V], k: u64, x: Option<u32>) -> Result<u32, String> {
        let me = 1u64 << self.lanes[t].0;
        // (the offset past the index is undefined where the view has none)
        let at = self.one(t, args[2])? + self.one(t, args[3]).unwrap_or(0);
        let at = (at & 0xFFFF_FFFF) + 4 * k;
        let (value, since) = self.views.entry(at).or_default();
        match x {
            Some(x) => (*value, since.wrote) = (x, since.wrote | me),
            None => since.read |= me,
        }
        let other = if x.is_some() { since.read } else { since.wrote };
        if other & !me != 0 {
            return Err(format!("no barrier between a store and a load of byte {at} of a view"));
        }
        Ok(*value)
    }

    /// Answers one wave operation whose lanes have all come that will: whether there was one.
    fn answer_waves(&mut self) -> Result<bool, String> {
        for wave in 0..self.threads.len() as u32 / self.wave {
            let here = |s: &Self, t: usize| match s.threads[t].state {
                State::Asks(i) if s.lanes[t].0 == wave => {
                    Some((s.threads[t].block, s.threads[t].at, i))
                }
                _ => None,
            };
            // (the one furthest back first: the lanes behind it may still come to the others)
            let Some((_, _, i)) = (0..self.threads.len()).filter_map(|t| here(self, t)).min()
            else {
                continue;
            };
            let mut lanes: Vec<usize> = (0..self.threads.len())
                .filter(|&t| here(self, t).is_some_and(|h| h.2 == i))
                .collect();
            lanes.sort_by_key(|&t| self.lanes[t].1);
            let Op::Call(f, args) = &self.m.insts[i as usize].op else {
                unreachable!()
            };
            let name = self.m.funcs[*f as usize]
                .name
                .strip_prefix("dx.op.")
                .unwrap_or("");
            let mut of = Vec::new();
            for &t in &lanes {
                of.push(self.one(t, args[1])?);
            }
            let bits = |set: &dyn Fn(usize) -> bool| {
                let on = lanes.iter().enumerate().filter(|(n, _)| set(*n));
                on.fold(0u64, |m, (_, &t)| m | 1 << self.lanes[t].1)
            };
            let all: Val = match name.split('.').next().unwrap_or(name) {
                "waveReadLaneFirst" => Val::One(of[0]),
                "waveReadLaneAt" => {
                    let lane = self.one(lanes[0], args[2])? as u32;
                    let n = lanes.iter().position(|&t| self.lanes[t].1 == lane);
                    Val::One(of[n.ok_or(format!("lane {lane} read, which is not here"))?])
                }
                "waveAnyTrue" => Val::One(u64::from(of.iter().any(|&x| x != 0))),
                "waveAllTrue" => Val::One(u64::from(of.iter().all(|&x| x != 0))),
                "waveActiveBallot" => Val::Many(vec![bits(&|n| of[n] != 0), 0, 0, 0]),
                "waveActiveOp" => {
                    let (op, unsigned) = (
                        self.one(lanes[0], args[2])?,
                        self.one(lanes[0], args[3])? != 0,
                    );
                    let of32 = of.iter().map(|&x| x as u32);
                    Val::One(match (name, op, unsigned) {
                        ("waveActiveOp.f64", 0, _) => {
                            of.iter().map(|&x| f64::from_bits(x)).sum::<f64>().to_bits()
                        }
                        ("waveActiveOp.i32", 0, _) => of32.fold(0u32, u32::wrapping_add).into(),
                        ("waveActiveOp.i32", 2, true) => of32.min().unwrap_or(0).into(),
                        ("waveActiveOp.i32", 3, true) => of32.max().unwrap_or(0).into(),
                        _ => return Err(format!("{name} {op}")),
                    })
                }
                _ => return Err(format!("a call of {name}")),
            };
            for t in lanes {
                let thread = &mut self.threads[t];
                thread.regs[i as usize] = Some(all.clone());
                thread.at += 1;
                thread.state = State::Runs;
            }
            return Ok(true);
        }
        Ok(false)
    }

    /// Every thread stands at a barrier or has ended: the group goes on if they all stand at
    /// one.
    fn meet(&mut self) -> Result<(), String> {
        let first = self.threads[0].state;
        if self.threads.iter().any(|t| t.state != first) {
            return Err("the threads of the group wait at different barriers".into());
        }
        for t in &mut self.threads {
            t.state = State::Runs;
            t.at += 1;
        }
        self.since
            .iter_mut()
            .flatten()
            .chain(self.views.values_mut().map(|v| &mut v.1))
            .for_each(|s| *s = Since::default());
        self.ran.meets += 1;
        Ok(())
    }
}

fn float(op: Bin, x: f64, y: f64) -> Result<f64, String> {
    match op {
        Bin::Add => Ok(x + y),
        Bin::Sub => Ok(x - y),
        Bin::Mul => Ok(x * y),
        _ => Err("a float operation".into()),
    }
}
