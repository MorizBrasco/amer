//! A loop's emergency stop leaves the loop, not the program.
//!
//! A lane that has gone round a loop as often as is allowed ([`crate::emit::DEFAULT_LOOP_LIMIT`]) goes to a block that returns. To the card that is one
//! more way out of the loop, and it meets the others at the end of the program only, so the driver need not bring the lanes that left the loop in
//! different rounds together behind it. Where they go on to count as a wave or a group there (`WaveActiveMin`, quads, a group barrier), some are
//! missing. `CS_DepthProcessingHBO` gave whole tiles of 8 x 8 pixels a wrong nearest and farthest depth that way, always the same ones, and the
//! sun's shadows had black squares (RTX 4090, driver 621.47; no lane ever reached the limit). With the stop on one of the loop's own ways out the
//! lanes meet where these do.
//!
//! Only compute programs with something to meet for. The stop takes a way out of the outermost loop around it, so that a loop in a loop still ends
//! as soon; of an inner loop where the outer ones have none that fits.

use super::super::{Module, Op, Term, V, for_each_operand};
use super::{Graph, loops};

/// Calls for which the lanes of a wave or a group have to be together.
fn meets(name: &str) -> bool {
    let Some(op) = name.strip_prefix("dx.op.") else { return false };
    op.starts_with("barrier") || op.starts_with("quad") || (op.starts_with("wave") && !op.starts_with("waveGetLane"))
}

impl Module {
    /// `stop`: the block the stops go to. How many of them now leave their loop, and how many still leave the program.
    pub(crate) fn stops_leave_loops(&mut self, stop: usize) -> (usize, usize) {
        let calls = |i: u32| matches!(&self.insts[i as usize].op, Op::Call(f, _) if meets(&self.funcs[*f as usize].name));
        if !self.blocks.iter().flat_map(|b| &b.body).any(|&i| calls(i)) {
            return (0, 0);
        }
        let g = Graph::of(self);
        let from: Vec<usize> = g.order.iter().copied().filter(|&u| g.succ[u].contains(&stop)).collect();
        // (No change adds or takes away a loop: a stop only ever leaves one.)
        let mut around = loops(&g);
        around.reverse();
        let mut done = 0;
        let unmade = self.unmade();
        for &u in &from {
            let mut ways = Vec::new();
            for l in around.iter().filter(|l| l.body[u]) {
                let first = ways.len();
                for &b in g.order.iter().filter(|&&b| l.body[b]) {
                    for &t in g.succ[b].iter().filter(|&&t| !l.body[t] && t != stop) {
                        if !ways[first..].iter().any(|&(w, _)| w == t) {
                            ways.push((t, b));
                        }
                    }
                }
            }
            done += usize::from(ways.into_iter().any(|(way, beside)| self.stop_goes_to(u, stop, way, beside, unmade)));
        }
        (done, from.len() - done)
    }

    /// `u`'s branch to `stop` goes to `way` instead, where the values are those `beside`, a block of the loop that branches there, brings. `false`, and
    /// nothing is changed, where a value would be read that a lane from `u` has not made (`unmade`: how many are as it stands).
    fn stop_goes_to(&mut self, u: usize, stop: usize, way: usize, beside: usize, unmade: usize) -> bool {
        if successors_of(self, u).contains(&way) {
            return false;
        }
        let Some(old) = self.blocks[u].term else { return false };
        let to = |t: usize| if t == stop { way } else { t };
        self.blocks[u].term = Some(match old {
            Term::CondBr(c, a, b) => Term::CondBr(c, to(a), to(b)),
            Term::Br(t) => Term::Br(to(t)),
            Term::Ret => return false,
        });
        let phis = self.blocks[way].phis.clone();
        for &p in &phis {
            if let Op::Phi(from) = &mut self.insts[p as usize].op
                && let Some(&(v, _)) = from.iter().find(|(_, b)| *b == beside)
            {
                from.push((v, u));
            }
        }
        if self.unmade() <= unmade {
            return true;
        }
        self.blocks[u].term = Some(old);
        for &p in &phis {
            if let Op::Phi(from) = &mut self.insts[p as usize].op {
                from.retain(|(_, b)| *b != u);
            }
        }
        false
    }

    /// How many reads there are of a value that is not made on every way there.
    fn unmade(&self) -> usize {
        let g = Graph::of(self);
        let mut at = vec![(usize::MAX, 0); self.insts.len()];
        for &b in &g.order {
            for (n, &i) in self.blocks[b].phis.iter().chain(&self.blocks[b].body).enumerate() {
                at[i as usize] = (b, n);
            }
        }
        let there = |v: V, b: usize, n: usize| match v {
            V::Inst(i) => {
                let (d, k) = at[i as usize];
                d != usize::MAX && if d == b { k < n } else { g.dominates(d, b) }
            }
            _ => true,
        };
        let mut unmade = 0;
        for &b in &g.order {
            let phis = self.blocks[b].phis.len();
            for &p in &self.blocks[b].phis {
                if let Op::Phi(from) = &self.insts[p as usize].op {
                    unmade += from.iter().filter(|&&(v, q)| g.reached(q) && !there(v, q, usize::MAX)).count();
                }
            }
            for (n, &i) in self.blocks[b].body.iter().enumerate() {
                for_each_operand(&self.insts[i as usize].op, |v| unmade += usize::from(!there(v, b, phis + n)));
            }
            if let Some(Term::CondBr(c, ..)) = self.blocks[b].term {
                unmade += usize::from(!there(c, b, usize::MAX));
            }
        }
        unmade
    }
}

fn successors_of(m: &Module, b: usize) -> Vec<usize> {
    super::super::successors(m.blocks[b].term).to_vec()
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Op, Term, V, pred};
    use crate::emit::shader::Shader;

    /// `do { if (n > 7 && n + 7 < limit) break; } while (++n < limit); stop:` in a compute program of 64 lanes, inside another such loop if `inner`. Behind the loop is
    /// a group barrier if `meets`, and what the way out brings is stored; if `late`, a value made only by the lanes that take that way. Gives the
    /// program with the block of the stops, that of the latch and the one behind the loops.
    fn program(meets: bool, late: bool, inner: bool) -> (Shader, usize, usize, usize) {
        let mut s = Shader::new(false);
        s.threads = Some([8, 8, 1]);
        let (i32t, out, e) = (s.t.i32, s.root_uav_handle(0), s.entry);
        let (zero, one, seven, limit, four) = (s.m.i32(0), s.m.i32(1), s.m.i32(7), s.m.i32(4096), s.m.i32(4));
        let [head, leave, latch, end, stop] = [(); 5].map(|()| s.m.new_block());
        let n = s.m.phi(head, i32t);
        let far = s.m.cmp(head, pred::SGT, n, seven);
        s.m.terminate(head, Term::CondBr(far, leave, latch));
        let found = s.m.bin(leave, Bin::Add, n, seven);
        let enough = s.m.cmp(leave, pred::SLT, found, limit);
        s.m.terminate(leave, Term::CondBr(enough, end, latch));
        let next = s.m.bin(latch, Bin::Add, n, one);
        let on = s.m.cmp(latch, pred::SLT, next, limit);
        s.m.terminate(latch, Term::CondBr(on, head, stop));
        s.m.terminate(stop, Term::Ret);
        let brought = s.m.phi(end, i32t);
        s.m.set_phi(brought, vec![(if late { found } else { n }, leave)]);
        let mut last = end;
        let mut before = e;
        if inner {
            let [around, again] = [(); 2].map(|()| s.m.new_block());
            last = s.m.new_block();
            s.m.terminate(e, Term::Br(around));
            s.m.terminate(end, Term::Br(again));
            let more = s.m.cmp(again, pred::SLT, brought, limit);
            s.m.terminate(again, Term::CondBr(more, around, last));
            before = around;
        }
        s.m.set_phi(n, vec![(zero, before), (next, latch)]);
        s.m.terminate(before, Term::Br(head));
        if meets {
            let mode = s.m.i32(9);
            s.op(last, "barrier", Attr::NoDuplicate, s.t.void, 80, &[mode]);
        }
        let (undef, mask) = (s.m.undef(i32t), s.m.i8(1));
        s.op(last, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[out, zero, undef, brought, undef, undef, undef, mask, four]);
        s.m.terminate(last, Term::Ret);
        (s, stop, latch, last)
    }

    fn incoming(s: &Shader, block: usize) -> Vec<(V, usize)> {
        let Op::Phi(from) = &s.m.insts[s.m.blocks[block].phis[0] as usize].op else { panic!() };
        from.clone()
    }

    #[test]
    fn a_stop_takes_the_loops_own_way_out() {
        let (mut s, stop, latch, _) = program(true, false, false);
        assert_eq!(s.m.stops_leave_loops(stop), (1, 0));
        let Some(Term::CondBr(_, head, out)) = s.m.term(latch) else { panic!() };
        assert!(head != stop && out != stop);
        let from = incoming(&s, out);
        assert_eq!(from.len(), 2);
        assert_eq!(from[1], (from[0].0, latch), "the number the other way brings");
        // Nothing is left for a second time.
        assert_eq!(s.m.stops_leave_loops(stop), (0, 0));
    }

    #[test]
    fn a_program_whose_lanes_need_not_meet_stays() {
        let (mut s, stop, latch, _) = program(false, false, false);
        assert_eq!(s.m.stops_leave_loops(stop), (0, 0));
        assert!(matches!(s.m.term(latch), Some(Term::CondBr(_, _, out)) if out == stop));
    }

    #[test]
    fn a_stop_stays_where_its_lanes_lack_a_value() {
        let (mut s, stop, latch, end) = program(true, true, false);
        assert_eq!(s.m.stops_leave_loops(stop), (0, 1));
        assert!(matches!(s.m.term(latch), Some(Term::CondBr(_, _, out)) if out == stop));
        assert!(incoming(&s, end).iter().all(|&(_, b)| b != latch), "the way out brings what it did");
    }

    #[test]
    fn the_changed_program_is_valid() {
        for inner in [false, true] {
            let (mut s, stop, latch, _) = program(true, false, inner);
            assert_eq!(s.m.stops_leave_loops(stop), (1, 0), "{inner}");
            assert!(!matches!(s.m.term(latch), Some(Term::CondBr(_, _, out)) if out == stop), "{inner}");
            let mut made = s.finish();
            match crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref()) {
                Ok(mut v) => v.validate(&mut made).expect("valid"),
                Err(e) if std::env::var_os("LARP_DXIL").is_some() => panic!("LARP_DXIL: {e}"),
                Err(_) => {}
            }
        }
    }
}
