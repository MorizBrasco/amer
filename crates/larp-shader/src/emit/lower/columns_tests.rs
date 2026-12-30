//! The columns of the water's volume: that none is left out or written twice, and which program gets the rule.

use super::int_image_load_tests::{dxil_names, dxil_records, emit_program, image_program, s_load_dwordx8, vop1, vop2};
use super::translation_tests::scalar_bits;
use super::{Attr, Bin, Shader, Term, columns, pred};
use crate::emit::by_hash::{enter_lowering, lowering_of};
use crate::emit::validator::Validator;
use crate::ir;
use crate::native::ResourceType;
use crate::native::RootType;

const PROGRAM: u64 = 0x926c_46ba_b3b8_6bd6;

fn edge(group: u32, pixels: u32, columns: u32) -> u32 {
    scalar_bits(|s, c| {
        let group = s.m.i32(group);
        let (pixel, count) = (s.m.f32((1.0 / pixels as f32).to_bits()), s.m.f32((columns as f32).to_bits()));
        columns::edge(s, c, group, pixel, count)
    })
}

#[test]
fn every_column_belongs_to_one_group() {
    // (pixels, columns: fewer than groups, as many, more, and none that divides the other)
    for (pixels, columns) in [(1920, 160), (2560, 160), (3840, 160), (2160, 90), (1440, 90), (1088, 90), (1280, 160), (1280, 200), (853, 107), (853, 400), (7, 3)] {
        let groups = u32::div_ceil(pixels, 8);
        let edges: Vec<u32> = (0..=groups).map(|g| edge(g, pixels, columns)).collect();
        assert_eq!((edges[0], edges[groups as usize]), (0, columns), "{pixels} pixels, {columns} columns");
        assert!(edges.is_sorted(), "{pixels} pixels, {columns} columns: {edges:?}");
    }
    // The edge is the nearest one: 2/3 of a column is the first, 1/3 is none.
    assert_eq!((edge(1, 1920, 160), edge(1, 3840, 160)), (1, 0));
    // A pixel's size that is not there yet gives a group nothing to write.
    assert_eq!((edge(0, u32::MAX, 160), edge(1, u32::MAX, 160)), (0, 0));
}

/// Runs what the loops make of these bounds: the places of the store in them, in order.
fn stored([across, down]: [[u32; 2]; 2]) -> Vec<(u32, u32)> {
    let mut s = Shader::new(false);
    let entry = s.entry;
    let bounds = [across, down].map(|b| b.map(|n| s.m.i32(n)));
    let (around, x, y) = columns::begin(&mut s, entry, bounds);
    let (void, none) = (s.t.void, s.m.i32(0));
    s.op(around.inside, "textureStore.f32", Attr::NoUnwind, void, 67, &[none, x, y]);
    let after = around.end(&mut s);
    s.m.terminate(after, Term::Ret);

    // (constants; per block its instructions with the number the next value gets there)
    let (mut values, mut constants) = (Vec::<u32>::new(), usize::MAX);
    let mut blocks: Vec<Vec<(u64, Vec<u64>, usize)>> = vec![vec![]];
    let mut next = 0;
    dxil_records(&s.m.write(), |block, code, ops| match (block, code) {
        (11, 4) => values.push(if ops[0] & 1 == 0 { (ops[0] >> 1) as u32 } else { ((ops[0] >> 1) as u32).wrapping_neg() }),
        (11, 2) => values.push(0),
        (11, 1) => {}
        (11, _) => panic!("a constant that is not expected, {code}: {ops:?}"),
        (12, 1) => {
            constants = values.len();
            next = constants;
        }
        (12, _) => {
            blocks.last_mut().expect("a block").push((code, ops.to_vec(), next));
            match code {
                10 | 11 => blocks.push(vec![]),
                34 => {}
                _ => next += 1,
            }
        }
        _ => {}
    });
    assert_eq!(constants, values.len(), "constants come before the code");
    values.resize(next, 0);
    let (mut places, mut at, mut from) = (vec![], 0usize, usize::MAX);
    for _ in 0..10_000 {
        let mut to = None;
        for (code, ops, id) in &blocks[at] {
            let read = |i: usize| values[id - ops[i] as usize];
            let made = match code {
                16 => {
                    let k = (0..(ops.len() - 1) / 2).find(|k| ops[2 + 2 * k] as usize == from).expect("a way in");
                    let far = ops[1 + 2 * k];
                    let far = if far & 1 == 0 { (far >> 1) as i64 } else { -((far >> 1) as i64) };
                    values[(*id as i64 - far) as usize]
                }
                2 if ops[2] == Bin::And as u64 => read(0) & read(1),
                2 if ops[2] == Bin::Add as u64 => read(0).wrapping_add(read(1)),
                28 if ops[2] == u64::from(pred::IULT) => u32::from(read(0) < read(1)),
                34 => {
                    assert_eq!(read(4), 67);
                    places.push((read(6), read(7)));
                    continue;
                }
                11 => {
                    to = Some(if ops.len() == 1 || read(2) != 0 { ops[0] } else { ops[1] } as usize);
                    continue;
                }
                10 => return places,
                _ => panic!("an instruction that is not expected, {code}: {ops:?}"),
            };
            values[*id] = made;
        }
        (from, at) = (at, to.expect("a way on"));
    }
    panic!("loops without an end");
}

#[test]
fn the_loops_store_each_column_of_a_group_once() {
    let whole = |a: std::ops::Range<u32>, d: std::ops::Range<u32>| d.flat_map(|y| a.clone().map(move |x| (x, y))).collect::<Vec<_>>();
    for (a, d) in [(0..1, 0..1), (4..7, 9..11), (159..160, 0..3), (2..6, 89..90)] {
        assert_eq!(stored([[a.start, a.end], [d.start, d.end]]), whole(a, d));
    }
    // A group whose part holds no edge stores nothing.
    assert!(stored([[5, 5], [0, 3]]).is_empty() && stored([[0, 3], [5, 5]]).is_empty());
}

/// Stores into a volume at `count * 0.5`, the counts from its constants, and reads the pixel's size from `offset` of them.
fn volume(offset: u32) -> Vec<u8> {
    const fn load(op: u32, to: u32, base: u32, offset: u32) -> [u32; 2] {
        [0x3D << 26 | op << 18 | to << 6 | base >> 1, 125 << 25 | offset]
    }
    let mut n = image_program(&[]);
    n.layout[0].root = RootType::Table;
    n.layout[0].sgprs = 1;
    n.used[1].kind = ResourceType::Uav;
    let mut constants = n.used[0].clone();
    (constants.kind, constants.user_data, constants.slot) = (ResourceType::Cbv, 0, 0);
    n.used.push(constants);
    let zero = |s: u32| 0xBE80_0000 | s << 16 | 0x03 << 8 | 0x80; // s_mov_b32 s, 0
    let mut words = vec![zero(1), zero(5), zero(7)];
    words.extend(load(2, 24, 0, 0)); // the constants' descriptor: s[24:27]
    words.extend(s_load_dwordx8(16, 6)); // the volume's: s[16:23]
    words.extend(load(9, 28, 24, offset)); // s_buffer_load_dwordx2 s[28:29]
    words.extend(load(9, 30, 24, 0x10)); // s[30:31], the counts
    for v in 1..=4 {
        words.push(vop1(0x01, v, 240)); // v_mov_b32 v, 0.5
    }
    for (v, count) in [(5, 30), (6, 31)] {
        words.push(vop2(0x08, v, 1, count)); // v_mul_f32 v, count, v1
        words.push(vop1(0x07, v, 256 + u16::from(v))); // v_cvt_u32_f32 v, v
    }
    words.push(vop1(0x01, 7, 128)); // v_mov_b32 v7, 0
    words.extend([0x3C << 26 | 8 << 18 | 0xF << 8 | 2 << 3, 4 << 16 | 1 << 8 | 5]); // image_store v[1:4], v[5:7], s[16:23], 3D
    words.push(0xBF81_0000); // s_endpgm
    n.code = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    emit_program(&n, &ir::build(&n.code, n.wave64, n.vgprs).expect("ir::build"))
}

#[test]
fn only_the_water_s_program_stores_by_its_group() {
    let of = |hash, offset| {
        let _lowering = enter_lowering(lowering_of(hash));
        volume(offset)
    };
    let shape = |dxil: &[u8]| {
        let (mut joins, mut stores) = (0, 0);
        dxil_records(dxil, |block, code, _| joins += u32::from((block, code) == (12, 16)));
        stores += dxil_names(dxil).iter().filter(|n| n.contains("textureStore")).count();
        (joins, stores, dxil_names(dxil).iter().any(|n| n.contains("groupId")))
    };
    assert_eq!(shape(&of(PROGRAM, 0x28)), (2, 1, true));
    assert_eq!(shape(&of(PROGRAM + 1, 0x28)), (0, 1, false));
    // Without the pixel's size where it is expected the store stays the program's own.
    assert_eq!(of(PROGRAM, 0x20), of(PROGRAM + 1, 0x20));
    if let Some(path) = Validator::default_path() {
        let mut validator = Validator::load(Some(&path)).expect("load DXIL validator");
        validator.validate(&mut of(PROGRAM, 0x28)).expect("DXIL that is valid");
    }
}
