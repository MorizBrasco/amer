//! The atlas of the ray-traced local shadows' masks in the layer's layout (`by_hash::SHADOW_ATLAS_LAYOUT`).
//!
//! The title keeps a byte there as `class << 6 | value`: the value `round(63 sqrt(visibility))`, the class 0 to 3. The tiled
//! lighting reads the same byte as a plain visibility, byte / 255, so a pixel wholly in shadow (class 3, value 0) is lit at
//! 192/255. The layer's layout is `value << 2 | class`. `by_hash::code` gives it to two of the nine programs that write or read
//! the atlas; here are the other seven, by the instructions the layout is made of (after `prior-base`'s `shadow_atlas_read_kind`
//! and `shadow_atlas_write_match`). A program of the list without them is refused: half a layout is worse than none.

use std::collections::HashMap;

use super::{Bin, Fields, Inst, Operand, Program, Reg, Shader, V, Value, Why};

/// What an instruction does with a byte of the atlas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    /// `v_lshl_or_b32 byte, class, 6, value` makes it.
    Byte,
    /// `v_and_b32 value, 63, byte` reads the value ...
    Value,
    /// ... and `v_bfe_u32 class, byte, 6, 2` the class, one right after the other.
    Class,
}

/// These instructions by their block and place there.
pub(super) type Parts = HashMap<(usize, usize), Part>;

/// Finds them in a program of the list. The byte's value has to come from `v_cvt_u32_f32(v_fma_f32(63.0, _, 0.5))`, so no other
/// shift by six is taken for one.
pub(super) fn find(p: &Program) -> Result<Parts, Why> {
    let made: HashMap<Value, &Inst> =
        p.blocks.iter().flat_map(|b| &b.insts).flat_map(|i| i.writes.iter().map(move |w| (w.1, i))).collect();
    let mut parts = Parts::new();
    for (b, block) in p.blocks.iter().enumerate() {
        for (i, inst) in block.insts.iter().enumerate() {
            if let Some([_, shift, value]) = sources(inst, "v_lshl_or_b32")
                && constant(shift) == Some(6)
                && register(inst, value).is_some_and(|v| of_visibility(&made, v))
            {
                parts.insert((b, i), Part::Byte);
            }
            let Some(next) = block.insts.get(i + 1) else { continue };
            if let (Some([mask, byte]), Some([from, at, bits])) = (sources(inst, "v_and_b32"), sources(next, "v_bfe_u32"))
                && (constant(mask), constant(at), constant(bits)) == (Some(63), Some(6), Some(2))
                && register(inst, byte).is_some()
                && register(inst, byte) == register(next, from)
            {
                parts.insert((b, i), Part::Value);
                parts.insert((b, i + 1), Part::Class);
            }
        }
    }
    if [Part::Byte, Part::Value].iter().all(|part| parts.values().any(|x| x == part)) {
        Ok(parts)
    } else {
        Err("a program of the local shadows' atlas without its layout")
    }
}

/// `value << 2 | class`; the title's `class` is at most 3.
pub(super) fn byte(s: &mut Shader, c: usize, class: V, value: V) -> V {
    let class = self::class(s, c, class);
    let two = s.m.i32(2);
    let value = s.m.bin(c, Bin::Shl, value, two);
    s.m.bin(c, Bin::Or, value, class)
}

pub(super) fn value(s: &mut Shader, c: usize, byte: V) -> V {
    let (two, most) = (s.m.i32(2), s.m.i32(63));
    let value = s.m.bin(c, Bin::LShr, byte, two);
    s.m.bin(c, Bin::And, value, most)
}

pub(super) fn class(s: &mut Shader, c: usize, byte: V) -> V {
    let most = s.m.i32(3);
    s.m.bin(c, Bin::And, byte, most)
}

/// The sources of a plain vector instruction of this name.
fn sources<'a, const N: usize>(inst: &'a Inst, name: &str) -> Option<&'a [Operand; N]> {
    let Fields::Valu(v) = &inst.fields else { return None };
    let plain = v.dpp.is_none() && v.sdwa.is_none() && v.abs == 0 && v.neg == 0 && !v.clamp && v.omod == 0;
    if inst.name() == name && plain { v.src.as_slice().try_into().ok() } else { None }
}

fn constant(o: &Operand) -> Option<u32> {
    match *o {
        Operand::Const(k) => crate::resource::inline(k),
        Operand::Literal(bits) => Some(bits),
        _ => None,
    }
}

fn register(inst: &Inst, o: &Operand) -> Option<Value> {
    match *o {
        Operand::Vector { reg, .. } => inst.read(Reg::V(reg)),
        _ => None,
    }
}

fn of_visibility(made: &HashMap<Value, &Inst>, value: Value) -> bool {
    let from = || {
        let whole = made.get(&value)?;
        let [x] = sources(whole, "v_cvt_u32_f32")?;
        let scaled = made.get(&register(whole, x)?)?;
        let [a, b, half] = sources(scaled, "v_fma_f32")?;
        let most = Some(63.0f32.to_bits());
        Some((constant(a) == most || constant(b) == most) && constant(half) == Some(0.5f32.to_bits()))
    };
    from().unwrap_or(false)
}
