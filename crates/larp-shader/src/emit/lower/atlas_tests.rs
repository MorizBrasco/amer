//! The layout of the local shadows' atlas: which instructions are taken for it, and what comes of them.

use super::atlas::{Part, byte, class, find, value};
use super::int_image_load_tests::{dxil_records, emit_program, image_program, vop1, vop2, vop3};
use super::{Bin, Shader, Term, V};
use crate::emit::by_hash::{Lowering, enter_lowering};
use crate::ir;

const fn int(n: u16) -> u16 {
    128 + n
}
const fn v(n: u16) -> u16 {
    256 + n
}

/// Makes a byte from visibility `v1` and class `v2`, or with `scale` for 63.0 and `shift` for 6 something that is none.
fn made(scale: f32, shift: u16) -> Vec<u32> {
    let mut w = vec![vop2(0x13, 2, 2, int(3))]; // v_min_u32 v2, 3, v2
    w.extend(vop3(0x14b, 1, 255, v(1), 240)); // v_fma_f32 v1, scale, v1, 0.5
    w.push(scale.to_bits());
    w.push(vop1(0x07, 1, v(1))); // v_cvt_u32_f32 v1, v1
    w.extend(vop3(0x36f, 1, v(2), int(shift), v(1))); // v_lshl_or_b32 v1, v2, shift, v1
    w
}

/// Reads the byte in `v3`, the class from bit `at` on.
fn read(at: u16) -> Vec<u32> {
    let mut w = vec![vop2(0x1b, 5, 3, int(63))]; // v_and_b32 v5, 63, v3
    w.extend(vop3(0x148, 6, v(3), int(at), int(2))); // v_bfe_u32 v6, v3, at, 2
    w
}

/// All results into the one that is stored.
fn all() -> Vec<u32> {
    vec![vop2(0x25, 0, 1, v(5)), vop2(0x25, 0, 0, v(6))]
}

fn program(parts: &[Vec<u32>]) -> (crate::native::NativeProgram, ir::Program) {
    let n = image_program(&parts.concat());
    let p = ir::build(&n.code, n.wave64, n.vgprs).expect("ir::build");
    (n, p)
}

#[test]
fn the_instructions_of_the_layout_are_found_and_no_others() {
    let (_, p) = program(&[made(63.0, 6), read(6), all()]);
    let found = find(&p).expect("the layout");
    let mut names: Vec<(&str, Part)> = found.iter().map(|(&(b, i), &part)| (p.blocks[b].insts[i].name(), part)).collect();
    names.sort_by_key(|e| e.0);
    assert_eq!(names, [("v_and_b32", Part::Value), ("v_bfe_u32", Part::Class), ("v_lshl_or_b32", Part::Byte)]);
    // Another scale, another shift, another field, or one half of it alone: such a program is refused.
    for parts in [[made(31.0, 6), read(6), all()], [made(63.0, 5), read(6), all()], [made(63.0, 6), read(5), all()]] {
        assert!(find(&program(&parts).1).is_err());
    }
}

#[test]
fn only_a_program_of_the_list_gets_the_layout() {
    let on = Lowering { shadow_atlas: true, ..Lowering::default() };
    let (n, p) = program(&[made(63.0, 6), read(6), all()]);
    let plain = emit_program(&n, &p);
    let ours = {
        let _on = enter_lowering(on);
        emit_program(&n, &p)
    };
    assert_ne!(plain, ours);
    assert_eq!(emit_program(&n, &p), plain);
}

/// What the module `build` writes makes of its constants.
fn result(build: impl FnOnce(&mut Shader, usize) -> V) -> u32 {
    let mut shader = Shader::new(false);
    let c = shader.entry;
    let result = build(&mut shader, c);
    shader.m.terminate(c, Term::Ret);
    let (mut values, mut constants) = (Vec::<u32>::new(), 0);
    dxil_records(&shader.m.write(), |block, code, ops| {
        let read = |i: usize| values[values.len() - ops[i] as usize];
        let bits = match (block, code) {
            (11, 4) => if ops[0] & 1 == 0 { (ops[0] >> 1) as u32 } else { ((ops[0] >> 1) as u32).wrapping_neg() },
            (11, 2) => 0,
            (12, 1) => {
                constants = values.len();
                return;
            }
            (12, 2) if ops[2] == Bin::And as u64 => read(0) & read(1),
            (12, 2) if ops[2] == Bin::Or as u64 => read(0) | read(1),
            (12, 2) if ops[2] == Bin::Shl as u64 => read(0) << read(1),
            (12, 2) if ops[2] == Bin::LShr as u64 => read(0) >> read(1),
            (12, 10) => return,
            (12, _) => panic!("an instruction that is not expected, {code}: {ops:?}"),
            _ => return,
        };
        values.push(bits);
    });
    match result {
        V::Inst(i) => values[constants + i as usize],
        V::Const(i) => values[i as usize],
        _ => unreachable!(),
    }
}

#[test]
fn the_value_stands_above_the_class_and_both_come_back() {
    for (visible, kind) in [(0, 0), (0, 3), (1, 2), (37, 1), (62, 3), (63, 0), (63, 3)] {
        let made = result(|s, c| {
            let (k, x) = (s.m.i32(kind), s.m.i32(visible));
            byte(s, c, k, x)
        });
        assert_eq!(made, visible << 2 | kind);
        let back = |part: fn(&mut Shader, usize, V) -> V| {
            result(|s, c| {
                let b = s.m.i32(made);
                part(s, c, b)
            })
        };
        assert_eq!((back(value), back(class)), (visible, kind));
    }
    // What this is for: the tiled lighting reads a pixel wholly in shadow as dark (3 of 255, not 192).
    assert!(result(|s, c| {
        let (k, x) = (s.m.i32(3), s.m.i32(0));
        byte(s, c, k, x)
    }) <= 3);
}
