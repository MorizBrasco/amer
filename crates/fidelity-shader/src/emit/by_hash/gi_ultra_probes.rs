// The entries of by_hash::GI_ULTRA_PROBES. Ported to Fidelity on 2026-12-20.
// Legend c85b4d8d87575781b10bf48601624eb8247d3aa3. Shader words unchanged.
// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Legend[FAC] (FiXaFAiL)
// Provenance: LEGEND-FAC-ORIG-2026
// Repository: https://github.com/fixafail/Legend
// Community:  https://fluxer.fixafail.dev/
// Original Legend[FAC] source file. Reuse under GPL-3.0-or-later;
// please preserve attribution to Legend[FAC] (FiXaFAiL) in derived works.
//
// Each of the two matching programs includes its selected entries in its
// translation cache key via `crate::emit::rules_for`. Fidelity applies both
// rules automatically. The 8-pixel check is inside the shader.
//
// GI Ultra (`global_illumination_quality` ultra) puts a screen probe on every 8 x 8 pixels. The title's
// quality levels on the console stop at 16 x 16, and two of its programs read maps made for blocks of 16 x 16
// pixels (CS_DepthProcessingHBO: the place of the nearest and of the farthest pixel of each block, and the two
// depths) by the number of the probe's cell. At 16 pixels that is the block's number; for wider cells the title
// makes maps of their own (CS_ScreenProbes_DownsampleDepthCoordMinMaxBuffer). At 8 pixels it is not: the cells
// of the image's upper left quarter take the pixels and depths of other places, and the others read outside of
// the map, which gives 0. Measured on an image of 1712 x 960, 214 x 120 cells: every even cell outside of the
// quarter (9,422 of 9,422 with a probe) had its probe on its corner pixel, without the jitter; in the quarter
// 2,370 probes lay outside of their cell, some 255 pixels away. A tile of 16 x 16 cells then had up to 382
// probes where its part of the ray list holds the rays of 256, and up to 1,664 rays of a tile were written over
// the next one's or were never traced: their results are what the memory held before (bright patches).
//
// The rules read the maps by the block the cell is in (the cell's number halved, for cells of 8 pixels alone).
// A block is four cells then. The cell that has the nearest or the farthest pixel may put its probe there, as at
// 16 pixels; for the others the place is folded into their own cell (its low three bits) and the search for a
// depth that no neighbour has (0x598-0x990) leaves them where they are. So a probe is always inside its cell, as
// the rest of the probes' programs take it to be, and a tile never has more than 256. Cells of other sizes keep
// every value the title's code gives them.
//
// Neither program has room for that, so each gets a stretch behind its end, reached and left by the far jump
// the title's compiler writes (`gfx10::far_jump`). The registers it uses hold nothing there: no instruction
// before names them, none after reads them before writing them, and no branch leads back.
&[
    // b538852f58c99307, CS_ScreenProbes_ActivateProbes (64-lane waves). `v0, v1` is the cell, `s74` its size,
    // `v8, v11 = s74 * v0, v1`; `v10` becomes the block's two places, bytes y, x of the farthest pixel and
    // y, x of the nearest, and `v7, v6` and `v9, v8` the pixels they name (0x324-0x344).
    Code {
        len: 488960,
        fnv: 0xcd23_0f7c_c5d9_725e,
        from: 0x2f8,
        to: 0x34c,
        every_host: true,
        words: &[
            0xBEB0_1F00, // 2f8 s_getpc_b64 s[48:49]
            0x8030_FF30, 0x0007_7304, // 2fc s_add_u32 s48, s48, 0x77304: to 0x77600
            0x8231_8031, // 304 s_addc_u32 s49, s49, 0
            0xBE80_2030, // 308 s_setpc_b64 s[48:49]
        ],
    },
    // The two depths, of the nearest pixel and of the farthest.
    Code {
        len: 488960,
        fnv: 0xcd23_0f7c_c5d9_725e,
        from: 0x5c0,
        to: 0x5c8,
        every_host: true,
        words: &[
            0xF000_1108, 0x0006_0A1A, // 5c0 image_load v10, v[26:27] (v[0:1]), s[24:31]
        ],
    },
    Code {
        len: 488960,
        fnv: 0xcd23_0f7c_c5d9_725e,
        from: 0x5dc,
        to: 0x5e4,
        every_host: true,
        words: &[
            0xF000_1108, 0x0008_0B1A, // 5dc image_load v11, v[26:27] (v[0:1]), s[32:39]
        ],
    },
    // Whether the nearest (the farthest) depth is missing in the cell: never, where the pixel is not the
    // cell's. Every use takes the value as zero or not.
    Code {
        len: 488960,
        fnv: 0xcd23_0f7c_c5d9_725e,
        from: 0x65c,
        to: 0x664,
        every_host: true,
        words: &[
            0x021A_3880, // 65c v_cndmask_b32 v13, 0, v28 (1), vcc
        ],
    },
    Code {
        len: 488960,
        fnv: 0xcd23_0f7c_c5d9_725e,
        from: 0x66c,
        to: 0x674,
        every_host: true,
        words: &[
            0x021C_3A80, // 66c v_cndmask_b32 v14, 0, v29 (1), vcc
        ],
    },
    // Behind the end: 0x2f8-0x34c with the block's number (`v26, v27`) and, for cells of 8 pixels, whether the
    // nearest and the farthest pixel are the cell's (`v28`, `v29`) and the places folded into the cell.
    Code {
        len: 488960,
        fnv: 0xcd23_0f7c_c5d9_725e,
        from: 0x77600,
        to: 0x776d4,
        every_host: true,
        words: &[
            0xBF06_884A, // 77600 s_cmp_eq_u32 s74, 8
            0x852E_8081, // 77604 s_cselect_b32 s46, 1, 0
            0x2C34_002E, // 77608 v_lshrrev_b32 v26, s46, v0
            0x2C36_022E, // 7760c v_lshrrev_b32 v27, s46, v1
            0xF000_1108, 0x0002_0A1A, // 77610 image_load v10, v[26:27] (v[0:1]), s[8:15]
            0xF40C_062E, 0xFA00_0060, // 77618 (300) s_load_dwordx8 s[24:31], s[92:93], 0x60
            0x7E00_0000, // 77620 (308) v_nop
            0xF40C_0202, 0xFA00_0700, // 77624 (30c) s_load_dwordx8 s[8:15], s[4:5], 0x700
            0xBF8C_3F71, // 7762c (314) s_waitcnt vmcnt(1)
            0x080C_1318, // 77630 (318) v_sub_f32 v6, v24, v9
            0x7C1A_1280, // 77634 (31c) v_cmp_neq_f32 vcc, 0, v9
            0xBF8C_3F70, // 77638 (320) s_waitcnt vmcnt(0)
            0x7E38_0281, // 7763c v_mov_b32 v28, 1
            0x7E3A_0281, // 77640 v_mov_b32 v29, 1
            0xBF84_0014, // 77644 s_cbranch_scc0 0x77698
            0x363C_14FF, 0xF8F8_F8F8, // 77648 v_and_b32 v30, 0xf8f8f8f8, v10: the places' cells, 0 or 8 a byte
            0x363E_0081, // 77650 v_and_b32 v31, 1, v0
            0x3640_0281, // 77654 v_and_b32 v32, 1, v1
            0xD76F_001F, 0x0481_111F, // 77658 v_lshl_or_b32 v31, v31, 8, v32
            0x343E_3E83, // 77660 v_lshlrev_b32 v31, 3, v31: this cell's, as the halves have it
            0x3640_3CFF, 0x0000_FFFF, // 77664 v_and_b32 v32, 0xffff, v30
            0xD4C2_0030, 0x0002_3F20, // 7766c v_cmp_eq_u32 s[48:49], v32, v31
            0xD501_001D, 0x00C1_0280, // 77674 v_cndmask_b32 v29, 0, 1, s[48:49]
            0x2C40_3C90, // 7767c v_lshrrev_b32 v32, 16, v30
            0xD4C2_0030, 0x0002_3F20, // 77680 v_cmp_eq_u32 s[48:49], v32, v31
            0xD501_001C, 0x00C1_0280, // 77688 v_cndmask_b32 v28, 0, 1, s[48:49]
            0x3614_14FF, 0x0707_0707, // 77690 v_and_b32 v10, 0x07070707, v10
            0x4A0E_14F9, 0x0206_060B, // 77698 (324) v_add_nc_u32 v7, v11, v10.BYTE_2
            0x4A12_14F9, 0x0006_060B, // 776a0 (32c) v_add_nc_u32 v9, v11, v10.BYTE_0
            0x7E0C_5506, // 776a8 (334) v_rcp_f32 v6, v6
            0x1018_0C20, // 776ac (338) v_mul_f32 v12, s32, v6
            0x4A0C_14F9, 0x0306_0608, // 776b0 (33c) v_add_nc_u32 v6, v8, v10.BYTE_3
            0x4A10_14F9, 0x0106_0608, // 776b8 (344) v_add_nc_u32 v8, v8, v10.BYTE_1
            0xBEB0_1F00, // 776c0 s_getpc_b64 s[48:49]
            0x8030_FF30, 0xFFF8_8C88, // 776c4 s_add_u32 s48, s48, -0x77378: to 0x34c
            0x8231_C131, // 776cc s_addc_u32 s49, s49, -1
            0xBE80_2030, // 776d0 s_setpc_b64 s[48:49]
        ],
    },
    // 39f0e9aeb156a61c, CS_ScreenProbes_ActivateRays (32-lane waves). `s58, s59` is the cell the probe's pixel is in
    // and `s30` the cells' size. The two depths' distance over the farther one (0xc98-0xcb4) adds rays to the
    // probe where the block holds an edge (0xccc).
    Code {
        len: 333760,
        fnv: 0x8631_d364_a1b0_2e46,
        from: 0xc50,
        to: 0xc68,
        every_host: true,
        words: &[
            0xBEC6_1F00, // c50 s_getpc_b64 s[70:71]
            0x8046_FF46, 0x0005_0B6C, // c54 s_add_u32 s70, s70, 0x50b6c: to 0x517c0
            0x8247_8047, // c5c s_addc_u32 s71, s71, 0
            0xBE80_2046, // c60 s_setpc_b64 s[70:71]
        ],
    },
    // Behind the end: the maps read by the block.
    Code {
        len: 333760,
        fnv: 0x8631_d364_a1b0_2e46,
        from: 0x517c0,
        to: 0x517fc,
        every_host: true,
        words: &[
            0xF40C_0418, 0xFA00_00C0, // 517c0 (c50) s_load_dwordx8 s[16:23], s[48:49], 0xc0
            0xF40C_0218, 0xFA00_0100, // 517c8 (c58) s_load_dwordx8 s[8:15], s[48:49], 0x100
            0xBF06_881E, // 517d0 s_cmp_eq_u32 s30, 8
            0x8536_8081, // 517d4 s_cselect_b32 s54, 1, 0
            0x7E0E_023B, // 517d8 (c60) v_mov_b32 v7, s59
            0x7E0C_023A, // 517dc (c64) v_mov_b32 v6, s58
            0x2C0E_0E36, // 517e0 v_lshrrev_b32 v7, s54, v7
            0x2C0C_0C36, // 517e4 v_lshrrev_b32 v6, s54, v6
            0xBEC6_1F00, // 517e8 s_getpc_b64 s[70:71]
            0x8046_FF46, 0xFFFA_F47C, // 517ec s_add_u32 s70, s70, -0x50b84: to 0xc68
            0x8247_C147, // 517f4 s_addc_u32 s71, s71, -1
            0xBE80_2046, // 517f8 s_setpc_b64 s[70:71]
        ],
    },
]
