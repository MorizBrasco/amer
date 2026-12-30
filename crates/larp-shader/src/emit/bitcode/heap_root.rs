//! The stage's lists of words read at a root address (`LARP_HEAP_AT_ROOT=words`).
//!
//! Ported to Hustler from larp's `LARP_HEAP_AT_ROOT` (our own, 12-11), in the one mode larp's street
//! measurements kept. A word of a table's list says where the bytes of a constant or buffer view lie.
//! The stage's lists of words are a raw view of a scratch chunk (`t<SLOT_TABLES>`): read through it,
//! every lane's read goes through the descriptor and the texture unit, as a buffer view's reads do on
//! NVIDIA. Read at a root address (`t<SLOT_WORDS>`), the same bytes come by the unit's own memory path,
//! once a wave where the address is the wave's. Measured on an RTX 5070 in a program of its own (a
//! pass over 1280x720 that reads 12 rows of constants and 1 to 4 textures), the root address took
//! 15.9 to 24.9 us where the view took 25.1 to 35.6.
//!
//! Where the program names the entry (its place is the table's user-data dword and constants), the
//! load takes the lists at a root address as it is: the host lays the entry out whatever the title
//! bound. An entry the program computes may lie anywhere, and keeps the view, which ends where the
//! lists' memory does.
//!
//! larp also read the title's graphics heap itself at a root address (`LARP_HEAP_AT_ROOT=1`): in the
//! title's street its compute passes took 40 to 64% less time and its long drawing programs longer;
//! within compute, the programs that gained were tiny ones (one to 64 threads, two or three reads)
//! whose only change was the word read, while long ones with many heap reads, their branches and
//! texture reads lost. So Hustler takes the words alone, in compute programs (`super::super::lower`).

use super::super::shader::{ROOT_CBV_SPACE, SLOT_TABLES, USER_DATA_SPACE};
use super::{Bin, Const, Module, Op, V};

impl Module {
    fn call_of(&self, v: V, f: u32) -> Option<&[V]> {
        let V::Inst(i) = v else { return None };
        match &self.insts[i as usize].op {
            Op::Call(g, args) if *g == f => Some(args),
            _ => None,
        }
    }

    /// Whether handle `h` is the buffer bound at `register` of `space` as a view of class `class`
    /// (0: read, 2: constants).
    fn bound_at(&self, h: V, space: u32, register: u32, class: i64) -> bool {
        let made = self
            .func_ids
            .get("dx.op.annotateHandle")
            .and_then(|&f| self.call_of(h, f))
            .and_then(|annotated| self.call_of(*annotated.get(1)?, *self.func_ids.get("dx.op.createHandleFromBinding")?));
        let Some(&V::Const(bind)) = made.and_then(|made| made.get(1)) else { return false };
        let Const::Aggregate(fields) = &self.consts[bind as usize].1 else { return false };
        let field = |n: usize| fields.get(n).and_then(|&c| self.int_value(V::Const(c)));
        (field(0), field(2), field(3)) == (Some(i64::from(register)), Some(i64::from(space)), Some(class))
    }

    /// How many values of the stage's user data `v` is made of with constants alone (sums, shifts by
    /// a constant, masks, the clamp of a raw load's offset). `None`: of anything else too.
    fn user_values(&self, v: V, depth: u32) -> Option<u32> {
        if self.int_value(v).is_some() {
            return Some(0);
        }
        let V::Inst(i) = v else { return None };
        if depth == 0 {
            return None;
        }
        match &self.insts[i as usize].op {
            &Op::Bin(Bin::Add | Bin::Or, a, b) => Some(self.user_values(a, depth - 1)? + self.user_values(b, depth - 1)?),
            &Op::Bin(Bin::Shl | Bin::LShr | Bin::And, a, b) => {
                self.int_value(b)?;
                self.user_values(a, depth - 1)
            }
            &Op::Extract(load, _) => {
                let args = self.call_of(load, *self.func_ids.get("dx.op.cbufferLoadLegacy.i32")?)?;
                self.bound_at(*args.get(1)?, USER_DATA_SPACE, 0, 2).then_some(1)
            }
            Op::Call(f, args) if self.func_ids.get("dx.op.binary.i32") == Some(f) => {
                let &[code, a, b] = &args[..] else { return None };
                // (`UMin`, opcode 40)
                (self.int_value(code) == Some(40) && self.int_value(b).is_some()).then(|| self.user_values(a, depth - 1))?
            }
            _ => None,
        }
    }

    /// The loads of the stage's lists (`t<SLOT_TABLES>`) at an entry the program names: their
    /// place is the table's user-data dword, which the host sets, and constants.
    fn word_loads(&self) -> Vec<u32> {
        let Some(&load) = self.func_ids.get("dx.op.rawBufferLoad.i32") else { return Vec::new() };
        let mut found = Vec::new();
        for b in &self.blocks {
            for &i in &b.body {
                if let Op::Call(f, args) = &self.insts[i as usize].op
                    && *f == load
                    && let (Some(&h), Some(&at)) = (args.get(1), args.get(2))
                    && self.bound_at(h, ROOT_CBV_SPACE, u32::from(SLOT_TABLES), 0)
                    && self.user_values(at, 12) == Some(1)
                {
                    found.push(i);
                }
            }
        }
        found
    }

    /// The last `n` instructions of `block` to its front: handles made late that all of it may use.
    pub(crate) fn last_to_front(&mut self, block: usize, n: usize) {
        self.blocks[block].body.rotate_right(n);
    }
}

/// Whether [`words_at_root`] has anything to do.
pub(crate) fn words_wanted(m: &Module) -> bool {
    !m.word_loads().is_empty()
}

/// The loads of a list's words at entries the program names read `root` instead, a raw buffer at a root
/// address over the same bytes (the module's comment). `root` is made ahead of every read. How many.
pub(crate) fn words_at_root(m: &mut Module, root: V) -> usize {
    let loads = m.word_loads();
    for &i in &loads {
        if let Op::Call(_, args) = &mut m.insts[i as usize].op {
            args[1] = root;
        }
    }
    loads.len()
}

#[cfg(test)]
mod tests {
    use super::super::{Bin, Op, Term, V};
    use super::words_at_root;
    use crate::emit::shader::{SLOT_TABLES, SLOT_WORDS, Shader};

    /// A compute program that reads two words of the stage's lists: one at the entry its table's
    /// user-data dword names (which goes to the root address), one at an entry it computes from two
    /// dwords (which keeps the view). Their sum is stored, so neither is dead.
    fn program() -> Shader {
        let mut s = Shader::new(false);
        s.threads = Some([8, 8, 1]);
        s.user_data = 2;
        let (user, tables, out) = (s.user_data_handle(), s.root_srv_handle(SLOT_TABLES), s.root_uav_handle(0));
        let (e, zero, four) = (s.entry, s.m.i32(0), s.m.i32(4));
        let row = s.op(e, "cbufferLoadLegacy.i32", super::super::Attr::ReadOnly, s.t.cbuf_ret, 59, &[user, zero]);
        let (a, b) = (s.m.extract(e, row, 0), s.m.extract(e, row, 1));
        let named = s.raw_buffer_load_i32(e, tables, a, 1, 4, true);
        let named = s.m.extract(e, named, 0);
        let at = s.m.bin(e, Bin::Add, a, b);
        let computed = s.raw_buffer_load_i32(e, tables, at, 1, 4, true);
        let computed = s.m.extract(e, computed, 0);
        let sum = s.m.bin(e, Bin::Add, named, computed);
        let (undef, mask) = (s.m.undef(s.t.i32), s.m.i8(1));
        s.op(e, "rawBufferStore.i32", super::super::Attr::NoUnwind, s.t.void, 140, &[out, zero, undef, sum, undef, undef, undef, mask, four]);
        s.m.terminate(e, Term::Ret);
        s
    }

    fn through(s: &Shader, h: V) -> usize {
        s.m.blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter(|&&i| matches!(&s.m.insts[i as usize].op, Op::Call(_, args) if args.get(1) == Some(&h) && args.len() == 6))
            .count()
    }

    #[test]
    fn only_a_word_the_program_names_is_read_at_the_root() {
        let mut s = program();
        let tables = s.root_srv_handle(SLOT_TABLES);
        let root = s.root_srv_handle(SLOT_WORDS);
        assert_eq!(words_at_root(&mut s.m, root), 1);
        assert_eq!((through(&s, root), through(&s, tables)), (1, 1));
    }

    #[test]
    fn the_finished_program_is_valid_with_and_without_the_root() {
        let make = |on: bool| {
            let mut s = program();
            s.words_at_root = on;
            s.finish()
        };
        let (off, on) = (make(false), make(true));
        assert_ne!(off, on);
        #[cfg(windows)]
        if let Some(path) = crate::emit::validator::Validator::default_path() {
            let mut v = crate::emit::validator::Validator::load(Some(&path)).expect("load DXIL validator");
            for mut dxil in [off, on] {
                v.validate(&mut dxil).expect("validate a program that reads its lists of words");
            }
        }
    }
}
