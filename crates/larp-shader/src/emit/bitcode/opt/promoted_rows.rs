// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) VODKA / Tequila / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Keeps the rows of promoted constant buffers from NVIDIA's compiler
//! ([`crate::emit::shader::USER_ZERO`]). Adapted from VODKA v0.9.0 (b66448fd9, #3894)
//! via Tequila, GPL-3.0-or-later. Its lowering adds the zero; here the finished module
//! gets it, because the passes share, join and place constant reads by the rows the
//! code names.

use super::*;
use crate::emit::shader::PROMOTED_CBV_BASE;

impl Module {
    /// The row that instruction `i` reads of a promoted constant buffer.
    fn promoted_row(&self, i: u32) -> Option<V> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        let &[_, handle, row] = args.as_slice() else {
            return None;
        };
        if !self.funcs[*f as usize].name.starts_with("dx.op.cbufferLoadLegacy.") {
            return None;
        }
        let (reg, space, class) = self.singleton_binding(handle)?;
        (class == 2 && space == u64::from(ROOT_CBV_SPACE) && reg >= u64::from(PROMOTED_CBV_BASE)).then_some(row)
    }

    /// Whether the code reads a promoted constant buffer.
    pub(crate) fn reads_promoted_rows(&self) -> bool {
        self.blocks.iter().flat_map(|b| &b.body).any(|&i| self.promoted_row(i).is_some())
    }

    /// The instructions in `block`, without its phis and its terminator.
    pub(crate) fn body_len(&self, block: usize) -> usize {
        self.blocks[block].body.len()
    }

    /// Moves what the entry block holds behind its first `before` instructions to its start, and
    /// adds `zero`, which is made there, to the row of every read of a promoted constant buffer.
    /// (The lowering promotes only buffers read at fixed rows. A computed one would need the zero
    /// too: the driver may unroll the loop that counts it.)
    pub(crate) fn hide_promoted_rows(&mut self, entry: usize, before: usize, zero: V) {
        self.blocks[entry].body.rotate_left(before);
        for b in 0..self.blocks.len() {
            let old = std::mem::take(&mut self.blocks[b].body);
            let mut body = Vec::with_capacity(old.len());
            for i in old {
                if let Some(row) = self.promoted_row(i) {
                    let sum = self.insts.len() as u32;
                    let ty = self.type_of(row);
                    self.insts.push(Inst { ty, op: Op::Bin(Bin::Add, row, zero) });
                    body.push(sum);
                    if let Op::Call(_, args) = &mut self.insts[i as usize].op {
                        args[2] = V::Inst(sum);
                    }
                }
                body.push(i);
            }
            self.blocks[b].body = body;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::container::SigElement;
    use crate::emit::shader::Shader;
    use crate::emit::validator::Validator;

    const LOAD: &str = "dx.op.cbufferLoadLegacy.i32";

    /// A pixel program that reads its user data, a root constant buffer of the title's and a
    /// promoted one, this also behind a branch and at a computed row: the reads and their rows.
    fn program() -> (Shader, Vec<(V, V)>) {
        let mut s = Shader::new(true);
        s.outputs.push(SigElement {
            name: "SV_Target".into(),
            index: 0,
            kind: 16,
            comp: 5,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 1,
            usage: 1,
            half: false,
        });
        let (entry, side, out) = (s.entry, s.m.new_block(), s.m.new_block());
        let user = s.user_data_handle();
        s.user_data = 6;
        let (own, promoted) = (s.root_cbv_handle(3), s.root_cbv_handle(PROMOTED_CBV_BASE + 1));
        let mut reads = Vec::new();
        let mut read = |s: &mut Shader, block: usize, h: V, row: V| {
            let r = s.op(block, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[h, row]);
            reads.push((r, row));
            s.m.extract(block, r, 1)
        };
        let (zero, one, two) = (s.m.i32(0), s.m.i32(1), s.m.i32(2));
        let computed = read(&mut s, entry, user, one);
        let a = read(&mut s, entry, own, two);
        let b = read(&mut s, entry, promoted, two);
        let sum = s.m.bin(entry, Bin::Add, a, b);
        let taken = s.m.cmp(entry, pred::EQ, sum, computed);
        s.m.terminate(entry, Term::CondBr(taken, side, out));
        let c = read(&mut s, side, promoted, one);
        let d = read(&mut s, side, promoted, computed);
        let more = s.m.bin(side, Bin::Add, c, d);
        s.m.terminate(side, Term::Br(out));
        let value = s.m.phi(out, s.t.i32);
        s.m.set_phi(value, vec![(sum, entry), (more, side)]);
        let col = s.m.i8(0);
        s.op(out, "storeOutput.i32", Attr::NoUnwind, s.t.void, 5, &[zero, zero, col, value]);
        s.m.terminate(out, Term::Ret);
        (s, reads)
    }

    #[test]
    fn only_the_rows_of_promoted_buffers_take_the_zero() {
        let (mut s, reads) = program();
        let (entry, before) = (s.entry, s.m.body_len(s.entry));
        let first = s.m.blocks[entry].body[0];
        s.hide_promoted_rows(5);
        let m = &s.m;
        let row = |read: V| m.call_args(read, LOAD).expect("a read")[2];

        // First of all the zero: dword 5 of the user data, its row named.
        let body = &m.blocks[entry].body;
        let made = body.iter().position(|&i| i == first).unwrap();
        let zero = V::Inst(body[made - 1]);
        let Op::Extract(load, 1) = m.insts[body[made - 1] as usize].op else { panic!("the zero") };
        assert_eq!(m.int_k(row(load)).map(|(_, k)| k), Some(1));
        let user = m.call_args(load, LOAD).unwrap()[1];
        assert_eq!(m.singleton_binding(user), Some((0, u64::from(USER_DATA_SPACE), 2)));
        assert_eq!(body.len(), made + before + 1, "one sum for the entry block's one promoted read");

        for (n, &(read, was)) in reads.iter().enumerate() {
            if n < 2 {
                assert_eq!(row(read), was, "read {n}");
                continue;
            }
            let (V::Inst(read), V::Inst(sum)) = (read, row(read)) else { panic!("read {n} names its row") };
            assert!(matches!(m.insts[sum as usize].op, Op::Bin(Bin::Add, r, z) if (r, z) == (was, zero)), "read {n}");
            assert!(m.blocks.iter().any(|b| b.body.windows(2).any(|w| w == [sum, read])), "read {n}");
        }
    }

    #[test]
    fn finish_hides_the_rows_after_the_passes_and_only_when_asked() {
        let finish = |zero| {
            let (mut s, _) = program();
            s.row_zero = zero;
            let mut dxil = s.finish();
            if let Some(path) = Validator::default_path() {
                Validator::load(Some(&path)).unwrap().validate(&mut dxil).expect("a valid program");
            }
            dxil
        };
        let plain = finish(None);
        let zeroed = finish(Some(5));
        // One handle and one load more, and a sum for each of the three reads.
        assert!(zeroed.len() > plain.len());
        assert_eq!(zeroed, finish(Some(5)));

        // Without a promoted read nothing is added, not even the zero.
        let own = |zero| {
            let mut s = Shader::new(true);
            s.user_data = 6;
            let (entry, row) = (s.entry, s.m.i32(4));
            let h = s.root_cbv_handle(PROMOTED_CBV_BASE - 1);
            let r = s.op(entry, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[h, row]);
            let x = s.m.extract(entry, r, 0);
            let gone = s.m.cmp(entry, pred::EQ, x, row);
            s.op(entry, "discard", Attr::NoUnwind, s.t.void, 82, &[gone]);
            s.m.terminate(entry, Term::Ret);
            s.row_zero = zero;
            assert!(!s.m.reads_promoted_rows());
            s.finish()
        };
        assert_eq!(own(Some(5)), own(None));
    }
}
