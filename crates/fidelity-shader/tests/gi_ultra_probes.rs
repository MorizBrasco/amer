// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Legend[FAC] (FiXaFAiL)
// Provenance: LEGEND-FAC-ORIG-2026
// Repository: https://github.com/fixafail/Legend
// Community:  https://fluxer.fixafail.dev/
// Adapted for Fidelity on 2026-12-20 from Legend c85b4d8. The tests below
// decode the patch and check its integer arithmetic on the CPU.

use fidelity_shader::gfx10::{self, Fields, Instruction, Operand};

// Load the actual entries without exposing the private translator table.
struct Code {
    len: usize,
    fnv: u64,
    from: usize,
    to: usize,
    every_host: bool,
    words: &'static [u32],
}

const RULES: &[Code] = include!("../src/emit/by_hash/gi_ultra_probes.rs");
const PROBES: u64 = 0xcd23_0f7c_c5d9_725e; // b538852f58c99307
const RAYS: u64 = 0x8631_d364_a1b0_2e46; // 39f0e9aeb156a61c

// Only the replaced instructions are needed. Leave nops between them,
// with a terminator directly after the last in-place edit.
fn decode(fnv: u64) -> Vec<Instruction> {
    let rules: Vec<_> = RULES.iter().filter(|r| r.fnv == fnv).collect();
    let (len, resume, end, count) = if fnv == PROBES {
        (488_960, 0x34c, 0x674, 6)
    } else {
        (333_760, 0xc68, 0xc68, 2)
    };
    assert_eq!(rules.len(), count);
    let tail = rules.last().unwrap();
    assert_eq!(tail.from, len);
    let mut code = vec![0xBF80_0000u32; tail.to / 4];
    code[end / 4] = 0xBF81_0000;
    for r in rules {
        assert!(r.every_host && r.len == len && (r.from | r.to).is_multiple_of(4));
        assert!(r.from + 4 * r.words.len() <= r.to);
        code[r.from / 4..][..r.words.len()].copy_from_slice(r.words);
    }
    let bytes: Vec<u8> = code.into_iter().flat_map(u32::to_le_bytes).collect();
    let program = fidelity_shader::ir::build(&bytes, fnv == PROBES, 40).unwrap();
    // Check that the far jumps reach the appended code and return to
    // exactly the first instruction after the original span.
    let blocks = &program.blocks;
    let jump = |b: usize| match blocks[b].exit {
        fidelity_shader::ir::Exit::Jump(t) => blocks[t].offset,
        e => panic!("expected a direct jump, got {e:?}"),
    };
    assert_eq!(jump(0), len);
    assert_eq!(jump(blocks.len() - 1), resume);
    gfx10::decode(&bytes).unwrap()
}

#[test]
fn both_depth_reads_use_the_block_and_both_searches_check_ownership() {
    let code = decode(PROBES);
    let at = |pc| code.iter().find(|i| i.offset == pc).unwrap().text(true);
    assert_eq!(
        at(0x77610),
        "image_load v10, v[26:27], s[8:15] dim:SQ_RSRC_IMG_2D unorm"
    );
    assert_eq!(
        at(0x5c0),
        "image_load v10, v[26:27], s[24:31] dim:SQ_RSRC_IMG_2D unorm"
    );
    assert_eq!(
        at(0x5dc),
        "image_load v11, v[26:27], s[32:39] dim:SQ_RSRC_IMG_2D unorm"
    );
    assert_eq!(at(0x65c), "v_cndmask_b32 v13, 0, v28, vcc");
    assert_eq!(at(0x66c), "v_cndmask_b32 v14, 0, v29, vcc");
}

// Follow just one lane of the appended coordinate code. Its inputs are
// the cell, size and a synthetic map texel in place of the image load.
// Each compare's scalar lane mask therefore needs only one bit.
fn lane(code: &[Instruction], wave64: bool, size: u32, [x, y]: [u32; 2], texel: u32) -> [u32; 33] {
    let mut s = [0u32; 75];
    let mut v = [0u32; 33];
    (s[30], s[58], s[59], s[74]) = (size, x, y, size);
    (v[0], v[1], v[8], v[11]) = (x, y, x * size, y * size);
    let mut scc = false;
    let mut next = 0;
    for i in code {
        if i.offset < next {
            continue;
        }
        let read = |reg| match reg {
            Operand::Scalar { code, .. } => s[code as usize],
            Operand::Vector { reg, .. } => v[reg as usize],
            Operand::Const(n @ 128..=192) => u32::from(n - 128),
            Operand::Literal(n) => n,
            other => panic!("{other:?}"),
        };
        let name = i.name().unwrap();
        let (dst, src, sdwa) = match i.fields(wave64) {
            Fields::Sop { dst, src, .. } => (dst, src, None),
            Fields::Valu(a) => (a.dst, a.src, a.sdwa),
            Fields::Image { .. } => {
                v[10] = texel;
                continue;
            }
            Fields::Smem { .. } => continue,
            Fields::Sopp { imm } => {
                if name == "s_cbranch_scc0" && !scc {
                    next = i.offset + 4 + 4 * usize::from(imm);
                }
                continue;
            }
            other => panic!("{other:?}"),
        };
        let a = |n: usize| read(src[n]);
        let value = match name {
            "s_cmp_eq_u32" => {
                scc = a(0) == a(1);
                continue;
            }
            "s_cselect_b32" => a(usize::from(!scc)),
            "v_mov_b32" => a(0),
            "v_lshrrev_b32" => a(1) >> a(0),
            "v_lshlrev_b32" => a(1) << a(0),
            "v_lshl_or_b32" => (a(0) << a(1)) | a(2),
            "v_and_b32" => a(0) & a(1),
            "v_cmp_eq_u32" => u32::from(a(0) == a(1)),
            "v_cndmask_b32" => a(usize::from(a(2) != 0)),
            "v_add_nc_u32" => a(0) + ((a(1) >> (8 * sdwa.unwrap().src_sel[1])) & 255),
            "v_nop" | "v_sub_f32" | "v_cmp_neq_f32" | "v_rcp_f32" | "v_mul_f32" => continue,
            _ => panic!("unexpected instruction {}", i.text(wave64)),
        };
        match dst.unwrap() {
            Operand::Scalar { code, .. } => s[code as usize] = value,
            Operand::Vector { reg, .. } => v[reg as usize] = value,
            other => panic!("{other:?}"),
        }
    }
    v
}

#[test]
fn a_probe_stays_inside_its_cell_and_the_rays_read_the_same_block() {
    let tail = |fnv| {
        let r = RULES.iter().rfind(|r| r.fnv == fnv).unwrap();
        decode(fnv)
            .into_iter()
            // Exclude the five words of the return jump, checked in decode().
            .filter(|i| (r.from..r.to - 20).contains(&i.offset))
            .collect::<Vec<_>>()
    };
    let probes = tail(PROBES);
    let rays = tail(RAYS);
    for size in [8, 16, 32] {
        for cell in [[0, 0], [1, 0], [0, 1], [1, 1], [213, 119], [331, 137]] {
            let block = cell.map(|c| if size == 8 { c / 2 } else { c });
            assert_eq!(lane(&rays, false, size, cell, 0)[6..8], block);
            // Every pixel in a 16x16 block, plus empty sky (0xff).
            for p in (0u32..256).chain([u32::MAX]) {
                let x = p & 15;
                let y = (p >> 4) & 15;
                let bytes = if p == u32::MAX {
                    [255; 4]
                } else {
                    [x, y, 15 - y, 15 - x]
                };
                let word = u32::from_be_bytes(bytes.map(|b| b as u8));
                let v = lane(&probes, true, size, cell, word);
                assert_eq!(v[26..28], block);
                for (k, pair) in bytes.chunks_exact(2).enumerate() {
                    let pos = [0, 1]
                        .map(|i| cell[i] * size + if size == 8 { pair[i] % 8 } else { pair[i] });
                    let own = size != 8 || (0..2).all(|i| pair[i] / 8 == cell[i] % 2);
                    assert_eq!(v[6 + 2 * k..8 + 2 * k], pos);
                    assert_eq!(v[28 + k], u32::from(own));
                }
            }
        }
    }
}
