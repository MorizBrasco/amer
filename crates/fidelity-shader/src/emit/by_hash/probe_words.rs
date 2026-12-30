// The entries of by_hash::PROBE_WORD_WRITERS: the two programs that write the GI's ray words
// (`emit/probe_words.rs` has the form and the readers' side).
//
// Each lists a probe's 128 rays from the probe's own number, `v1 = thread >> 7`, and the ray's,
// `v2 = thread & 0x7f`, as `v0 = v2 << 16 | v1` (`v_lshl_or_b32 v0, v2, 16, v1`), and copies the
// word to `v1, v2, v3` for a `buffer_store_format_xyzw v[0:3]`. A probe past 65,535 is written in
// the wider form instead: `v0 = 1 << 31 | v2 << 20 | v1`. The shift is 16 + 4 * min(v1 >> 16, 1),
// and the mark is that shift << 29 (16 << 29 leaves nothing in 32 bits, 20 << 29 is 1 << 31).
// The stretch behind the end writes `v0` and `v2`, which the two moves that follow write again.
&[
    // 66d8f8f6a74feddb, CS_ScreenProbes_GenerateRayBins (64-lane waves).
    Code {
        len: 832,
        fnv: 0xeca1_ab38_357c_1ded,
        from: 0x274,
        to: 0x27c,
        every_host: true,
        words: &[
            0xBF82_0032, // 274 s_branch to 0x340 (behind the end); 278 s_nop
        ],
    },
    Code {
        len: 832,
        fnv: 0xeca1_ab38_357c_1ded,
        from: 832,
        to: 868,
        every_host: true,
        words: &[
            0x2C00_0290, // 340 v_lshrrev_b32 v0, 16, v1
            0x2600_0081, // 344 v_min_u32 v0, 1, v0
            0xD746_0000, 0x0241_0500, // 348 v_lshl_add_u32 v0, v0, 2, 16
            0x3404_0500, // 350 v_lshlrev_b32 v2, v0, v2
            0x3400_009D, // 354 v_lshlrev_b32 v0, 29, v0
            0xD772_0000, 0x0406_0500, // 358 v_or3_b32 v0, v0, v2, v1
            0xBF82_FFC6, // 360 s_branch to 0x27c
        ],
    },
    // ffdb43445541c981, CS_ScreenProbes_GenerateShaderBins (64-lane waves). The same, at 0x7cc.
    Code {
        len: 2240,
        fnv: 0x58e1_9861_3341_7299,
        from: 0x7cc,
        to: 0x7d4,
        every_host: true,
        words: &[
            0xBF82_003C, // 7cc s_branch to 0x8c0 (behind the end); 7d0 s_nop
        ],
    },
    Code {
        len: 2240,
        fnv: 0x58e1_9861_3341_7299,
        from: 2240,
        to: 2276,
        every_host: true,
        words: &[
            0x2C00_0290, // 8c0 v_lshrrev_b32 v0, 16, v1
            0x2600_0081, // 8c4 v_min_u32 v0, 1, v0
            0xD746_0000, 0x0241_0500, // 8c8 v_lshl_add_u32 v0, v0, 2, 16
            0x3404_0500, // 8d0 v_lshlrev_b32 v2, v0, v2
            0x3400_009D, // 8d4 v_lshlrev_b32 v0, 29, v0
            0xD772_0000, 0x0406_0500, // 8d8 v_or3_b32 v0, v0, v2, v1
            0xBF82_FFBC, // 8e0 s_branch to 0x7d4
        ],
    },
]
