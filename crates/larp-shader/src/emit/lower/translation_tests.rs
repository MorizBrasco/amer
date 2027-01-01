// SPDX-License-Identifier: GPL-3.0-or-later
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
//! Instruction lowering checks using the image-load fixture's root constants and UAV sink.

use super::int_image_load_tests::{
    dxil_names, dxil_records, emit_image_load_cs, emit_program, image_program, s_mov_b32, vop1,
    vop2, vop3,
};
use crate::emit::validator::Validator;
use crate::ir;
use crate::native::{HwStage, StageIo};

// Evaluate the short, straight-line expressions emitted by the helpers
// below. LLVM operand IDs count back from the next value. Keep raw bits so
// sign, NaN payload and the two zeros are observable without a GPU.
pub(super) fn scalar_bits(build: impl FnOnce(&mut super::Shader, usize) -> super::V) -> u32 {
    let mut shader = super::Shader::new(false);
    let c = shader.entry;
    let result = build(&mut shader, c);
    shader.m.terminate(c, super::Term::Ret);
    let mut values = Vec::<u32>::new();
    let mut constants = 0;
    dxil_records(&shader.m.write(), |block, code, ops| {
        let read = |i: usize| values[values.len() - ops[i] as usize];
        let f = |i| f32::from_bits(read(i));
        let bits = match (block, code) {
            (11, 4) => {
                let n = (ops[0] >> 1) as u32;
                if ops[0] & 1 == 0 { n } else { n.wrapping_neg() }
            }
            (11, 6) => ops[0] as u32,
            (12, 1) => {
                constants = values.len();
                return;
            }
            (12, 2) if ops[2] == super::Bin::Sub as u64 => (f(0) - f(1)).to_bits(),
            (12, 2) if ops[2] == super::Bin::Add as u64 => (f(0) + f(1)).to_bits(),
            (12, 2) if ops[2] == super::Bin::Mul as u64 => (f(0) * f(1)).to_bits(),
            (12, 2) if ops[2] == super::Bin::And as u64 => read(0) & read(1),
            (12, 3) if ops[2] == super::Cast::Bitcast as u64 => read(0),
            (12, 3) if ops[2] == super::Cast::UiToFp as u64 => (read(0) as f32).to_bits(),
            (12, 3) if ops[2] == super::Cast::FpToUi as u64 => f(0) as u32,
            (12, 28) if ops[2] == u64::from(super::pred::OLE) => u32::from(f(0) <= f(1)),
            (12, 28) if ops[2] == u64::from(super::pred::OGE) => u32::from(f(0) >= f(1)),
            (12, 28) if ops[2] == u64::from(super::pred::NE) => u32::from(read(0) != read(1)),
            (12, 28) if ops[2] == u64::from(super::pred::EQ) => u32::from(read(0) == read(1)),
            (12, 29) => read(usize::from(read(2) == 0)),
            (12, 34) if read(4) == 27 => f(5).floor().to_bits(),
            (12, 34) if read(4) == 7 => f(5).clamp(0.0, 1.0).to_bits(),
            (12, 10) => return,
            (12, _) => panic!("unexpected scalar instruction {code}: {ops:?}"),
            _ => return,
        };
        values.push(bits);
    });
    match result {
        super::V::Inst(i) => values[constants + i as usize],
        super::V::Const(i) => values[i as usize],
        _ => unreachable!(),
    }
}

#[test]
fn water_fallback_uses_the_guided_taps_ray_flag() {
    for (id, accepted) in [
        (0, 1),
        (0x1fff_ffff, 1),
        (0x2000_0000, 0),
        (0x2000_0001, 0),
        (0xdfff_ffff, 1),
        (0xffff_ffff, 0),
    ] {
        let actual = scalar_bits(|s, c| {
            let id = s.m.i32(id);
            super::water_ray_accepted(s, c, id)
        });
        assert_eq!(actual, accepted, "ray ID {id:#x}");
    }
}

#[test]
fn heap_load_kind_guards_raw_and_constant_reads_on_radeon() {
    use crate::emit::{SLOT_STRIDE_CBV, VIEW_INTEGER, VIEW_SIGNED, VIEW_STRIDE_BITS};
    for (amd, word, expected) in [
        (true, 0, (0, 0)),
        (true, SLOT_STRIDE_CBV, (0, 1)),
        (true, 1, (1, 0)),
        (true, 2048, (1, 0)),
        (true, VIEW_INTEGER | VIEW_SIGNED | 4, (1, 0)),
        (false, 0, (0, 1)),
        (false, 16, (1, 0)),
    ] {
        let evaluate = |cbv: bool| {
            scalar_bits(|s, c| {
                let word = s.m.i32(word);
                let mask = s.m.i32(VIEW_STRIDE_BITS);
                let stride = s.m.bin(c, super::Bin::And, word, mask);
                let (raw, marker) = super::heap_load_kind(s, c, stride, amd);
                if cbv {
                    s.m.cmp(c, super::pred::EQ, stride, marker)
                } else {
                    raw
                }
            })
        };
        assert_eq!((evaluate(false), evaluate(true)), expected, "amd={amd}, word={word:#x}");
    }
}

#[test]
fn explicit_format_buffer_loads_use_the_raw_heap_guard() {
    use crate::emit::SLOT_STRIDE_CBV;
    // GFX10 format 1 is R8_UNORM. A four-channel read also synthesizes
    // alpha, so the guard must cover conversion as well as the raw read.
    assert!(super::raw_buffer_handle(true, Some(1)));
    assert!(super::raw_buffer_handle(false, None));
    assert!(!super::raw_buffer_handle(true, None));

    for (stride, active, expected) in [
        (0, None, 0),
        (SLOT_STRIDE_CBV, None, 0),
        (1, None, 1),
        (4, Some(false), 0),
        (4, Some(true), 1),
        (0, Some(true), 0),
        (SLOT_STRIDE_CBV, Some(true), 0),
    ] {
        let actual = scalar_bits(|s, c| {
            let stride = s.m.i32(stride);
            let active = active.map(|enabled| {
                let flag = s.m.i32(u32::from(enabled));
                let zero = s.m.i32(0);
                s.m.cmp(c, super::pred::NE, flag, zero)
            });
            super::raw_heap_load_guard(s, c, stride, active)
        });
        assert_eq!(actual, expected, "stride={stride}, active={active:?}");
    }
}

#[test]
fn round_rpi_handles_both_sides_of_ties_and_large_odd_integers() {
    for x in [
        -8_388_609.0f32,
        -1.5,
        -0.5,
        0.5,
        1.5,
        8_388_609.0,
        16_777_215.0,
    ] {
        for a in [x.next_down(), x, x.next_up()] {
            let bits = scalar_bits(|s, c| {
                let input = s.m.f32(a.to_bits());
                super::round_rpi(s, c, input)
            });
            assert_eq!(
                f32::from_bits(bits) as i32,
                (f64::from(a) + 0.5).floor() as i32,
                "{a}"
            );
        }
    }
}

#[test]
fn move_and_select_modifiers_match_integer_masks() {
    // v_mov_b32 v0, -abs(v1) must clear the sign before flipping it.
    let [lo, hi] = vop3(0x181, 0, 257, 0, 0);
    let mov = emit_image_load_cs(&[lo | 1 << 8, hi | 1 << 29]);
    let [a0, a1] = vop3(0x11b, 6, 257, 255, 0);
    let [x0, x1] = vop3(0x11d, 0, 262, 255, 0);
    let masks = emit_image_load_cs(&[a0, a1, 0x7fff_ffff, x0, x1, 0x8000_0000]);
    assert!(mov == masks, "modified move differs from AND then XOR");

    // v_cndmask_b32 v0, -v1, abs(v2), vcc. The mask is a separate operand.
    let cmp = 0x7c00_0000 | 0xc2 << 17 | 3 << 9 | 128;
    let [lo, hi] = vop3(0x101, 0, 257, 258, 106);
    let selected = emit_image_load_cs(&[cmp, lo | 2 << 8, hi | 1 << 29]);
    let [x0, x1] = vop3(0x11d, 6, 257, 255, 0);
    let [a0, a1] = vop3(0x11b, 7, 258, 255, 0);
    let masks = emit_image_load_cs(&[
        cmp,
        x0,
        x1,
        0x8000_0000,
        a0,
        a1,
        0x7fff_ffff,
        vop2(1, 0, 7, 262),
    ]);
    assert!(
        selected == masks,
        "select modified the wrong arm or used float arithmetic"
    );
}

#[test]
fn modifiers_follow_sdwa_and_dpp_and_keep_output_clamp() {
    // v_mov_b32 v0, -v1 with either SDWA (high word) or DPP (quad permutation).
    // The same selection followed by a separate XOR must give the same DXIL.
    for (src, ext) in [
        (0xf9, 5 << 16 | 6 << 8 | 1),
        (0xfa, 0xff00_0000 | 0xb1 << 8 | 1),
    ] {
        let mov = emit_image_load_cs(&[vop1(1, 0, src), ext | 1 << 20]);
        let [x0, x1] = vop3(0x11d, 0, 262, 255, 0);
        let masks = emit_image_load_cs(&[vop1(1, 6, src), ext, x0, x1, 0x8000_0000]);
        assert!(mov == masks, "wrong modifier order on src0 {src:#x}");
    }

    let cmp = 0x7c00_0000 | 0xc2 << 17 | 3 << 9 | 128;
    let [lo, hi] = vop3(0x101, 0, 257, 258, 106);
    let clamped = emit_image_load_cs(&[cmp, lo | 1 << 15, hi | 1 << 29]);
    assert!(dxil_names(&clamped).iter().any(|n| n == "dx.op.unary.f32"));
}

// hodenbaer's cube-gradient regression from #1498 (8ebc2323).
#[test]
fn cube_gradient_sampling_clamps_the_level_only_for_image_sample_d_cl() {
    // Track the explicit LOD operand of SampleLevel through the generated DXIL.
    // A maximum of the two gradients already exists in both variants.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Value {
        Other,
        Bits(u64),
        Log,
        Clamped,
    }
    let mut validator = Validator::default_path().map(|path| Validator::load(Some(&path)).unwrap());
    for (a16, clamp) in [(false, false), (true, false), (false, true), (true, true)] {
        // The last address carries a distinctive 2.5 minimum, in v8 or
        // the upper half of v4 beside face zero for packed coordinates.
        let mut body: Vec<_> = (12..16).map(|s| s_mov_b32(s, 128)).collect();
        let minimum = 2.5f32.to_bits();
        if a16 {
            body.extend([vop1(1, 4, 255), 0x4100_0000]);
        } else {
            body.extend((0..3).map(|i| vop1(1, 5 + i, u16::from(i))));
            body.extend([vop1(1, 8, 255), minimum]);
        }
        let op = if clamp { 0x23 } else { 0x22 };
        body.extend([
            0x3c << 26 | op << 18 | 1 << 8 | 3 << 3,
            u32::from(a16) << 30 | 3 << 21 | 4 << 16 | 1,
        ]);
        let mut native = image_program(&body);
        native.vgprs = 12;
        let p = ir::build(&native.code, false, native.vgprs).unwrap();
        let mut dxil = emit_program(&native, &p);
        let mut values = Vec::new();
        let mut level = None;
        dxil_records(&dxil, |block, code, ops| {
            if level.is_some() {
                return;
            }
            let read = |i: usize| values[values.len() - ops[i] as usize];
            let value = match (block, code) {
                (11, 4) => Value::Bits(ops[0] >> 1),
                (11, 6) => Value::Bits(ops[0]),
                (11, 3 | 7) => Value::Other,
                (12, 1 | 10 | 11) => return,
                // With constant folding off, the high half is unpacked in DXIL.
                (12, 2) => match (ops[2], read(0), read(1)) {
                    (op, Value::Bits(x), Value::Bits(n)) if op == super::Bin::LShr as u64 => {
                        Value::Bits(x >> (n & 31))
                    }
                    (op, Value::Bits(x), Value::Bits(y)) if op == super::Bin::And as u64 => {
                        Value::Bits(x & y)
                    }
                    _ => Value::Other,
                },
                (12, 3) if ops[2] == super::Cast::Bitcast as u64 => read(0),
                (12, 34) => match read(4) {
                    Value::Bits(23) => Value::Log,
                    Value::Bits(131) if read(5) == Value::Bits(0x4100) => {
                        Value::Bits(minimum.into())
                    }
                    Value::Bits(35) if read(5) == Value::Log => {
                        assert_eq!(read(6), Value::Bits(minimum.into()), "a16={a16}");
                        Value::Clamped
                    }
                    Value::Bits(62) => {
                        level = Some(read(ops.len() - 1));
                        return;
                    }
                    _ => Value::Other,
                },
                (12, _) => Value::Other,
                _ => return,
            };
            values.push(value);
        });
        let expected = if clamp { Value::Clamped } else { Value::Log };
        assert_eq!(level, Some(expected), "a16={a16}, clamp={clamp}");
        if let Some(v) = &mut validator {
            v.validate(&mut dxil).expect("cube gradient DXIL");
        }
    }
}

#[test]
fn array_lod_reads_only_spatial_vgprs() {
    use crate::gfx10::{Fields, Operand};

    let mut validator = Validator::default_path().map(|path| Validator::load(Some(&path)).unwrap());
    for (dim, a16, count) in [(4, false, 1), (5, false, 2), (4, true, 1), (5, true, 1)] {
        // End exactly at v255. A phantom array slice would make IR
        // construction reject the query before the emitter can see it.
        let first = (256_u16 - u16::from(count)) as u8;
        let mut body: Vec<_> = (12..16).map(|s| s_mov_b32(s, 128)).collect();
        for i in 0..count {
            body.push(vop1(0x001, first + i, u16::from(i)));
        }
        body.extend([
            0x3c << 26 | 0x60 << 18 | 1 << 8 | dim << 3,
            u32::from(a16) << 30 | 3 << 21 | 4 << 16 | u32::from(first),
        ]);
        let mut native = image_program(&body);
        native.vgprs = 256;
        native.stage = HwStage::Ps;
        native.io = StageIo::Ps {
            inputs: vec![],
            input_addr: 0,
            db_shader_control: 0,
            cb_shader_mask: 0,
            patches: vec![],
        };
        let p = ir::build(&native.code, false, native.vgprs).unwrap();
        let lod = p.blocks[0]
            .insts
            .iter()
            .find(|i| i.name() == "image_get_lod")
            .unwrap();
        let Fields::Image { addr, .. } = &lod.fields else {
            unreachable!()
        };
        assert!(matches!(addr.as_slice(), [Operand::Vector { reg, dwords }]
            if *reg == first && *dwords == count));
        let mut dxil = emit_program(&native, &p);
        assert!(
            dxil_names(&dxil)
                .iter()
                .any(|n| n == "dx.op.calculateLOD.f32")
        );
        if let Some(v) = &mut validator {
            v.validate(&mut dxil).expect("array LOD DXIL");
        }
    }
}

/// `LARP_FP16_FULL`: a native-half `v_add_f16` / `v_pk_add_f16` declares native low
/// precision in the container's `SFI0` features (bit 18), and the widened one does not.
/// (The comparison of the two kinds' results on a GPU is `buffer_tests` on our line;
/// VODKA has no such harness.)
#[test]
fn native_fp16_add_declares_low_precision() {
    use crate::dxbc::{Container, FourCC};

    fn feature_enabled(dxil: &[u8]) -> bool {
        let container = Container::parse(dxil).unwrap();
        let features = container.part(FourCC::SFI0).unwrap();
        u64::from_le_bytes(features.data.try_into().unwrap()) & 0x4_0000 != 0
    }

    fn emit(body: &[u32], wave64: bool) -> Vec<u8> {
        let mut native = image_program(body);
        native.wave64 = wave64;
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        emit_program(&native, &p)
    }

    // v_cvt_f16_f32 v6, v1; v_add_f16 v0, v6, v6
    let scalar = [vop1(0x00a, 6, 256 + 1), vop2(0x32, 0, 6, 256 + 6)];
    // v_cvt_f16_f32 v6, v1; v_pk_add_f16 v0, v6, v6 op_sel_hi:[1,1]
    let packed = [vop1(0x00a, 6, 256 + 1), 0xcc0f_0000, 0x1802_0d06];
    for body in [&scalar[..], &packed[..]] {
        for (wave64, host_wave32) in [(false, true), (true, true), (true, false)] {
            let old_wave = super::TEST_HOST_WAVE32.replace(Some(host_wave32));
            let old_fp16 = super::TEST_NATIVE_FP16.replace(Some(false));
            let software = emit(body, wave64);
            super::TEST_NATIVE_FP16.set(Some(true));
            let mut hardware = emit(body, wave64);
            super::TEST_NATIVE_FP16.set(old_fp16);
            super::TEST_HOST_WAVE32.set(old_wave);

            assert!(!feature_enabled(&software));
            assert!(feature_enabled(&hardware));

            if let Some(path) = Validator::default_path() {
                let mut validator = Validator::load(Some(&path)).expect("load DXIL validator");
                validator.validate(&mut hardware).expect("validate native FP16");
            }
        }
    }
}

/// `LARP_IEEE_MUL` changes the lowering of a dynamic `v_mul_legacy_f32` only when asked
/// (and by it the legacy multiply is `v_mul_f32`'s product).
#[test]
fn ieee_mul_changes_a_dynamic_legacy_multiply_only_when_asked() {
    // v_mul_legacy_f32 v0, v1, v2 and v_mul_f32 v0, v1, v2
    let legacy = [vop2(0x07, 0, 2, 256 + 1)];
    let plain = [vop2(0x08, 0, 2, 256 + 1)];
    let was = super::set_test_ieee_mul(Some(false));
    let legacy_off = emit_image_load_cs(&legacy);
    let plain_off = emit_image_load_cs(&plain);
    super::set_test_ieee_mul(Some(true));
    let legacy_on = emit_image_load_cs(&legacy);
    let plain_on = emit_image_load_cs(&plain);
    super::set_test_ieee_mul(was);
    // Hustler (from VODKA): FAST_MUL_LEGACY, on by default, already makes the plain product
    // where it can prove both factors finite, as it does for these image-loaded factors;
    // only where the default lowering still guards zero does the switch change it.
    if legacy_off != plain_off {
        assert_ne!(legacy_off, legacy_on, "LARP_IEEE_MUL must change v_mul_legacy_f32");
    }
    assert_eq!(plain_off, plain_on, "LARP_IEEE_MUL must not change v_mul_f32");
    assert_eq!(legacy_on, plain_on, "the legacy multiply is the plain product");
}

/// 0 times infinity is 0 in a denoiser, the final gather and a decal, where a product of two reads is the card's own in any other program;
/// and nothing there is marked `fast`. (`by_hash::FINITE_PRODUCTS`.)
#[test]
fn the_products_of_the_denoisers_stay_finite() {
    let of = |hash, word| {
        let _lowering = crate::emit::by_hash::enter_lowering(crate::emit::by_hash::lowering_of(hash));
        emit_image_load_cs(&[word])
    };
    // v_mul_legacy_f32 v0, v2, v1 and v_mul_f32 v0, v2, v1
    let (legacy, plain) = (vop2(0x07, 0, 2, 256 + 1), vop2(0x08, 0, 2, 256 + 1));
    // (function block: comparisons, and products with flags)
    let kept = |dxil: &[u8]| {
        let (mut compares, mut fast) = (0, 0);
        dxil_records(dxil, |block, code, ops| match (block, code) {
            (12, 28) => compares += 1,
            (12, 2) if ops.len() > 3 => fast += 1,
            _ => {}
        });
        (compares, fast)
    };
    for hash in [0, 0x2dc3_64df_5d32_78b9] {
        assert_eq!(kept(&of(hash, legacy)), (0, 1), "{hash:016x}");
        assert_eq!(kept(&of(hash, plain)), (0, 1), "{hash:016x}");
    }
    for hash in [0x0ea6_fac3_8d09_6770, 0x2dc3_64df_5d32_78b8, 0xb968_8048_2a17_f632] {
        assert_eq!(kept(&of(hash, legacy)), (2, 0), "{hash:016x}");
        assert_eq!(kept(&of(hash, plain)), (0, 0), "{hash:016x}");
    }
}

/// A root, or a reciprocal, that has no finite answer is 0 in the two decal programs, and the card's own in any other. (`by_hash::FINITE_DECALS`.)
#[test]
fn the_roots_of_the_decals_stay_finite() {
    let of = |hash, op| {
        let _lowering = crate::emit::by_hash::enter_lowering(crate::emit::by_hash::lowering_of(hash));
        // (op) v0, v1
        emit_image_load_cs(&[vop1(op, 0, 256 + 1)])
    };
    // (function block: comparisons, and choices)
    let guards = |dxil: &[u8]| {
        let (mut compares, mut choices) = (0, 0);
        dxil_records(dxil, |block, code, _| match (block, code) {
            (12, 28) => compares += 1,
            (12, 29) => choices += 1,
            _ => {}
        });
        (compares, choices)
    };
    let (rcp, rcp_iflag, rsq, sqrt, exp) = (0x2a, 0x2b, 0x2e, 0x33, 0x25);
    let (tiles, surface) = (0xb968_8048_2a17_f632, 0xc418_3d3c_bee2_8e8e);
    for (hash, guarded) in [(0, &[][..]), (tiles, &[rsq, sqrt]), (surface, &[rcp, rcp_iflag, rsq, sqrt]), (surface + 1, &[])] {
        for op in [rcp, rcp_iflag, rsq, sqrt, exp] {
            // (A root is of what is above 0. Of 0 a reciprocal is infinite, which needs no comparison.)
            let want = if guarded.contains(&op) { (u32::from([rsq, sqrt].contains(&op)), 1) } else { (0, 0) };
            assert_eq!(guards(&of(hash, op)), want, "{hash:016x}: {op:#x}");
        }
    }
    if let Some(path) = Validator::default_path() {
        let mut validator = Validator::load(Some(&path)).expect("load DXIL validator");
        for op in [rcp, rsq, sqrt] {
            validator.validate(&mut of(surface, op)).expect("DXIL that is valid");
        }
    }
}

/// A loop whose end is in the data is left after 4,096 rounds, and in the programs of fire and sparks sooner. (`by_hash::rounds`.)
#[test]
fn the_loops_of_fire_and_sparks_are_left_sooner() {
    // v_readfirstlane_b32 s40, v1; again: s_lshr_b32 s40, s40, 1; s_cbranch_scc1 again; v_mov_b32 v0, s40
    let body = [vop1(0x002, 40, 256 + 1), 0x9028_8128, 0xbf85_fffe, vop1(0x001, 0, 40)];
    let of = |hash| {
        let _current = crate::emit::by_hash::enter_hash(hash);
        emit_image_load_cs(&body)
    };
    let [any, fire, sparks, beside] = [0, 0x2e92_491c_2ae5_472b, 0x18d9_57e6_2926_ed3e, 0x2e92_491c_2ae5_472a].map(of);
    let has = |dxil: &[u8], number: u64| {
        let mut found = false;
        dxil_records(dxil, |block, code, ops| found |= (block, code) == (11, 4) && ops[0] == number << 1);
        found
    };
    assert_eq!([(&any, 4096), (&fire, 64), (&sparks, 256)].map(|(dxil, limit)| has(dxil, limit)), [true; 3]);
    assert!(!has(&fire, 4096) && !has(&sparks, 4096));
    assert_eq!(any, beside);
}

/// `LARP_F16_RTZ_NATIVE` changes `v_cvt_pkrtz_f16_f32` (the host's own conversion
/// with the NaN payload put back) only when asked.
#[test]
fn f16_rtz_native_changes_the_toward_zero_conversion_only_when_asked() {
    // v_cvt_pkrtz_f16_f32 v0, v1, v2 and v_cvt_f16_f32 v0, v1 (to nearest)
    let toward_zero = [vop2(0x2f, 0, 2, 256 + 1)];
    let nearest = [vop1(0x00a, 0, 256 + 1)];
    let was = super::set_test_f16_rtz_native(Some(false));
    let toward_zero_off = emit_image_load_cs(&toward_zero);
    let nearest_off = emit_image_load_cs(&nearest);
    super::set_test_f16_rtz_native(Some(true));
    let toward_zero_on = emit_image_load_cs(&toward_zero);
    let nearest_on = emit_image_load_cs(&nearest);
    super::set_test_f16_rtz_native(was);
    assert_ne!(toward_zero_off, toward_zero_on, "the switch changes nothing");
    assert_eq!(nearest_off, nearest_on, "a conversion to nearest is not touched");
}
