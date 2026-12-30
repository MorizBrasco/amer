//! Buildings' windows at night ([`super::with_night_windows`]), run on the CPU (`bitcode::exec`).
//!
//! The title's programs are not here. These have an instruction at each place the rule knows of in
//! one of them, with the same registers, and give what comes of their colour.

use super::bitcode::exec::USER_WORDS;
use super::by_hash::enter_hash;
use super::shader::{GROUPS, USER_WINDOW_NIGHT};
use super::{lower, with_night_windows};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

const S_NOP: u32 = 0xBF80_0000;
const S_ENDPGM: u32 = 0xBF81_0000;
/// The inline constant 1.0.
const ONE: u32 = 242;

const fn s_mov(dst: u32, src: u32) -> u32 {
    0xBE80_0000 | dst << 16 | 0x03 << 8 | src
}
const fn v_mov(dst: u32, src: u32) -> u32 {
    0x7E00_0000 | dst << 17 | 0x01 << 9 | src
}
const fn vop2(op: u32, dst: u32, a: u32, vb: u32) -> u32 {
    op << 25 | dst << 17 | vb << 9 | a
}
const fn v_add(dst: u32, a: u32, vb: u32) -> u32 {
    vop2(0x03, dst, a, vb)
}
/// `v<dst> = a - v<vb>`.
const fn v_sub(dst: u32, a: u32, vb: u32) -> u32 {
    vop2(0x04, dst, a, vb)
}
const fn v_mul(dst: u32, a: u32, vb: u32) -> u32 {
    vop2(0x08, dst, a, vb)
}
/// `buffer_store_dword v<data>, off, s[8:11], 0`.
const fn store(data: u32) -> [u32; 2] {
    [0xE070_0000, 0x8002_0000 | data << 8]
}

/// A compute program with these instructions at these places, and nothing between them. It has
/// four constants in s0 to s3, the last one in v3 too; `gives`: the registers it stores in the end.
fn program(at: &[(usize, u32)], gives: &[u32]) -> NativeProgram {
    let mut words = vec![s_mov(5, 128), 0x3D << 26 | 2 << 18 | 8 << 6 | 4 >> 1, 125 << 25, v_mov(3, 3)];
    let mut at = at.to_vec();
    at.sort_unstable();
    for (at, word) in at {
        assert!(at % 4 == 0 && at / 4 >= words.len(), "{at:#x} is taken");
        words.resize(at / 4, S_NOP);
        words.push(word);
    }
    gives.iter().for_each(|&v| words.extend(store(v)));
    words.push(S_ENDPGM);
    let param = |root, sgprs, user_data, slot| RootParam {
        root,
        table_offset_dwords: 0,
        sgprs,
        base_register: 0,
        user_data,
        slot,
    };
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 120,
        layout: vec![param(RootType::Constants, 4, 0, 0), param(RootType::Table, 1, 4, 1)],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [1, 1, 1] }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// What `native` gives as the program `hash`, for each of the cases: four constants and the word of
/// the night. And where that word stands, if it asks for one.
fn run(hash: u64, native: &NativeProgram, asked: bool, cases: &[([f32; 4], u32)]) -> (Vec<Vec<f32>>, Option<u32>) {
    let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
    let st = structure::structure(&p).unwrap();
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
    let io = io::raise(&p, native).unwrap();
    let words = |night: Option<u32>| {
        let of = |&(constants, state): &([f32; 4], u32)| {
            let mut all = constants.map(f32::to_bits).to_vec();
            if let Some(at) = night {
                all.resize(at as usize + 1, 0);
                all[at as usize] = state;
            }
            all
        };
        cases.iter().map(of).collect::<Vec<_>>()
    };
    let _hash = enter_hash(hash);
    let lowered = || {
        let parts = lower::Parts {
            native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        };
        with_night_windows(asked, || lower::lower(&parts)).unwrap()
    };
    let word = lowered().user_data.iter().find(|u| u.root == RootType::Other(USER_WINDOW_NIGHT)).map(|u| u.index);
    USER_WORDS.set(words(word));
    GROUPS.set(Some(((0..cases.len() as u64).map(|n| (32, n)).collect(), Vec::new())));
    lowered();
    let (_, ran) = GROUPS.take().unwrap();
    USER_WORDS.take();
    let stored = |mut r: super::bitcode::exec::Ran| r.stored.remove(0).into_iter().map(f32::from_bits).collect();
    (ran.into_iter().map(|r| stored(r.unwrap())).collect(), word)
}

/// The corner of a window far away, and its colour, which is worked out in one of two ways.
fn distant(places: [(usize, u32); 3]) -> NativeProgram {
    let corner = (0..3).map(|k| (0x40 + 4 * k as usize, v_mov(20 + k, k)));
    // (Half the window's sides are nought here: the middle is the corner.)
    let middle = places.into_iter().zip(20..).map(|((at, v), corner)| (at, v_sub(v, 128, corner)));
    let colour = [(0x6f0, 30), (0x6f4, 31), (0x6f8, 32), (0x718, 33), (0x71c, 34), (0x720, 35), (0x724, 36)];
    let colour = colour.into_iter().map(|(at, v)| (at, v_mul(v, ONE, 3)));
    program(&corner.chain(middle).chain(colour).collect::<Vec<_>>(), &[30, 31, 32, 33, 34, 35, 36])
}

/// An interior: a surface's place as the camera has it, the camera's (negative) and a part of the
/// way in the window's plane, at the places the program has them.
fn near(rgb: [usize; 3], anchors: [[(usize, u32); 3]; 3]) -> NativeProgram {
    let mut at = Vec::new();
    for (k, [(uv_at, uv), (cam_at, cam), (at_surface, surface)]) in anchors.into_iter().enumerate() {
        // s<k> is the place in the world: the camera is at 4, and the way in the plane 0.5.
        const MINUS_FOUR: u32 = 247;
        const HALF: [u32; 2] = [240, 241];
        let (free, place) = (0x10 + 16 * k, k as u32);
        at.extend([
            (free, s_mov(cam, MINUS_FOUR)),
            (free + 4, v_mov(100 + place, place)),
            (free + 8, v_add(103 + place, HALF[1], 100 + place)),
            (at_surface, v_add(surface, MINUS_FOUR, 103 + place)),
            (cam_at, v_add(106 + place, cam, 100 + place)),
            (uv_at, v_mov(uv, HALF[0])),
        ]);
    }
    at.extend(rgb.into_iter().zip(30..).map(|(at, v)| (at, v_mul(v, ONE, 3))));
    program(&at, &[30, 31, 32])
}

const DISTANT: [(u64, [(usize, u32); 3]); 2] = [
    (0x8174_9e9d_e9a4_8b7b, [(0x13c, 16), (0x144, 15), (0x174, 19)]),
    (0x5661_fc67_ffee_fd94, [(0x130, 4), (0x138, 2), (0x164, 2)]),
];
type Near = (u64, [usize; 3], [[(usize, u32); 3]; 3]);
const NEAR: [Near; 3] = [
    (
        0x2dee_c721_a63f_e8a5,
        [0x3b64, 0x3b50, 0x3b94],
        [[(0x166c, 77), (0x2d8, 56), (0x290, 54)], [(0x1674, 84), (0x2dc, 57), (0x294, 55)], [(0x167c, 86), (0x2e0, 58), (0x298, 47)]],
    ),
    (
        0x7bde_fdfd_e461_f6e3,
        [0x48bc, 0x486c, 0x48cc],
        [[(0x1824, 110), (0x1410, 80), (0x300, 17)], [(0x182c, 109), (0x140c, 81), (0x304, 18)], [(0x1834, 112), (0x1404, 82), (0x308, 76)]],
    ),
    (
        0xee41_ebc3_eb3f_bbdc,
        [0x5874, 0x5848, 0x58ac],
        [[(0x26d8, 110), (0x22c0, 56), (0x1fc, 11)], [(0x26ec, 113), (0x22bc, 57), (0x1a8, 12)], [(0x26f4, 115), (0x22b4, 58), (0x224, 51)]],
    ),
];

/// So many rooms are lit, in the word's place for it.
const ROOMS: u32 = 15 << 17;
const NIGHT: u32 = 255 << 24 | ROOMS;
const COLOUR: f32 = 0.25;

/// Middles of rooms in some blocks of a town, each 10 m wide and 3.3 m high.
fn rooms() -> Vec<[f32; 3]> {
    let blocks = [(-2050.0, 310.0), (-400.0, -790.0), (75.0, 1200.0), (890.0, 45.0)];
    let mut all = Vec::new();
    for (x, y) in blocks {
        for n in 0..240 {
            // (On a grid of quarters every sum here is exact.)
            let z = ((0.3 + 3.3 * (0.5 + (n / 12) as f32)) * 4.0).round() / 4.0;
            all.push([x + 5.0 + 10.0 * (n % 12) as f32, y + 5.0 + 10.0 * (n % 3) as f32, z]);
        }
    }
    all
}

fn light(hash: u64, native: &NativeProgram, state: u32) -> Vec<Vec<f32>> {
    let cases: Vec<_> = rooms().into_iter().map(|[x, y, z]| ([x, y, z, COLOUR], state)).collect();
    let (light, word) = run(hash, native, true, &cases);
    assert_eq!(word, Some(5), "behind the title's own words");
    light
}

#[test]
fn a_room_has_the_same_light_near_and_far_away() {
    for night in [0, 9_000, 0x1_ffff] {
        let far = DISTANT.map(|(hash, places)| light(hash, &distant(places), NIGHT | night));
        let near = NEAR.map(|(hash, rgb, anchors)| light(hash, &near(rgb, anchors), NIGHT | night));
        assert!(near[1..].iter().all(|n| *n == near[0]) && far[0] == far[1]);
        for (far, near) in far[0].iter().zip(&near[0]) {
            // Both ways to the colour far away; what follows it stays.
            assert!(far[..3] == far[3..6] && far[6] == COLOUR, "{far:?}");
            // Near, the room's light is a part of the title's; far away it takes its place.
            let close = |(far, near): (&f32, &f32)| (far * COLOUR - near).abs() < 1e-6;
            assert!(far.iter().zip(near).all(close), "{far:?} {near:?}");
        }
    }
}

#[test]
fn some_rooms_are_lit_and_others_the_next_night() {
    let (hash, places) = DISTANT[0];
    let lit = |state: u32| -> Vec<bool> { light(hash, &distant(places), state).iter().map(|c| c[..3] != [0.0; 3]).collect() };
    let count = |all: &[bool]| all.iter().filter(|on| **on).count();
    let (first, next) = (lit(NIGHT | 9_000), lit(NIGHT | 9_001));
    for all in [&first, &next] {
        // 15 of a hundred, and the few that are lit every night.
        assert!((100..=250).contains(&count(all)), "{} of {}", count(all), all.len());
    }
    assert!(first.iter().zip(&next).filter(|(a, b)| a != b).count() > 100);
    // The same night again, and with none but those of every night.
    assert_eq!(first, lit(NIGHT | 9_000));
    let every = lit(255 << 24 | 9_000);
    assert!(count(&every) < 40 && every.iter().zip(&first).zip(&next).all(|((every, a), b)| !every || *a && *b));
}

#[test]
fn stairs_are_lit_from_top_to_bottom_every_night() {
    let (hash, places) = DISTANT[1];
    for (x, y) in [(-424.25, -784.25), (-426.5, -785.75), (-600.0, 82.0), (-600.0, 92.0)] {
        let cases: Vec<_> = (0..200).map(|n| ([x, y, n as f32, COLOUR], NIGHT | n)).collect();
        for light in run(hash, &distant(places), true, &cases).0 {
            for (is, of) in light.iter().zip([0.76, 0.93, 0.93]) {
                assert!((is - of).abs() < 1e-6, "{light:?}");
            }
        }
    }
}

#[test]
fn by_day_windows_far_away_have_the_titles_colour() {
    for (hash, places) in DISTANT {
        assert!(light(hash, &distant(places), ROOMS | 9_000).iter().flatten().all(|&c| c == COLOUR));
        // Half way it is half of both.
        let [day, dusk, night] = [0, 128 << 24, 255 << 24].map(|fade| light(hash, &distant(places), fade | ROOMS | 9_000));
        for ((day, dusk), night) in day.iter().flatten().zip(dusk.iter().flatten()).zip(night.iter().flatten()) {
            assert!((day + (night - day) * (128.0 / 255.0) - dusk).abs() < 1e-6);
        }
    }
}

#[test]
fn no_window_far_away_is_left_out_for_what_stands_before_it() {
    const CULL: u64 = 0xa1f6_cdf8_8749_60a9;
    let at = [(0xcfc, 30), (0xd00, 31), (0xd04, 32), (0xe70, 33), (0xe74, 34), (0xe78, 35)];
    let native = program(&at.map(|(at, v)| (at, v_mul(v, ONE, 3))), &[30, 31, 32, 33, 34, 35]);
    let cases = [([0.0, 0.0, 0.0, COLOUR], 0)];
    // (It asks for no word: it is the same by day.)
    let same = COLOUR;
    assert_eq!(run(CULL, &native, true, &cases), (vec![vec![same, 0.0, same, same, 0.0, same]], None));
    assert_eq!(run(CULL, &native, false, &cases), (vec![vec![same; 6]], None));
}

#[test]
fn unless_it_is_asked_for_and_in_other_programs_nothing_changes() {
    let cases = [([-600.0, 82.0, 12.0, COLOUR], NIGHT)];
    let (hash, places) = DISTANT[0];
    let native = distant(places);
    assert_eq!(run(hash, &native, false, &cases), (vec![vec![COLOUR; 7]], None));
    assert_eq!(run(hash ^ 1, &native, true, &cases), (vec![vec![COLOUR; 7]], None));
    for (hash, rgb, anchors) in NEAR {
        assert_eq!(run(hash, &near(rgb, anchors), false, &cases), (vec![vec![COLOUR; 3]], None));
    }
    // It is asked for by one translation, not by the next on the same thread; also where the first gives up.
    let _ = std::panic::catch_unwind(|| with_night_windows(true, || panic!("on purpose")));
    let _hash = enter_hash(hash);
    assert!(lower::window_rooms::current().is_none());
    assert!(with_night_windows(true, lower::window_rooms::current).is_some());
}
