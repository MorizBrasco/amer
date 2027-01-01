// SPDX-License-Identifier: GPL-3.0-or-later
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
//! Synthetic Wave64 compute programs adapted from LarpCity #6131. These exercise
//! translation on a simulated Wave32 host without dispatching a divergent shader.

use super::{HostShader, lane_pairs, lower, paired_or_refused, validator::Validator};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{Container, ShaderError, io, ir, resource, structure, with_translation_setting};

const EMPTY: Container<'static> = Container {
    digest: [0; 16],
    version: (0, 0),
    size: 0,
    parts: Vec::new(),
    raw: &[],
};

/// One console wave. Load the output UAV from the table in s4, pass s0..s3
/// to the body in v1..v4, and store the result in v0 at byte zero.
fn compute(body: &[u32], lds_bytes: u32) -> NativeProgram {
    let mut words = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202, // s_load_dwordx4 s[8:11], s[4:5], 0
        125 << 25,
    ];
    for i in 0..4 {
        words.push(0x7E00_0200 | (i + 1) << 17 | i); // v_mov_b32 v(i+1), s(i)
    }
    words.extend_from_slice(body);
    words.extend([
        0xE070_0000, // buffer_store_dword v0, off, s[8:11], 0
        0x8002_0000,
        0xBF81_0000, // s_endpgm
    ]);
    NativeProgram {
        stage: HwStage::Cs,
        wave64: true,
        vgprs: 16,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ],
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
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1 | lds_bytes.div_ceil(512) << 15,
            threads: [64, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

fn validate(shader: &HostShader) {
    match Validator::load(Validator::default_path().as_deref()) {
        Ok(mut v) => v
            .validate(&mut shader.dxil.clone())
            .expect("DXIL validation"),
        Err(e) if std::env::var_os("LARP_DXIL").is_some() => panic!("LARP_DXIL: {e}"),
        Err(_) => {}
    }
}

fn paired(native: &NativeProgram, p: &ir::Program) -> HostShader {
    let (shader, wave) = lane_pairs(&EMPTY, native, p, None).expect("lane pairs");
    assert_eq!(wave, Some(32));
    assert_eq!(shader.lds_meetings, [0, 0]);
    shader
}

/// Check the hazard in the original lowering independently of the emitter's
/// choice. Only the loop cases should switch to the paired form.
fn check_selection(body: &[u32], lds_bytes: u32, loop_barrier: bool) -> HostShader {
    let native = compute(body, lds_bytes);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let io = io::raise(&p, &native).expect("IO");
    with_translation_setting(&lower::TEST_HOST_WAVE32, Some(true), || {
        let split = lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("split lowering");
        assert_eq!(split.loop_barriers, loop_barrier);
        assert_eq!(split.wave_size, Some(32));
        if lds_bytes != 0 {
            if loop_barrier {
                assert!(split.lds_meetings[0] > 0, "{:?}", split.lds_meetings);
            } else {
                assert!(split.lds_meetings[0] + split.lds_meetings[1] > 0, "{:?}", split.lds_meetings);
            }
        }
        let emitted = super::emit(&EMPTY, &native, &p, &st, &io, &res).expect("emit");
        if loop_barrier {
            assert_ne!(emitted.dxil, split.dxil);
            assert_eq!(emitted, paired(&native, &p));
        } else {
            assert_eq!(emitted.dxil, split.dxil);
            assert_eq!(emitted.lds_meetings, split.lds_meetings);
        }
        validate(&emitted);
        emitted
    })
}

/// Save EXEC and jump past the head on the first iteration. On subsequent
/// iterations s[12:13] excludes lanes that have already left.
const HEAD: [u32; 4] = [
    0xBE8E_047E, // s_mov_b64 s[14:15], exec
    0xBE8C_047E, // s_mov_b64 s[12:13], exec
    0xBF82_0001, // s_branch past the head
    0x87FE_0C00, // s_and_b64 exec, s[0:1], s[12:13]
];

/// Slot ring in ae0deeafe219c15c. Each lane leaves when its read is
/// smaller than the value returned by its atomic add.
#[test]
fn group_memory_in_a_divergent_loop_takes_lane_pairs() {
    let mut body = vec![0x7E0A_0280]; // v_mov_b32 v5, 0
    body.extend(HEAD);
    body.extend([
        0xD8D8_0014,
        0x0600_0005, // ds_read_b32 v6, v5 offset:20
        0xD880_0040,
        0x0700_0005,                             // ds_add_rtn_u32 v7, v5, v0 offset:64
        0xBF8C_C07F,                             // s_waitcnt lgkmcnt(0)
        0x7C00_0000 | 0xC1 << 17 | 7 << 9 | 262, // v_cmp_lt_u32 vcc, v6, v7
        0xBE80_246A,                             // s_and_saveexec_b64 s[0:1], vcc
        0x8A8C_7E0C,                             // s_andn2_b64 s[12:13], s[12:13], exec
        0xBF85_FFF6,                             // s_cbranch_scc1 head
        0xBEFE_040E,                             // s_mov_b64 exec, s[14:15]
    ]);
    check_selection(&body, 68, true);
}

const LANE_NUMBER: [u32; 4] = [
    0xD765_0005,
    126 | 128 << 9, // v_mbcnt_lo_u32_b32 v5, exec_lo, 0
    0xD766_0005,
    127 | 261 << 9, // v_mbcnt_hi_u32_b32 v5, exec_hi, v5
];

fn straight_line() -> Vec<u32> {
    let mut body = LANE_NUMBER.to_vec();
    body.extend([
        0x340C_0A82, // v_lshlrev_b32 v6, 2, v5
        0xD834_0000,
        0x0000_0506, // ds_write_b32 v6, v5
        0xD8D8_0000,
        0x0900_0006, // ds_read_b32 v9, v6
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
    ]);
    body
}

#[test]
fn straight_line_group_memory_keeps_two_host_waves() {
    check_selection(&straight_line(), 256, false);
}

/// The lowest remaining lane leaves each round. The two halves run 32
/// and 64 rounds respectively. The optional barrier has its own block.
fn rank_loop(barrier: bool) -> Vec<u32> {
    let mut body = HEAD.to_vec();
    if barrier {
        body.extend([0xBF8A_0000, 0xBF82_0000]); // s_barrier, s_branch +0
    }
    body.extend([
        0xD765_0008,
        126 | 128 << 9, // v_mbcnt_lo_u32_b32 v8, exec_lo, 0
        0xD766_0008,
        127 | 264 << 9,                          // v_mbcnt_hi_u32_b32 v8, exec_hi, v8
        0x7C00_0000 | 0xC2 << 17 | 8 << 9 | 128, // v_cmp_eq_u32 vcc, 0, v8
        0xBE80_246A,                             // s_and_saveexec_b64 s[0:1], vcc
        0x8A8C_7E0C,                             // s_andn2_b64 s[12:13], s[12:13], exec
        if barrier { 0xBF85_FFF5 } else { 0xBF85_FFF7 }, // s_cbranch_scc1 head
        0xBEFE_040E,                             // s_mov_b64 exec, s[14:15]
    ]);
    body
}

#[test]
fn lane_count_in_a_divergent_loop_takes_lane_pairs() {
    check_selection(&rank_loop(false), 0, true);
}

#[test]
fn explicit_barrier_in_a_divergent_loop_takes_lane_pairs() {
    let native = compute(&rank_loop(true), 0);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
    let st = structure::structure(&p).expect("structure");
    let barrier = p
        .blocks
        .iter()
        .position(|b| b.insts.iter().any(|i| i.name() == "s_barrier"))
        .expect("explicit barrier");
    assert!(!lower::own_loop_tests(&st).unwrap()[barrier]);
    assert!(lower::own_loop_blocks(&st).unwrap()[barrier]);

    // The EXEC join is in the barrier block. The first split lowering cannot
    // exchange that mask there. Exercise the emitter's retries, whose local
    // lane count still leaves the explicit barrier inside the loop.
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let io = io::raise(&p, &native).expect("IO");
    with_translation_setting(&lower::TEST_HOST_WAVE32, Some(true), || {
        let emitted = super::emit(&EMPTY, &native, &p, &st, &io, &res).expect("emit");
        assert_eq!(emitted, paired(&native, &p));
        validate(&emitted);
    });
}

#[test]
fn refused_pairing_fails_on_wave32_but_preserves_the_wave64_retry() {
    // Supply distinguishable shaders to the selection policy. A real pairing
    // refusal need not depend on a particular unsupported instruction.
    let split = check_selection(&straight_line(), 256, false);
    let native = compute(&rank_loop(false), 0);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
    let pairs = paired(&native, &p);
    let hash = 0x0123_4567_89ab_cdef;
    for host32 in [true, false] {
        let choose = |attempt| paired_or_refused(Ok(split.clone()), attempt, hash, host32);
        assert_eq!(choose(None), Ok(split.clone()));
        assert_eq!(
            choose(Some(Ok((pairs.clone(), Some(32))))),
            Ok(pairs.clone())
        );
        let refusal = |what| (Err(ShaderError::Unsupported { offset: 0, what }), what);
        for (attempted, reason) in [
            refusal("lane pairs: a write to memory other than the thread group's"),
            refusal("a per-lane descriptor written where some lanes may keep the old one"),
            (Ok((pairs.clone(), Some(64))), "64-lane waves"),
        ] {
            let result = choose(Some(attempted));
            if !host32 {
                assert_eq!(result, Ok(split.clone()));
                continue;
            }
            let Err(ShaderError::Unsupported { what, .. }) = result else {
                panic!("expected Wave32 refusal for {reason}");
            };
            for detail in ["0123456789abcdef", "loop", "32-lane", reason] {
                assert!(what.contains(detail), "{detail:?} missing from {what:?}");
            }
        }
    }
}

/// Both of the upstream readback programs must translate. The DXIL checks
/// here cover their masked LDS accesses, not device memory ordering.
#[test]
fn paired_masked_peer_exchanges_keep_group_memory() {
    for peer in [
        &[0x3A10_0AA0][..],          // n ^ 32, on the same host thread
        &[0x4A10_0A81, 0x3610_10BF], // (n + 1) & 63, on another thread
    ] {
        let mut body = LANE_NUMBER.to_vec();
        body.extend([
            0x340C_0A82, // v6 = n * 4
            0x4A0E_0B02, // v7 = n + v2
        ]);
        body.extend_from_slice(peer);
        body.extend([
            0x4A14_1102,                             // v10 = peer + v2
            0x3410_1082,                             // v8 = peer * 4
            0x7C00_0000 | 0xC1 << 17 | 1 << 9 | 261, // v_cmp_lt_u32 vcc, v5, v1
            0xBE8C_246A,                             // s_and_saveexec_b64 s[12:13], vcc
            0xD834_0000,
            0x0000_0706, // ds_write_b32 v6, v7
            0xD8D8_0000,
            0x0900_0008,                              // ds_read_b32 v9, v8
            0xBF8C_C07F,                              // s_waitcnt lgkmcnt(0)
            0xBEFE_040C,                              // s_mov_b64 exec, s[12:13]
            0x7C00_0000 | 0xC5 << 17 | 10 << 9 | 265, // v_cmp_ne_u32 vcc, v9, v10
            0xBE90_106A,                              // s_bcnt1_i32_b64 s16, vcc
            0x7E00_0210,                              // v_mov_b32 v0, s16
        ]);
        let native = compute(&body, 256);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let shader = paired(&native, &p);
        let names = lower::int_image_load_tests::dxil_names(&shader.dxil);
        assert!(names.iter().any(|n| n == "lds"), "{names:?}");
        validate(&shader);
    }
}

/// Two returning LDS counter atomics in straight-line code (as in CS_Visibility,
/// 369cbe906ea72764, which assigns emitter sort-key prefixes and sorted-buffer base
/// offsets on separate LDS dwords). Two 32-lane host waves race independently at each
/// atomic and can interleave in different orders, so the single console wave must pair.
#[test]
fn multiple_returning_lds_counter_atomics_take_lane_pairs() {
    let body = [
        0x7E0A_0280, // v_mov_b32 v5, 0
        0x4A0C_0181, // v_add_nc_u32 v6, 1, v0
        0xD880_0008,
        0x0700_0005, // ds_add_rtn_u32 v7, v5, v0 offset:8
        0xD880_000C,
        0x0800_0605, // ds_add_rtn_u32 v8, v5, v6 offset:12
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x4A00_1107, // v_add_nc_u32 v0, v7, v8
    ];
    let native = compute(&body, 64);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let io = io::raise(&p, &native).expect("IO");
    with_translation_setting(&lower::TEST_HOST_WAVE32, Some(true), || {
        let split = lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("split lowering");
        assert!(!split.loop_barriers);
        assert!(split.split_lds_atomics);
        assert!(split.lds_meetings[0] + split.lds_meetings[1] > 0, "{:?}", split.lds_meetings);
        let emitted = super::emit(&EMPTY, &native, &p, &st, &io, &res).expect("emit");
        assert_ne!(emitted.dxil, split.dxil);
        assert_eq!(emitted, paired(&native, &p));
        validate(&emitted);
    });
    with_translation_setting(&lower::TEST_HOST_WAVE32, Some(false), || {
        let wave64 = lower::lower(&lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("wave64 lowering");
        assert!(!wave64.split_lds_atomics);
        assert_eq!(wave64.wave_size, Some(64));
    });
}

#[test]
fn single_returning_lds_counter_atomic_keeps_two_host_waves() {
    let body = [
        0x7E0A_0280, // v_mov_b32 v5, 0
        0xD880_0008,
        0x0700_0005, // ds_add_rtn_u32 v7, v5, v0 offset:8
        0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        0x7E00_0307, // v_mov_b32 v0, v7
    ];
    check_selection(&body, 64, false);
}

/// v0 = the dword at byte v7 of the buffer whose descriptor each lane keeps in v[10:13]: the
/// waterfall loop, which reads the first lane's for the lanes that hold the same, round by round.
const WATERFALL: [u32; 15] = [
    0xBEAA_047E, // s_mov_b64 s[42:43], exec
    0x7E30_050A, // v_readfirstlane_b32 s24, v10
    0x7E32_050B, // v_readfirstlane_b32 s25, v11
    0x7E34_050C, // v_readfirstlane_b32 s26, v12
    0x7E36_050D, // v_readfirstlane_b32 s27, v13
    0x7DC4_1418, // v_cmp_eq_u64 vcc, s[24:25], v[10:11]
    0xD4E2_0006,
    0x0002_181A, // v_cmp_eq_u64 s[6:7], s[26:27], v[12:13]
    0x8786_066A, // s_and_b64 s[6:7], vcc, s[6:7]
    0xBE86_2406, // s_and_saveexec_b64 s[6:7], s[6:7]
    0xE030_1000,
    0x8006_0007, // buffer_load_dword v0, v7, s[24:27], 0 offen
    0x89FE_067E, // s_xor_b64 exec, exec, s[6:7]
    0xBF89_FFF3, // s_cbranch_execnz to the first v_readfirstlane_b32
    0xBEFE_042A, // s_mov_b64 exec, s[42:43]
];

/// `body` behind the lane's number (v5) and four times it (v7), and behind a loop for which the
/// program needs lane pairs ([`rank_loop`]).
fn with_lane_number(body: &[u32]) -> Vec<u32> {
    let mut words = rank_loop(false);
    words.extend(LANE_NUMBER);
    words.push(0x340E_0A82); // v_lshlrev_b32 v7, 2, v5
    words.extend_from_slice(body);
    words
}

/// What the resources traced on each lane's own path make of `body` ([`with_lane_number`]), and
/// [`lane_pairs`] without them and with them.
fn pairs_on_own_paths(
    body: &[u32],
    also: impl FnOnce(Result<HostShader, ShaderError>, [Result<HostShader, ShaderError>; 2]),
) {
    let native = compute(&with_lane_number(body), 0);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let io = io::raise(&p, &native).expect("IO");
    with_translation_setting(&lower::TEST_HOST_WAVE32, Some(true), || {
        let pairs = |own| lane_pairs(&EMPTY, &native, &p, own).map(|(shader, _)| shader);
        also(
            super::emit(&EMPTY, &native, &p, &st, &io, &res),
            [pairs(None), pairs(Some(&res))],
        );
    });
}

/// Where the lanes stay together, that a lane reaches the waterfall does not tell that it ran the
/// load of its descriptor behind the same branch. Its own path does (CS_ProjDecalResolve_Scalarized,
/// e4a9f58e3acfcf7b, was refused for it).
#[test]
fn a_descriptor_kept_behind_a_branch_takes_lane_pairs() {
    let mut body = vec![
        0x7D82_0305, // v_cmp_lt_u32 vcc, v5, v1
        0xBEA8_246A, // s_and_saveexec_b64 s[40:41], vcc
        0xBF88_0013, // s_cbranch_execz past the waterfall
        0x360C_0EFF,
        0x0000_0060, // v_and_b32 v6, 0x60, v7
        0xDC38_8000,
        0x0A04_0006, // global_load_dwordx4 v[10:13], v6, s[4:5]
    ];
    body.extend(WATERFALL);
    body.push(0xBEFE_0428); // s_mov_b64 exec, s[40:41]
    pairs_on_own_paths(&body, |emitted, [without, with]| {
        let Err(ShaderError::Unsupported { what, .. }) = without else {
            panic!("traced without each lane's own path");
        };
        assert_eq!(
            what,
            "a per-lane descriptor written where some lanes may keep the old one"
        );
        let emitted = emitted.expect("emit");
        assert_eq!(emitted, with.expect("lane pairs"));
        validate(&emitted);
    });
}

/// [`pairs_on_own_paths`], the program converting: every use of a descriptor the lanes keep goes by
/// the register the waterfall reads it from, whatever `loads` put it there, and the loads give the
/// heap slot in place of dword 0.
fn taken_from_the_register(body: &[u32], loads: usize) {
    pairs_on_own_paths(body, |emitted, [_, with]| {
        let emitted = emitted.expect("emit");
        assert_eq!(emitted, with.expect("lane pairs"));
        validate(&emitted);
    });
    let native = compute(&with_lane_number(body), 0);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
    let st = structure::structure(&p).expect("structure");
    let held = resource::track(&p, &native.layout, native.stage, Some(&st))
        .and_then(|own| own.hold_together(&p, &native.layout, native.stage, &st))
        .expect("held together")
        .lane_held
        .expect("lanes kept together");
    let insts = || p.blocks.iter().flat_map(|b| &b.insts);
    let register = insts()
        .find(|i| i.name() == "v_readfirstlane_b32")
        .and_then(|i| i.read(ir::Reg::V(10)))
        .expect("the waterfall");
    assert_eq!(held.loads.len(), loads);
    for &((b, i), first, role) in &held.loads {
        assert!(p.blocks[b].insts[i].name().ends_with("_load_dwordx4"));
        assert_eq!((first, role), (0, resource::Role::Resource));
    }
    let [(_, resource::Role::Resource, value)] = held.uses[..] else {
        panic!("{:?}", held.uses);
    };
    assert_eq!(value, register);
}

/// Three descriptors a lane's own path finds and that are not there to be found again where the
/// lanes stay together: one loaded behind a branch and read behind another with the same lanes; one
/// loaded in either arm of an if/else (the wave comes out of the second arm with the lanes of the
/// first); and one each lane loads in its round of a loop and reads after it (the wave has gone
/// round with others since, and the register with the place it was loaded from holds something
/// else, whether that place was a number of the round's or one fixed in the code).
#[test]
fn a_descriptor_found_on_a_lanes_own_path_alone_comes_from_its_register() {
    let mut behind = vec![
        0x7D82_0305, // v_cmp_lt_u32 vcc, v5, v1
        0x87AC_7E6A, // s_and_b64 s[44:45], vcc, exec
        0xBEA8_246A, // s_and_saveexec_b64 s[40:41], vcc
        0xBF88_0004, // s_cbranch_execz past the load
        0x360C_0EFF,
        0x0000_0060, // v_and_b32 v6, 0x60, v7
        0xDC38_8000,
        0x0A04_0006, // global_load_dwordx4 v[10:13], v6, s[4:5]
        0xBEFE_0428, // s_mov_b64 exec, s[40:41]
        0xBEA8_242C, // s_and_saveexec_b64 s[40:41], s[44:45]
        0xBF88_000F, // s_cbranch_execz past the waterfall
    ];
    behind.extend(WATERFALL);
    behind.push(0xBEFE_0428); // s_mov_b64 exec, s[40:41]
    taken_from_the_register(&behind, 1);

    let mut arms = vec![
        0x7D82_0305, // v_cmp_lt_u32 vcc, v5, v1
        0xBEA8_246A, // s_and_saveexec_b64 s[40:41], vcc
        0xBF88_0004, // s_cbranch_execz to the second arm
        0x7E0C_02A0, // v_mov_b32 v6, 0x20
        0xDC38_8000,
        0x0A04_0006, // global_load_dwordx4 v[10:13], v6, s[4:5]
        0x7E0C_0280, // v_mov_b32 v6, 0
        0xBEA8_2728, // s_andn2_saveexec_b64 s[40:41], s[40:41]
        0xBF88_0004, // s_cbranch_execz past the second arm
        0x7E0C_02C0, // v_mov_b32 v6, 0x40
        0xDC38_8000,
        0x0A04_0006, // global_load_dwordx4 v[10:13], v6, s[4:5]
        0x7E0C_0280, // v_mov_b32 v6, 0
        0x88FE_287E, // s_or_b64 exec, exec, s[40:41]
    ];
    arms.extend(WATERFALL);
    taken_from_the_register(&arms, 2);

    for place in [
        0x7E0C_0222, // v_mov_b32 v6, s34
        0x7E0C_02A0, // v_mov_b32 v6, 0x20
    ] {
        let mut rounds = vec![
            0x3610_0A87, // v_and_b32 v8, 7, v5
            0xBEA8_047E, // s_mov_b64 s[40:41], exec
            0xBE9E_147E, // s_ff1_i32_b64 s30, exec
            0xD760_001F,
            0x0000_3D08, // v_readlane_b32 s31, v8, s30
            0x7D84_101F, // v_cmp_eq_u32 vcc, s31, v8
            0xBEAE_246A, // s_and_saveexec_b64 s[46:47], vcc
            0x8F22_851F, // s_lshl_b32 s34, s31, 5
            place,
            0xDC38_8000,
            0x0A04_0006, // global_load_dwordx4 v[10:13], v6, s[4:5]
            0x7E0C_0280, // v_mov_b32 v6, 0
            0x8AFE_7E2E, // s_andn2_b64 exec, s[46:47], exec
            0xBF89_FFF4, // s_cbranch_execnz to s_ff1_i32_b64
            0xBEFE_0428, // s_mov_b64 exec, s[40:41]
        ];
        rounds.extend(WATERFALL);
        taken_from_the_register(&rounds, 1);
    }
}

/// The same out of scalars that the lanes copied: loaded in either arm of an if/else, and loaded
/// for one of the numbers the lanes hold, in that number's round of a loop, and read after it.
#[test]
fn a_descriptor_the_lanes_copied_out_of_scalars_comes_from_their_register() {
    const COPY: [u32; 5] = [
        0x7E14_0210, // v_mov_b32 v10, s16
        0x7E16_0211, // v_mov_b32 v11, s17
        0x7E18_0212, // v_mov_b32 v12, s18
        0x7E1A_0213, // v_mov_b32 v13, s19
        0xBE90_0380, // s_mov_b32 s16, 0
    ];
    let mut arms = vec![
        0x7D82_0305, // v_cmp_lt_u32 vcc, v5, v1
        0xBEA8_246A, // s_and_saveexec_b64 s[40:41], vcc
        0xBF88_0007, // s_cbranch_execz to the second arm
        0xF408_0402,
        0xFA00_0020, // s_load_dwordx4 s[16:19], s[4:5], 0x20
    ];
    arms.extend(COPY);
    arms.extend([
        0xBEA8_2728, // s_andn2_saveexec_b64 s[40:41], s[40:41]
        0xBF88_0007, // s_cbranch_execz past the second arm
        0xF408_0402,
        0xFA00_0040, // s_load_dwordx4 s[16:19], s[4:5], 0x40
    ]);
    arms.extend(COPY);
    arms.push(0x88FE_287E); // s_or_b64 exec, exec, s[40:41]
    arms.extend(WATERFALL);
    taken_from_the_register(&arms, 2);

    let mut rounds = vec![
        0x3610_0A87, // v_and_b32 v8, 7, v5
        0xBEA8_047E, // s_mov_b64 s[40:41], exec
        0xBE9E_147E, // s_ff1_i32_b64 s30, exec
        0xD760_001F,
        0x0000_3D08, // v_readlane_b32 s31, v8, s30
        0x7D84_101F, // v_cmp_eq_u32 vcc, s31, v8
        0xBEAE_246A, // s_and_saveexec_b64 s[46:47], vcc
        0x8F22_851F, // s_lshl_b32 s34, s31, 5
        0xF408_0402,
        0x4400_0000, // s_load_dwordx4 s[16:19], s[4:5], s34
    ];
    rounds.extend(COPY);
    rounds.extend([
        0x8AFE_7E2E, // s_andn2_b64 exec, s[46:47], exec
        0xBF89_FFF1, // s_cbranch_execnz to s_ff1_i32_b64
        0xBEFE_0428, // s_mov_b64 exec, s[40:41]
    ]);
    rounds.extend(WATERFALL);
    taken_from_the_register(&rounds, 1);
}

/// The registers a lane keeps its descriptor in hold numbers for the lanes of the other arm, which
/// they read as ever. A lane that reads its descriptor's own dword as a number, in the arm or after
/// it, would find the heap slot there: no pairs, and the refusal says where.
#[test]
fn a_descriptors_registers_are_numbers_only_to_other_lanes() {
    let one_arm = |more: &[u32]| {
        let mut arm = vec![
            0x4A14_0507,                     // v_add_nc_u32 v10, v7, v2
            0x4A18_0707,                     // v_add_nc_u32 v12, v7, v3
            0x7D82_0305,                     // v_cmp_lt_u32 vcc, v5, v1
            0xBEA8_246A,                     // s_and_saveexec_b64 s[40:41], vcc
            0xBF88_0013 + more.len() as u32, // s_cbranch_execz past the arm
            0x360C_0EFF,
            0x0000_0060, // v_and_b32 v6, 0x60, v7
            0xDC38_8000,
            0x0A04_0006, // global_load_dwordx4 v[10:13], v6, s[4:5]
        ];
        arm.extend(WATERFALL);
        arm.extend(more);
        arm
    };
    let read = [
        0x3A00_1500, // v_xor_b32 v0, v0, v10
        0x3A00_1900, // v_xor_b32 v0, v0, v12
    ];
    let mut other = one_arm(&[]);
    other.push(0xBEA8_2728); // s_andn2_saveexec_b64 s[40:41], s[40:41]
    other.extend(read);
    other.push(0x88FE_287E); // s_or_b64 exec, exec, s[40:41]
    pairs_on_own_paths(&other, |_, [_, with]| validate(&with.expect("lane pairs")));

    let mut own = one_arm(&read);
    own.push(0xBEFE_0428); // s_mov_b64 exec, s[40:41]
    let mut after = one_arm(&[]);
    after.push(0xBEFE_0428); // s_mov_b64 exec, s[40:41]
    after.extend(read);
    for body in [own, after] {
        pairs_on_own_paths(&body, |_, [_, with]| {
            let Err(ShaderError::Unsupported { what, .. }) = with else {
                panic!("a heap slot read as a number");
            };
            assert_eq!(what, "a per-lane descriptor's dword read as a number");
        });
    }
}

/// `body` behind the lane's number (v5) and four times it (v7), with a buffer at s[6:7].
fn with_a_buffer(body: &[u32]) -> NativeProgram {
    let mut words = LANE_NUMBER.to_vec();
    words.push(0x340E_0A82); // v_lshlrev_b32 v7, 2, v5
    words.extend_from_slice(body);
    let mut native = compute(&words, 0);
    native.layout.push(RootParam {
        root: RootType::Descriptor,
        table_offset_dwords: 0,
        sgprs: 2,
        base_register: 0,
        user_data: 6,
        slot: 2,
    });
    native.used.push(UsedResource {
        kind: ResourceType::Srv,
        root: RootType::Descriptor,
        table_offset_dwords: 0,
        lower_bound: 0,
        stride: 0,
        dwords: 4,
        user_data: 6,
        slot: 2,
    });
    native
}

/// What the `global_load_dword` of a program adds to the start of its buffer.
struct DataLoad {
    /// Each lane on its own path, and the wave's lanes kept together.
    own: Option<ir::Value>,
    held: Option<ir::Value>,
    /// Whether each lane's own goes by what it holds because some skipped the last change.
    by_lane: bool,
    p: ir::Program,
}

impl DataLoad {
    fn of(body: &[u32]) -> DataLoad {
        let native = with_a_buffer(body);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let st = structure::structure(&p).expect("structure");
        let own = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
        let held = own
            .hold_together(&p, &native.layout, native.stage, &st)
            .expect("held together");
        let load =
            |r: &resource::Resources| *r.scalar.iter().find(|s| s.1.param == 2).expect("the load");
        DataLoad {
            own: load(&own).1.dynamic,
            held: load(&held).1.dynamic,
            by_lane: own.by_lane.contains(&load(&own).0),
            p,
        }
    }

    fn inst(&self, name: &str) -> &ir::Inst {
        let mut insts = self.p.blocks.iter().flat_map(|b| &b.insts);
        insts.find(|i| i.name() == name).expect("the instruction")
    }

    /// The load's address register.
    fn register(&self) -> Option<ir::Value> {
        self.inst("global_load_dword").read(ir::Reg::V(6))
    }

    /// The number the first lane gives.
    fn first(&self) -> Option<ir::Value> {
        Some(self.inst("v_readfirstlane_b32").writes[0].1)
    }
}

const LOAD: [u32; 2] = [0xDC30_8000, 0x0006_0006]; // global_load_dword v0, v6, s[6:7]

/// A data load goes by the register with its address where a lane skipped the copy into it, or
/// made the copy in a round of its own. A copy every lane ran is followed. Where lanes on paths of
/// their own are kept together, the first lane's number is that lane's alone too.
#[test]
fn a_data_load_reads_where_each_lane_says() {
    let after = |copy: &[u32]| DataLoad::of(&[copy, &LOAD].concat());
    let load = after(&[0x7E0C_0203]); // v_mov_b32 v6, s3
    assert!(load.own.is_some() && load.own != load.register());
    assert_eq!(load.held, load.own, "every lane runs the copy");
    assert!(!load.by_lane);
    let load = after(&[
        0x7E0C_02C0, // v_mov_b32 v6, 0x40
        0x7D82_0305, // v_cmp_lt_u32 vcc, v5, v1
        0xBEA8_246A, // s_and_saveexec_b64 s[40:41], vcc
        0x7E0C_0203, // v_mov_b32 v6, s3
        0xBEFE_0428, // s_mov_b64 exec, s[40:41]
    ]);
    assert_eq!(load.own, load.register(), "some lanes keep the old address");
    assert_eq!(load.held, load.own, "some lanes keep the old address");
    assert!(load.by_lane);
    let load = after(&[
        0x3610_0A87, // v_and_b32 v8, 7, v5
        0xBEA8_047E, // s_mov_b64 s[40:41], exec
        0xBE9E_147E, // s_ff1_i32_b64 s30, exec
        0xD760_001F,
        0x0000_3D08, // v_readlane_b32 s31, v8, s30
        0x7D84_101F, // v_cmp_eq_u32 vcc, s31, v8
        0xBEAE_246A, // s_and_saveexec_b64 s[46:47], vcc
        0x7E0C_021F, // v_mov_b32 v6, s31
        0x8AFE_7E2E, // s_andn2_b64 exec, s[46:47], exec
        0xBF89_FFF8, // s_cbranch_execnz to s_ff1_i32_b64
        0xBEFE_0428, // s_mov_b64 exec, s[40:41]
    ]);
    assert_eq!(
        load.own,
        load.register(),
        "each lane's address is of its own round"
    );
    assert_eq!(
        load.held, load.own,
        "each lane's address is of its own round"
    );
    assert!(load.by_lane);
    let load = after(&[
        0x7E28_0507, // v_readfirstlane_b32 s20, v7
        0x7E0C_0214, // v_mov_b32 v6, s20
    ]);
    assert!(load.own != load.first());
    assert_eq!(load.held, load.first(), "all read at the first lane's");
}

/// The first lane's number is one for all. Where some lanes skipped the last change of it, a data
/// load at it goes by each lane's own in a waterfall loop alone, which runs the load for the lanes
/// that hold that number. Outside of one the change is followed, as if every lane had made it.
#[test]
fn a_data_load_at_the_first_lanes_number_is_each_lanes_in_a_waterfall_loop_alone() {
    const SKIPPED: [u32; 5] = [
        0x7E10_02C0, // v_mov_b32 v8, 0x40
        0x7D82_0305, // v_cmp_lt_u32 vcc, v5, v1
        0xBEA8_246A, // s_and_saveexec_b64 s[40:41], vcc
        0x7E10_0203, // v_mov_b32 v8, s3
        0xBEFE_0428, // s_mov_b64 exec, s[40:41]
    ];
    let alone = [
        0x7E28_0508, // v_readfirstlane_b32 s20, v8
        0x7E0C_0214, // v_mov_b32 v6, s20
    ];
    let load = DataLoad::of(&[&SKIPPED[..], &alone, &LOAD].concat());
    let change = load
        .p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter_map(|i| i.read(ir::Reg::S(3)))
        .last();
    assert!(change.is_some());
    assert_eq!(load.own, change, "the change is followed");
    assert!(!load.by_lane);
    assert_eq!(
        load.held,
        load.first(),
        "kept together, all read at the first lane's"
    );

    let round = [
        0x7E28_0508, // v_readfirstlane_b32 s20, v8
        0x7D84_1014, // v_cmp_eq_u32 vcc, s20, v8
        0xBEAE_246A, // s_and_saveexec_b64 s[46:47], vcc
        0x7E0C_0214, // v_mov_b32 v6, s20
    ];
    let next = [
        0x89FE_2E7E, // s_xor_b64 exec, exec, s[46:47]
        0xBF89_FFF8, // s_cbranch_execnz to v_readfirstlane_b32
        0xBEFE_0428, // s_mov_b64 exec, s[40:41]
    ];
    let load = DataLoad::of(&[&SKIPPED[..], &round, &LOAD, &next].concat());
    assert_eq!(
        load.own,
        load.inst("v_readfirstlane_b32").read(ir::Reg::V(8)),
        "each lane's own"
    );
    assert!(load.by_lane);
    assert_eq!(
        load.held,
        load.first(),
        "kept together, a round reads at its number"
    );
}

/// Outside EXEC a lane has whatever it last put into the address register, and a buffer in the root
/// signature has no end the card would look at: such a lane reads at the buffer's start.
#[test]
fn a_lane_outside_exec_reads_its_data_at_the_start() {
    let emitted = |body: &[u32]| {
        let native = with_a_buffer(body);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let st = structure::structure(&p).expect("structure");
        let mut res =
            resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
        let io = io::raise(&p, &native).expect("IO");
        with_translation_setting(&lower::TEST_HOST_WAVE32, Some(true), || {
            let emit = |res: &resource::Resources| {
                let shader = super::emit(&EMPTY, &native, &p, &st, &io, res).expect("emit");
                validate(&shader);
                shader.dxil
            };
            let with = emit(&res);
            assert_eq!(res.by_lane.len(), 1);
            res.by_lane.clear();
            with != emit(&res)
        })
    };
    let skipped = [
        0x7E0C_02C0, // v_mov_b32 v6, 0x40
        0x7D82_0305, // v_cmp_lt_u32 vcc, v5, v1
        0xBEA8_246A, // s_and_saveexec_b64 s[40:41], vcc
        0x7E0C_0203, // v_mov_b32 v6, s3
        0xBEFE_0428, // s_mov_b64 exec, s[40:41]
    ];
    assert!(
        !emitted(&[&skipped[..], &LOAD].concat()),
        "every lane is in EXEC"
    );
    let some = [
        0x7D82_0505, // v_cmp_lt_u32 vcc, v5, v2
        0xBEA8_246A, // s_and_saveexec_b64 s[40:41], vcc
    ];
    let all = [0xBEFE_0428]; // s_mov_b64 exec, s[40:41]
    assert!(emitted(&[&skipped[..], &some, &LOAD, &all].concat()));
}
