//! The columns of the water's volume of light, by the edges of a group's part of the picture (`by_hash::WATER_COLUMNS`).
//!
//! The program is started once for every 8 x 8 pixels and stores one column of a volume that has fewer columns than there are such
//! groups, or more: the one at `count * place`. At the console's sizes every column gets its own group. At others two groups fall into
//! one column, or none does, and what that one holds is left from before. Here a group stores all columns from its first edge up to, and
//! without, its last one. The next group's first edge is the same sum, so no column is left out and none is written twice.
//! After `prior-base`'s `submerged_volume_columns`.

use super::{Attr, Bin, Cast, Fields, Operand, Program, Reg, Shader, Term, V, Value, pred};

/// The first column and the one after the last, across and down.
pub(super) type Bounds = [[V; 2]; 2];

/// What the program knows of the sizes: how much of the picture one pixel is, across and down (the 8 bytes at 0x28 of its constants, read
/// before anything branches), and how many columns there are each way, which is what the store's place `at` was multiplied by.
pub(super) fn find(p: &Program, at: (Value, Value)) -> Option<([Value; 2], [Value; 2])> {
    let pixel = p.blocks.first()?.insts.iter().find_map(|i| match &i.fields {
        Fields::Smem { data: Some(Operand::Scalar { code, .. }), offset: 0x28, soffset: Operand::Scalar { code: super::NULL, .. }, .. }
            if i.name() == "s_buffer_load_dwordx2" =>
        {
            Some([i.write(Reg::S(*code))?, i.write(Reg::S(*code + 1))?])
        }
        _ => None,
    })?;
    let made = |v: Value| p.blocks.iter().flat_map(|b| &b.insts).find(|i| i.writes.iter().any(|w| w.1 == v));
    let count = |v: Value| {
        let whole = made(v).filter(|i| i.name() == "v_cvt_u32_f32")?;
        let Fields::Valu(of) = &whole.fields else { return None };
        let Some(&Operand::Vector { reg, .. }) = of.src.first() else { return None };
        let product = made(whole.read(Reg::V(reg))?).filter(|i| matches!(i.name(), "v_mul_f32" | "v_mul_legacy_f32"))?;
        let Fields::Valu(of) = &product.fields else { return None };
        of.src.iter().find_map(|o| match *o {
            Operand::Scalar { code, .. } if code != super::NULL => product.read(Reg::S(code)),
            _ => None,
        })
    };
    Some((pixel, [count(at.0)?, count(at.1)?]))
}

/// The first column of group `group`: `floor(saturate(group * 8 * pixel) * count + 0.5)`. Exact operations, so that a group's last edge and the
/// next one's first come out alike.
pub(super) fn edge(s: &mut Shader, c: usize, group: V, pixel: V, count: V) -> V {
    let (f32t, i32t) = (s.t.f32, s.t.i32);
    let (eight, half) = (s.m.f32(8.0f32.to_bits()), s.m.f32(0.5f32.to_bits()));
    let group = s.m.cast(c, Cast::UiToFp, group, f32t);
    let width = s.m.bin(c, Bin::ExactMul, pixel, eight);
    let place = s.m.bin(c, Bin::ExactMul, group, width);
    let place = s.op(c, "unary.f32", Attr::ReadNone, f32t, 7, &[place]);
    let column = s.m.bin(c, Bin::ExactMul, place, count);
    let column = s.m.bin(c, Bin::ExactAdd, column, half);
    let column = s.op(c, "unary.f32", Attr::ReadNone, f32t, 27, &[column]);
    s.m.cast(c, Cast::FpToUi, column, i32t)
}

/// Two loops, one in the other, whose inside is still to be written.
pub(super) struct Around {
    /// Where the inside goes: one block, which has to stay the last one of it.
    pub inside: usize,
    rows: usize,
    after: usize,
    from: usize,
    bounds: Bounds,
    x: V,
    y: V,
}

/// Starts them in block `c`: the place across and down that the inside is run for.
pub(super) fn begin(s: &mut Shader, c: usize, bounds: Bounds) -> (Around, V, V) {
    let i32t = s.t.i32;
    let [across, down] = bounds.map(|[first, end]| s.m.cmp(c, pred::IULT, first, end));
    let any = s.m.bin(c, Bin::And, across, down);
    let [rows, inside, after] = [(); 3].map(|()| s.m.new_block());
    s.m.terminate(c, Term::CondBr(any, rows, after));
    let y = s.m.phi(rows, i32t);
    s.m.terminate(rows, Term::Br(inside));
    let x = s.m.phi(inside, i32t);
    (Around { inside, rows, after, from: c, bounds, x, y }, x, y)
}

impl Around {
    /// Ends them and gives the block that follows.
    pub(super) fn end(self, s: &mut Shader) -> usize {
        let Self { inside, rows, after, from, bounds: [across, down], x, y } = self;
        let (one, row_end) = (s.m.i32(1), s.m.new_block());
        let mut step = |at: usize, place: V, end: V, again: usize, out: usize| {
            let next = s.m.bin(at, Bin::Add, place, one);
            let more = s.m.cmp(at, pred::IULT, next, end);
            s.m.terminate(at, Term::CondBr(more, again, out));
            next
        };
        let next_x = step(inside, x, across[1], inside, row_end);
        let next_y = step(row_end, y, down[1], rows, after);
        s.m.set_phi(x, vec![(across[0], rows), (next_x, inside)]);
        s.m.set_phi(y, vec![(down[0], from), (next_y, row_end)]);
        after
    }
}
