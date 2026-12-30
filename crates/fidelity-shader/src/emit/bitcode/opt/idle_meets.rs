//! Group barriers that order nothing, left out ([`IDLE_MEETS`]).
//!
//! A console wave64 program run as two host waves of 32 gets a group barrier around each value
//! the halves give each other and before the accesses of group memory they share
//! (`lower.rs`). Many of them only guard what a barrier beside them guards too. This grows out
//! of LarpCity PR #772 (as LarpRTX ported it), which matched three such places within one
//! block; here the accesses either side of a barrier are followed through the program.
//!
//! Every thread of the group passes the same barriers in the same order (the lowering says so,
//! or the pass does not run: `Lower::meets_in_step`). An access A of one thread and an access B
//! of another that only the barrier X keeps in order then lie on ways A .. X and X .. B with no
//! other barrier on them. So X can go if no access that reaches it that way conflicts with one
//! it reaches that way. Two accesses conflict if one of them writes and they may be to one
//! place.
//!
//! Only a barrier of exactly the mode the lowering gives its own (the group waits, group memory
//! is fenced) goes, never one that fences views. That one does not order views by the letter,
//! but the wait does in practice: it stays where a view access before it and one after it
//! conflict, whatever views they are to.

use super::{Bin, Effect, Module, Op, V, successors};

/// The mode of a barrier that may go: the group waits, with a shared-memory fence. One that
/// has these bits among others ends the ways the pass follows.
const MEETS: u64 = 1 | 8;

/// Dwords of a global in group memory: the global (`None`: not known) and the first and last
/// index the access may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    global: Option<u32>,
    first: u64,
    last: u64,
}

impl Place {
    fn may_be(self, other: Place) -> bool {
        match (self.global, other.global) {
            (Some(a), Some(b)) => a == b && self.first <= other.last && other.first <= self.last,
            _ => true,
        }
    }
}

/// What an instruction is to the order between threads; the others are left out.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// A barrier that ends a way, and whether it may go.
    Meet {
        inst: u32,
        idle: bool,
    },
    Shared {
        at: Place,
        writes: bool,
    },
    /// A view, or an output.
    View {
        writes: bool,
    },
}

/// The accesses on the ways to or from a barrier up to the next one.
#[derive(Default)]
struct Window {
    shared: Vec<(Place, bool)>,
    view: bool,
    view_writes: bool,
}

impl Window {
    /// Takes in `steps`; whether a barrier ended them.
    fn take(&mut self, steps: impl Iterator<Item = Step>) -> bool {
        for step in steps {
            match step {
                Step::Meet { .. } => return true,
                Step::Shared { at, writes } => {
                    if !self.shared.contains(&(at, writes)) {
                        self.shared.push((at, writes));
                    }
                }
                Step::View { writes } => {
                    self.view = true;
                    self.view_writes |= writes;
                }
            }
        }
        false
    }

    fn conflicts(&self, after: &Window) -> bool {
        self.view_writes && after.view
            || self.view && after.view_writes
            || self.shared.iter().any(|&(a, wa)| {
                after
                    .shared
                    .iter()
                    .any(|&(b, wb)| (wa || wb) && a.may_be(b))
            })
    }
}

impl Module {
    /// Leaves out the barriers that order nothing, one after the other (each may only have been
    /// idle because of the next). Returns whether one went. A barrier that stays once stays: the
    /// ways of the others only grow.
    pub(super) fn drop_idle_meets(&mut self) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let mut steps = self.meet_steps(&tree.order);
        let succs: Vec<Vec<usize>> = self
            .blocks
            .iter()
            .map(|b| successors(b.term).iter().copied().collect())
            .collect();
        let mut gone = vec![false; self.insts.len()];
        for &b in &tree.order {
            let mut k = 0;
            while k < steps[b].len() {
                if let Step::Meet { inst, idle: true } = steps[b][k] {
                    let before = window(&steps, &tree.preds, b, k, true);
                    let after = window(&steps, &succs, b, k, false);
                    if !before.conflicts(&after) {
                        steps[b].remove(k);
                        gone[inst as usize] = true;
                        continue;
                    }
                }
                k += 1;
            }
        }
        if !gone.contains(&true) {
            return false;
        }
        for b in &mut self.blocks {
            b.body.retain(|&i| !gone[i as usize]);
        }
        true
    }

    /// Per block of `order`: its [`Step`]s.
    fn meet_steps(&self, order: &[usize]) -> Vec<Vec<Step>> {
        let effects = self.effects();
        // (a buffer the program cannot change needs no order)
        let (every, fixed) = (!self.stores_to_buffers(), self.fixed_funcs());
        let mut steps = vec![Vec::new(); self.blocks.len()];
        for &b in order {
            for &i in &self.blocks[b].body {
                let step = match self.insts[i as usize].op {
                    Op::Load(_) if self.class(&effects, i) == Effect::Pure => continue,
                    Op::Load(p) => Step::Shared {
                        at: self.shared_place(p),
                        writes: false,
                    },
                    Op::Store(p, _) | Op::AtomicRmw(_, p, _) | Op::CmpXchg(p, _, _) => {
                        Step::Shared {
                            at: self.shared_place(p),
                            writes: true,
                        }
                    }
                    Op::Call(f, ref args) if self.funcs[f as usize].name == "dx.op.barrier" => {
                        // (a mode that is not known ends no way and stays)
                        match args.get(1).and_then(|&m| self.int_k(m)) {
                            Some((_, mode)) if mode & MEETS == MEETS => Step::Meet {
                                inst: i,
                                idle: mode == MEETS,
                            },
                            _ => continue,
                        }
                    }
                    Op::Call(..) => match self.class(&effects, i) {
                        Effect::Pure | Effect::Lanes => continue,
                        Effect::Reads if self.fixed_read(i, every, &fixed) => continue,
                        Effect::Reads => Step::View { writes: false },
                        Effect::Writes => Step::View { writes: true },
                    },
                    _ => continue,
                };
                steps[b].push(step);
            }
        }
        steps
    }

    /// Where the pointer `p` may lead in group memory.
    fn shared_place(&self, p: V) -> Place {
        let unknown = Place {
            global: None,
            first: 0,
            last: u64::MAX,
        };
        let V::Inst(g) = p else { return unknown };
        let Op::Gep(_, V::Global(global), ref index) = self.insts[g as usize].op else {
            return unknown;
        };
        let &[zero, index] = index.as_slice() else {
            return unknown;
        };
        if self.int_k(zero).map(|k| k.1) != Some(0) {
            return unknown;
        }
        let (first, last) = self.index_range(index, 4);
        Place {
            global: Some(global),
            first,
            last,
        }
    }

    /// The least and the most the 32-bit index `v` can be.
    fn index_range(&self, v: V, depth: u32) -> (u64, u64) {
        if let Some((_, k)) = self.folded(v, 4) {
            return (k, k);
        }
        if depth > 0
            && let V::Inst(i) = v
            && let Op::Bin(Bin::Add, a, b) = self.insts[i as usize].op
        {
            let (a, b) = (
                self.index_range(a, depth - 1),
                self.index_range(b, depth - 1),
            );
            // (a sum that may wrap may be anything)
            return match a.1 + b.1 {
                last if last <= u64::from(u32::MAX) => (a.0 + b.0, last),
                _ => (0, u64::from(u32::MAX)),
            };
        }
        (0, self.unsigned_max(v, 32, 8))
    }
}

/// The accesses that reach step `at` of block `b` (`back`) or that it reaches, on the ways over
/// `next` that no other barrier ends.
fn window(steps: &[Vec<Step>], next: &[Vec<usize>], b: usize, at: usize, back: bool) -> Window {
    let mut w = Window::default();
    let whole = |w: &mut Window, b: usize| {
        let s = steps[b].iter().copied();
        if back { w.take(s.rev()) } else { w.take(s) }
    };
    let ended = if back {
        w.take(steps[b][..at].iter().copied().rev())
    } else {
        w.take(steps[b][at + 1..].iter().copied())
    };
    let mut seen = vec![false; steps.len()];
    let mut stack = if ended { Vec::new() } else { next[b].clone() };
    while let Some(b) = stack.pop() {
        if std::mem::replace(&mut seen[b], true) || whole(&mut w, b) {
            continue;
        }
        stack.extend(&next[b]);
    }
    w
}

#[cfg(test)]
mod tests {
    //! The cases of LarpCity PR #772's `barrier_opt_tests`, and those of the wider rule here.

    use super::super::{ALL, Attr, IDLE_MEETS, LOADS, Term, pred};
    use super::*;
    use crate::emit::bitcode::{Rmw, exec::Group};
    use crate::emit::shader::{SLOT_TABLES, Shader};

    impl Module {
        /// The modes of the barriers of a block, in order.
        fn modes_in(&self, b: usize) -> Vec<u64> {
            let barrier = |&&i: &&u32| match self.insts[i as usize].op {
                Op::Call(f, _) => self.funcs[f as usize].name == "dx.op.barrier",
                _ => false,
            };
            let mode = |&i: &u32| match &self.insts[i as usize].op {
                Op::Call(_, args) => self.int_k(args[1]).map_or(u64::MAX, |k| k.1),
                _ => unreachable!(),
            };
            self.blocks[b]
                .body
                .iter()
                .filter(barrier)
                .map(mode)
                .collect()
        }

        /// Those of the whole program, by block.
        fn modes(&self) -> Vec<u64> {
            (0..self.blocks.len())
                .flat_map(|b| self.modes_in(b))
                .collect()
        }
    }

    fn barrier(s: &mut Shader, b: usize, mode: u32) {
        let m = s.m.i32(mode);
        s.op(b, "barrier", Attr::NoDuplicate, s.t.void, 80, &[m]);
    }

    /// A shader with `n` dwords of group memory, and pointers to them.
    fn shared(n: u32) -> (Shader, usize, Vec<V>) {
        let mut s = Shader::new(false);
        s.lds_dwords = n;
        let b = s.entry;
        let lds = s.lds();
        let at = (0..n)
            .map(|k| {
                let k = s.m.i32(k);
                s.m.element(b, lds, k)
            })
            .collect();
        (s, b, at)
    }

    /// A number the module cannot know.
    fn unknown(s: &mut Shader, b: usize) -> V {
        let zero = s.m.i32(0);
        s.op(
            b,
            "threadIdInGroup.i32",
            Attr::ReadNone,
            s.t.i32,
            95,
            &[zero],
        )
    }

    fn store_word(s: &mut Shader, b: usize, uav: V, value: V) {
        let zero = s.m.i32(0);
        let undef = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, zero, undef, value, undef, undef, undef, mask, align],
        );
    }

    fn view_read(s: &mut Shader, b: usize, view: V) -> V {
        let zero = s.m.i32(0);
        let undef = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        let words = s.t.res_ret;
        let read = s.op(
            b,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            words,
            139,
            &[view, zero, undef, mask, align],
        );
        s.m.extract(b, read, 0)
    }

    /// The modes left once the pass ran over a program that ends in `b`.
    fn left(mut s: Shader, b: usize) -> Vec<u64> {
        s.m.terminate(b, Term::Ret);
        s.m.optimise(IDLE_MEETS);
        s.m.modes()
    }

    #[test]
    fn the_pass_is_no_part_of_the_public_ones() {
        let modes = |passes| {
            let mut s = Shader::new(false);
            let b = s.entry;
            barrier(&mut s, b, 11);
            barrier(&mut s, b, 9);
            s.m.terminate(b, Term::Ret);
            s.m.optimise(passes);
            s.m.modes()
        };
        let public = LOADS;
        assert_eq!(modes(public), [11, 9]);
        assert_eq!(modes(IDLE_MEETS), [11]);
        assert_eq!(modes(public | IDLE_MEETS), [11]);
        assert_eq!(ALL & IDLE_MEETS, 0);
        assert_eq!(crate::emit::parse_shader_opt(Some("0xffffffff")), ALL);
    }

    #[test]
    fn of_two_meetings_beside_each_other_the_weaker_goes() {
        // (a mode with more bits than a meeting's always stays: 15 fences device memory too)
        let (mut s, b, at) = shared(1);
        let one = s.m.i32(1);
        s.m.store(b, at[0], one);
        barrier(&mut s, b, 11);
        s.m.bin(b, Bin::Add, one, one);
        barrier(&mut s, b, 9);
        barrier(&mut s, b, 15);
        s.m.load(b, at[0]);
        assert_eq!(left(s, b), [11, 15]);
        // of two plain ones between a write and a read, one stays
        let (mut s, b, at) = shared(1);
        let one = s.m.i32(1);
        s.m.store(b, at[0], one);
        barrier(&mut s, b, 9);
        barrier(&mut s, b, 9);
        s.m.load(b, at[0]);
        assert_eq!(left(s, b), [9]);
    }

    #[test]
    fn a_meeting_between_reads_goes_and_one_with_a_write_on_a_side_stays() {
        let (mut s, b, at) = shared(4);
        let one = s.m.i32(1);
        s.m.store(b, at[0], one);
        barrier(&mut s, b, 9);
        let x = s.m.load(b, at[0]);
        barrier(&mut s, b, 9);
        let y = s.m.load(b, at[1]);
        let sum = s.m.bin(b, Bin::Add, x, y);
        barrier(&mut s, b, 9); // a write after a read
        s.m.store(b, at[0], sum);
        assert_eq!(left(s, b), [9, 9]);

        // a store between the reads (the first has nothing before it: it goes here)
        let (mut s, b, at) = shared(4);
        barrier(&mut s, b, 9);
        let x = s.m.load(b, at[0]);
        s.m.store(b, at[1], x);
        barrier(&mut s, b, 9);
        s.m.load(b, at[1]);
        assert_eq!(left(s, b), [9]);
    }

    #[test]
    fn a_last_meeting_goes_and_other_modes_stay() {
        let (mut s, b, at) = shared(4);
        let zero = s.m.i32(0);
        s.m.store(b, at[0], zero);
        barrier(&mut s, b, 9);
        let v = s.m.load(b, at[0]);
        barrier(&mut s, b, 9);
        let uav = s.root_uav_handle(0);
        store_word(&mut s, b, uav, v);
        assert_eq!(left(s, b), [9]);
        for mode in [1, 2, 4, 8, 10, 11, 13, 15] {
            let mut s = Shader::new(false);
            let b = s.entry;
            barrier(&mut s, b, mode);
            assert_eq!(left(s, b), [u64::from(mode)]);
        }
        // a mode the module does not know
        let mut s = Shader::new(false);
        let b = s.entry;
        let m = unknown(&mut s, b);
        s.op(b, "barrier", Attr::NoDuplicate, s.t.void, 80, &[m]);
        assert_eq!(left(s, b), [u64::MAX]);
    }

    #[test]
    fn a_barrier_that_does_not_wait_or_not_fence_group_memory_ends_no_way() {
        for (mode, stays) in [
            (1, true),
            (8, true),
            (2, true),
            (3, true),
            (9, false),
            (11, false),
        ] {
            let (mut s, b, at) = shared(1);
            let one = s.m.i32(1);
            s.m.store(b, at[0], one);
            barrier(&mut s, b, 9);
            barrier(&mut s, b, mode);
            s.m.load(b, at[0]);
            let left = left(s, b);
            assert_eq!(left.len(), if stays { 2 } else { 1 }, "{left:?}");
        }
    }

    #[test]
    fn a_meeting_orders_views_even_across_blocks() {
        for split in [false, true] {
            // read then write, write then read, write then write
            for (first, second) in [(false, true), (true, false), (true, true)] {
                let mut s = Shader::new(false);
                let entry = s.entry;
                let uav = s.root_uav_handle(0);
                let one = s.m.i32(1);
                let word = if first {
                    store_word(&mut s, entry, uav, one);
                    one
                } else {
                    view_read(&mut s, entry, uav)
                };
                let b = if split {
                    let next = s.m.new_block();
                    s.m.terminate(entry, Term::Br(next));
                    next
                } else {
                    entry
                };
                barrier(&mut s, b, 9);
                if second {
                    let sum = s.m.bin(b, Bin::Add, word, one);
                    store_word(&mut s, b, uav, sum);
                } else {
                    view_read(&mut s, b, uav);
                }
                assert_eq!(left(s, b), [9], "split={split} {first} {second}");
            }
        }
        // two reads need no order, and a view needs none with group memory
        let (mut s, b, at) = shared(1);
        let uav = s.root_uav_handle(0);
        let word = view_read(&mut s, b, uav);
        barrier(&mut s, b, 9);
        view_read(&mut s, b, uav);
        s.m.store(b, at[0], word);
        assert_eq!(left(s, b), []);
    }

    #[test]
    fn a_meeting_after_a_view_fence_orders_what_the_view_holds() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let uav = s.root_uav_handle(0);
        let (zero, one) = (s.m.i32(0), s.m.i32(1));
        store_word(&mut s, b, uav, zero);
        barrier(&mut s, b, 2);
        barrier(&mut s, b, 9);
        store_word(&mut s, b, uav, one);
        assert_eq!(left(s, b), [2, 9]);
    }

    #[test]
    fn a_meeting_orders_mesh_outputs() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let zero = s.m.i32(0);
        let col = s.m.i8(0);
        s.op(b, "emitIndices", Attr::NoUnwind, s.t.void, 169, &[zero; 4]);
        barrier(&mut s, b, 9);
        s.op(
            b,
            "storeVertexOutput.i32",
            Attr::NoUnwind,
            s.t.void,
            171,
            &[zero, zero, col, zero, zero],
        );
        assert_eq!(left(s, b), [9]);
    }

    #[test]
    fn only_reads_of_what_no_one_writes_need_no_order_with_a_view_write() {
        for fixed in [true, false] {
            let (mut s, b, at) = shared(2);
            let (zero, one) = (s.m.i32(0), s.m.i32(1));
            let srv = if fixed {
                s.root_srv_handle(SLOT_TABLES)
            } else {
                s.heap_handle(b, zero, false, false, (11, 0))
            };
            let uav = s.root_uav_handle(0);
            s.m.store(b, at[0], one);
            barrier(&mut s, b, 9);
            let x = s.m.load(b, at[0]);
            let word = view_read(&mut s, b, srv);
            barrier(&mut s, b, 9);
            let y = s.m.load(b, at[1]);
            let sum = s.m.bin(b, Bin::Add, x, y);
            let value = s.m.bin(b, Bin::Add, sum, word);
            store_word(&mut s, b, uav, value);
            assert_eq!(
                left(s, b),
                if fixed { vec![9] } else { vec![9, 9] },
                "fixed={fixed}"
            );
        }
    }

    #[test]
    fn meetings_of_mixed_modes_round_a_loop() {
        let (mut s, entry, at) = shared(4);
        let [header, latch, exit] = std::array::from_fn(|_| s.m.new_block());
        let (zero, one) = (s.m.i32(0), s.m.i32(1));
        let uav = s.root_uav_handle(0);
        let limit = unknown(&mut s, entry);
        s.m.store(entry, at[0], zero);
        barrier(&mut s, entry, 15);
        s.m.terminate(entry, Term::Br(header));

        let iter = s.m.phi(header, s.t.i32);
        barrier(&mut s, header, 11);
        let x = s.m.load(header, at[0]);
        barrier(&mut s, header, 11); // between reads, but it fences views
        let y = s.m.load(header, at[1]);
        barrier(&mut s, header, 9); // between reads
        let z = s.m.load(header, at[0]);
        barrier(&mut s, header, 13);
        let more = s.m.cmp(header, pred::IULT, iter, limit);
        s.m.terminate(header, Term::CondBr(more, latch, exit));

        let xy = s.m.bin(latch, Bin::Add, x, y);
        let sum = s.m.bin(latch, Bin::Add, xy, z);
        store_word(&mut s, latch, uav, sum);
        barrier(&mut s, latch, 4);
        s.m.store(latch, at[0], sum);
        barrier(&mut s, latch, 11);
        let a = s.m.load(latch, at[0]);
        barrier(&mut s, latch, 9); // between reads, and the next round begins with one
        let c = s.m.load(latch, at[1]);
        let sum = s.m.bin(latch, Bin::Add, a, c);
        store_word(&mut s, latch, uav, sum);
        let next = s.m.bin(latch, Bin::Add, iter, one);
        s.m.terminate(latch, Term::Br(header));
        s.m.set_phi(iter, vec![(zero, entry), (next, latch)]);

        let out = s.m.bin(exit, Bin::Add, x, y);
        store_word(&mut s, exit, uav, out);
        barrier(&mut s, exit, 11);
        barrier(&mut s, exit, 13);
        barrier(&mut s, exit, 9);
        s.m.terminate(exit, Term::Ret);

        s.m.optimise(ALL | IDLE_MEETS);
        assert_eq!(s.m.modes_in(entry), [15]);
        assert_eq!(s.m.modes_in(header), [11, 11, 13]);
        assert_eq!(s.m.modes_in(latch), [4, 11]);
        assert_eq!(s.m.modes_in(exit), [11, 13]);
    }

    /// A loop whose body is a write of a dword, a meeting, a read of it and, where `last`,
    /// another meeting: the last keeps the read from the next round's write.
    #[test]
    fn a_meeting_that_guards_a_dword_the_next_round_writes_stays() {
        for (again, stays) in [(true, 2), (false, 1)] {
            let (mut s, entry, at) = shared(2);
            let (body, exit) = (s.m.new_block(), s.m.new_block());
            let (zero, one) = (s.m.i32(0), s.m.i32(1));
            let limit = unknown(&mut s, entry);
            if !again {
                s.m.store(entry, at[0], one);
            }
            s.m.terminate(entry, Term::Br(body));
            let iter = s.m.phi(body, s.t.i32);
            if again {
                s.m.store(body, at[0], iter);
            }
            barrier(&mut s, body, 9);
            s.m.load(body, at[0]);
            barrier(&mut s, body, 9);
            let next = s.m.bin(body, Bin::Add, iter, one);
            let more = s.m.cmp(body, pred::IULT, next, limit);
            s.m.terminate(body, Term::CondBr(more, body, exit));
            s.m.set_phi(iter, vec![(zero, entry), (next, body)]);
            s.m.terminate(exit, Term::Ret);
            s.m.optimise(IDLE_MEETS);
            assert_eq!(s.m.modes().len(), stays, "written again: {again}");
        }
    }

    #[test]
    fn an_exchange_leaves_its_last_meeting_to_the_next_in_another_bank() {
        // three exchanges, each: write one's dword, meet, read both, meet
        for (banks, stays) in [(1, 5), (2, 3)] {
            let (mut s, b, _) = shared(8);
            let lds = s.lds();
            let wave = unknown(&mut s, b);
            let one = s.m.i32(1);
            let half = s.m.bin(b, Bin::And, wave, one);
            for n in 0..3u32 {
                let base = s.m.i32(n % banks * 4);
                let own = s.m.bin(b, Bin::Add, base, half);
                let p = s.m.element(b, lds, own);
                s.m.store(b, p, wave);
                barrier(&mut s, b, 9);
                for k in 0..2 {
                    let k = s.m.i32(n % banks * 4 + k);
                    let p = s.m.element(b, lds, k);
                    s.m.load(b, p);
                }
                barrier(&mut s, b, 9);
            }
            assert_eq!(left(s, b).len(), stays, "{banks} banks");
        }
    }

    /// The meeting between two accesses of group memory, by what they are.
    #[test]
    fn a_meeting_between_accesses_that_may_be_to_one_dword_stays() {
        type Access = fn(&mut Shader, usize, V);
        let load: Access = |s, b, p| _ = s.m.load(b, p);
        let store: Access = |s, b, p| {
            let one = s.m.i32(1);
            s.m.store(b, p, one);
        };
        // (a store narrower than a dword is an and with an or: `lower.rs`)
        let narrow: Access = |s, b, p| {
            let (mask, bits) = (s.m.i32(!0xFF), s.m.i32(7));
            s.m.atomic(b, Rmw::And, p, mask);
            s.m.atomic(b, Rmw::Or, p, bits);
        };
        let add: Access = |s, b, p| {
            let one = s.m.i32(1);
            s.m.atomic(b, Rmw::Add, p, one);
        };
        // which dword: a constant one, one below 4, any
        type Where = fn(&mut Shader, usize) -> V;
        let at = |k: u32| move |s: &mut Shader, _: usize| s.m.i32(k);
        let low: Where = |s, b| {
            let (x, three) = (unknown(s, b), s.m.i32(3));
            s.m.bin(b, Bin::And, x, three)
        };
        let any: Where = unknown;
        let wraps: Where = |s, b| {
            let (x, eight) = (unknown(s, b), s.m.i32(8));
            s.m.bin(b, Bin::Add, x, eight)
        };
        let run = |a: Access,
                   i: &dyn Fn(&mut Shader, usize) -> V,
                   c: Access,
                   j: &dyn Fn(&mut Shader, usize) -> V| {
            let (mut s, b, _) = shared(16);
            let lds = s.lds();
            let (i, j) = (i(&mut s, b), j(&mut s, b));
            let (p, q) = (s.m.element(b, lds, i), s.m.element(b, lds, j));
            a(&mut s, b, p);
            barrier(&mut s, b, 9);
            c(&mut s, b, q);
            left(s, b).len() == 1
        };
        for write in [store, narrow, add] {
            for other in [load, store, narrow, add] {
                assert!(run(write, &at(5), other, &at(5)));
                assert!(run(other, &at(5), write, &at(5)));
                assert!(!run(write, &at(5), other, &at(6)));
                assert!(!run(other, &at(5), write, &low));
                assert!(run(other, &at(3), write, &low));
                assert!(run(write, &any, other, &at(5)));
                assert!(run(other, &at(5), write, &any));
                assert!(run(write, &wraps, other, &low));
            }
        }
        assert!(!run(load, &any, load, &any));
    }

    #[test]
    fn a_conflict_on_one_way_of_a_branch_keeps_the_meeting_before_it() {
        for (writes, stays) in [(true, 2), (false, 1)] {
            let (mut s, entry, at) = shared(2);
            let [yes, no, join] = std::array::from_fn(|_| s.m.new_block());
            let one = s.m.i32(1);
            s.m.store(entry, at[0], one);
            barrier(&mut s, entry, 9);
            s.m.load(entry, at[0]);
            barrier(&mut s, entry, 9);
            let x = unknown(&mut s, entry);
            let c = s.m.cmp(entry, pred::EQ, x, one);
            s.m.terminate(entry, Term::CondBr(c, yes, no));
            // (the way through `yes` meets first, the one through `no` does not)
            barrier(&mut s, yes, 11);
            s.m.terminate(yes, Term::Br(join));
            s.m.terminate(no, Term::Br(join));
            if writes {
                s.m.store(join, at[0], x);
            }
            s.m.terminate(join, Term::Ret);
            s.m.optimise(IDLE_MEETS);
            assert_eq!(s.m.modes_in(entry).len(), stays, "a write after: {writes}");
            assert_eq!(s.m.modes_in(yes), [11]);
        }
    }

    /// Programs of random reads, atomics and barriers round a loop: where a run of the group
    /// orders every pair of accesses that conflict, it does so without the idle barriers.
    #[test]
    fn no_race_comes_of_a_meeting_left_out() {
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let mut below = move |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) % n
        };
        let (mut ordered, mut fewer) = (0, 0);
        for seed in 0..1500 {
            let (mut s, entry, at) = shared(4);
            let [body, exit] = std::array::from_fn(|_| s.m.new_block());
            let (zero, one, rounds) = (s.m.i32(0), s.m.i32(1), s.m.i32(3));
            let mut fill = |s: &mut Shader, b: usize| {
                for _ in 0..2 + below(6) {
                    let p = at[below(4) as usize];
                    match below(8) {
                        0..=2 => _ = s.m.load(b, p),
                        3 => _ = s.m.atomic(b, Rmw::Add, p, one),
                        4 => barrier(s, b, 11),
                        _ => barrier(s, b, 9),
                    }
                }
            };
            fill(&mut s, entry);
            s.m.terminate(entry, Term::Br(body));
            let iter = s.m.phi(body, s.t.i32);
            fill(&mut s, body);
            let next = s.m.bin(body, Bin::Add, iter, one);
            let more = s.m.cmp(body, pred::IULT, next, rounds);
            s.m.terminate(body, Term::CondBr(more, body, exit));
            s.m.set_phi(iter, vec![(zero, entry), (next, body)]);
            fill(&mut s, exit);
            s.m.terminate(exit, Term::Ret);
            let group = Group {
                threads: 4,
                wave: 2,
                seed,
            };
            let Ok(all) = s.m.run_group(group) else {
                continue;
            };
            ordered += 1;
            s.m.optimise(IDLE_MEETS);
            let less =
                s.m.run_group(group)
                    .unwrap_or_else(|e| panic!("program {seed}: {e}"));
            fewer += u32::from(less.meets < all.meets);
            // the next pass finds nothing more
            let once = s.m.modes();
            s.m.optimise(IDLE_MEETS);
            assert_eq!(s.m.modes(), once);
        }
        assert!(
            ordered > 100 && fewer > 50,
            "{ordered} programs, {fewer} with fewer barriers"
        );
    }
}
