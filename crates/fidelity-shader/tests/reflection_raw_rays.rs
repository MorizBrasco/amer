//! Raw reflections at GI Ultra, from the rays on: the rules of `code.rs` for the six
//! programs before and beside the resolve (`larp_gpu`'s `rr::raw`, "From the rays on"),
//! where Foxhound's beer 0.13.0 changes them for its raw reflections.
//!
//! With RR active the two opaque pre-passes receive a seed at dword 7,
//! the other four receive 31. All six receive zero on the shared grid or
//! with RR off. The two water pre-passes have their own seed gate.
//!
//! What each rule replaces is held here as the title's words, as `reflection_raw.rs`
//! does, and read from the text of the data file in the same layout.

use std::path::Path;

const CULL: &str = "0xeb2a_d04b_8505_73f6"; // 03e3e26783a5799b, CS_RayBudgeting_Cull_RayBinning
const MASK: &str = "0xdba2_8495_e5b3_36c0"; // f0c91b4d2578f5bf, the material mask
const SSR: &str = "0xaae9_fff3_0468_3566"; // 7168dd781ca7efb9, CS_RayPrePass_Opaque_SSR
const OPAQUE: &str = "0xa722_cd79_7e15_a6b9"; // fd8393c7f4e0e3da, the opaque ray pre-pass
const WATER: &str = "0x804f_9c3b_337e_69ad"; // 441c0b3940ddfa2d, CS_TemporalResolveWater
const GLASS: &str = "0x5457_de77_af45_e6a7"; // 1069ceb574bc92ca, CS_TemporalResolveAlpha

/// A rule of `code.rs`: the bytes it replaces and its words.
struct Rule {
    from: usize,
    to: usize,
    words: Vec<u32>,
}

/// The rules of `code.rs` whose `fnv` is `fnv`, in table order.
fn rules(fnv: &str) -> Vec<Rule> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash/code.rs");
    let text = std::fs::read_to_string(path).unwrap();
    let field = |rule: &str, name: &str| {
        let value = rule.split(&format!("{name}: 0x")).nth(1).unwrap().split(',').next().unwrap();
        usize::from_str_radix(value, 16).unwrap()
    };
    let mut rules = Vec::new();
    for rule in text.split("Code {").skip(1) {
        if !rule.contains(&format!("fnv: {fnv},")) {
            continue;
        }
        let mut words = Vec::new();
        let list = rule.split("words: &[").nth(1).unwrap();
        for line in list.lines().map(|l| l.split("//").next().unwrap().trim()) {
            let (line, end) = match line.split_once(']') {
                Some((line, _)) => (line, true),
                None => (line, false),
            };
            for word in line.split(',').map(str::trim).filter(|w| !w.is_empty()) {
                let hex = word.trim_start_matches("0x").replace('_', "");
                words.push(u32::from_str_radix(&hex, 16).unwrap());
            }
            if end {
                break;
            }
        }
        rules.push(Rule { from: field(rule, "from"), to: field(rule, "to"), words });
    }
    rules
}

/// `words`, which start at `at` in their program, in SP3 syntax, with a branch as its
/// name and its target's place in the program (the decoder takes no branch out of what
/// it is given; `reflection_raw.rs` does the same).
fn text_at(at: usize, words: &[u32]) -> Vec<String> {
    const S_NOP: u32 = 0xBF80_0000;
    let branch = |w: u32| w >> 16 == 0xBF88;
    let plain: Vec<u32> = words.iter().map(|&w| if branch(w) { S_NOP } else { w }).collect();
    let mut bytes: Vec<u8> = plain.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(0xBF81_0000u32.to_le_bytes()); // s_endpgm, so the decoder ends there
    let insts = fidelity_shader::gfx10::decode(&bytes).unwrap();
    let mut out: Vec<String> = insts[..insts.len() - 1].iter().map(|i| i.text(true)).collect();
    for (k, &w) in words.iter().enumerate().filter(|(_, w)| branch(**w)) {
        assert_eq!(out.len(), words.len(), "a branch among instructions of two words");
        let to = (at + 4 * k + 4).wrapping_add_signed(4 * isize::from(w as u16 as i16));
        out[k] = format!("s_cbranch_execz {to:#x}");
    }
    out
}

const V_NOP: &str = "v_nop";
const NOP: &str = "s_nop 0x0000";
const WAIT: &str = "s_waitcnt lgkmcnt(0)";
const NOISE_V5: &str = "v_mul_legacy_f32 v5, lit(0x4253ee82), v5";
const NOISE_V6: &str = "v_mul_legacy_f32 v6, lit(0x4253ee82), v6";

/// Each rule: the program, where it starts, the title's words there, what they are,
/// and what the rule puts there.
fn table() -> Vec<(&'static str, usize, Vec<u32>, Vec<&'static str>, Vec<&'static str>)> {
    let fma = |v: u32| if v == 5 { "v_fma_f32 v5, s99, v5, s98" } else { "v_fma_f32 v6, s99, v6, s98" };
    let mut t = vec![
        (CULL, 0x0, vec![0xD580_DE3A, 0x03FF_694D, 0x02EF_0F14], vec![V_NOP], vec!["s_mov_b32 s97, s7", NOP, NOP]),
        (CULL, 0xa38, vec![0xBF8C_C07F], vec![WAIT], vec!["v_or_b32 v20, s97, v20"]),
        (
            MASK,
            0x0,
            vec![0xD580_656F, 0x03FE_69F1, 0xB64E_A7DE, 0xD580_D225, 0x03FF_E1C5, 0x411E_2542],
            vec![V_NOP, V_NOP],
            vec![
                "s_mov_b32 s97, s7",
                "s_cmp_lg_u32 s7, 0",
                "s_cselect_b32 s99, 0, lit(0x4253ee82)",
                "s_cselect_b32 s98, lit(0xb3800000), 0",
            ],
        ),
        (
            SSR,
            0x195c,
            vec![0x3632_32FF, 0x0000_007F],
            vec!["v_and_b32 v25, lit(0x0000007f), v25"],
            vec!["v_and_b32 v25, lit(0x00003fff), v25"],
        ),
        (
            SSR,
            0x1980,
            vec![0xD771_001A, 0x0465_FF1A, 0x0000_3F80],
            vec!["v_and_or_b32 v26, v26, lit(0x00003f80), v25"],
            vec!["v_bfi_b32 v26, lit(0x00003f80), v26, v25"],
        ),
        (
            OPAQUE,
            0x1914,
            vec![0x3622_22FF, 0x0000_007F],
            vec!["v_and_b32 v17, lit(0x0000007f), v17"],
            vec!["v_and_b32 v17, lit(0x00003fff), v17"],
        ),
        (
            OPAQUE,
            0x1930,
            vec![0xD771_0012, 0x0445_FF12, 0x0000_3F80],
            vec!["v_and_or_b32 v18, v18, lit(0x00003f80), v17"],
            vec!["v_bfi_b32 v18, lit(0x00003f80), v18, v17"],
        ),
        (
            WATER_RAYS[0],
            0x5f4,
            vec![0x3634_34FF, 0x0000_007F],
            vec!["v_and_b32 v26, lit(0x0000007f), v26"],
            vec!["v_and_b32 v26, lit(0x00003fff), v26"],
        ),
        (
            WATER_RAYS[0],
            0x67c,
            vec![0xD771_001F, 0x0469_FF1B, 0x0000_3F80],
            vec!["v_and_or_b32 v31, v27, lit(0x00003f80), v26"],
            vec!["v_bfi_b32 v31, lit(0x00003f80), v27, v26"],
        ),
        (
            WATER_RAYS[1],
            0x728,
            vec![0x3626_26FF, 0x0000_007F],
            vec!["v_and_b32 v19, lit(0x0000007f), v19"],
            vec!["v_and_b32 v19, lit(0x00003fff), v19"],
        ),
        (
            WATER_RAYS[1],
            0x734,
            vec![0xD771_0027, 0x044D_FF14, 0x0000_3F80],
            vec!["v_and_or_b32 v39, v20, lit(0x00003f80), v19"],
            vec!["v_bfi_b32 v39, lit(0x00003f80), v20, v19"],
        ),
    ];
    for (at, v) in [(0x3330, 6), (0x33ec, 6), (0x34a0, 5), (0x3714, 6), (0x37c4, 5), (0x3a4c, 6), (0x3afc, 5), (0x3ba8, 5)] {
        let (word, was) = if v == 5 { (0x0E0A_0AFF, NOISE_V5) } else { (0x0E0C_0CFF, NOISE_V6) };
        t.push((MASK, at, vec![word, 0x4253_EE82], vec![was], vec![fma(v)]));
    }
    // The two resolves: (program, the word's VGPR, the has-history VGPR, offsets).
    for (fnv, w, h, entry, load, test, branch, keep, set) in [
        (WATER, 42u32, 21u32, [0xD580_E016, 0x03FE_11F6, 0xEAB7_411D, 0xD580_EBAA, 0x03FE_3984, 0xF938_C502], 0xf0, 0x2ec, 0x400, 0xca8, [0xcb4, 0x1068, 0x111c]),
        (GLASS, 52, 20, [0xD580_8A96, 0x03FE_277B, 0x4790_3EA0, 0xD580_DA27, 0x03FF_8508, 0x0E1C_E352], 0x100, 0x2f4, 0x408, 0xdf0, [0xe88, 0x11a4, 0x15ec]),
    ] {
        let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
        t.push((
            fnv,
            0x0,
            entry.to_vec(),
            vec![V_NOP, V_NOP],
            vec![
                "s_mov_b32 s97, s7",
                "s_cmp_lg_u32 s7, 0",
                "s_cselect_b64 s[98:99], -1, 0",
                leak(format!("v_mov_b32 v{w}, s97")),
                NOP,
                NOP,
            ],
        ));
        t.push((fnv, load, vec![0xBF8C_C07F], vec![WAIT], vec!["s_andn2_b32 s58, s58, s98"]));
        t.push((
            fnv,
            test,
            vec![0x8882_0206, 0x8880_0200, 0xBE82_2400, 0xBF88_0041, 0xBF80_0000],
            vec![
                "s_or_b64 s[2:3], s[6:7], s[2:3]",
                "s_or_b64 s[0:1], s[0:1], s[2:3]",
                "s_and_saveexec_b64 s[2:3], s[0:1]",
                leak(format!("s_cbranch_execz {branch:#x}")),
                NOP,
            ],
            vec![
                "s_andn2_b64 s[2:3], s[2:3], s[98:99]",
                "s_or_b64 s[2:3], s[6:7], s[2:3]",
                "s_or_b64 s[0:1], s[0:1], s[2:3]",
                "s_and_saveexec_b64 s[2:3], s[0:1]",
                leak(format!("s_cbranch_execz {branch:#x}")),
            ],
        ));
        let zero = 0x7E00_0280 | h << 17; // v_mov_b32 v<h>, 0
        let (keep_was, keep_is) = if fnv == WATER { (vec![zero], vec![leak(format!("v_mov_b32 v{h}, 0"))]) } else { (vec![0xBF8C_C07F], vec![WAIT]) };
        t.push((fnv, keep, keep_was, keep_is, vec![leak(format!("v_cndmask_b32 v{w}, 0, v{w}, vcc"))]));
        for at in set {
            if at == set[1] {
                t.push((
                    fnv,
                    at,
                    vec![0xD501_0000 | h, 0x0001_0280],
                    vec![leak(format!("v_cndmask_b32 v{h}, 0, 1, s[0:1]"))],
                    vec![leak(format!("v_cndmask_b32 v{h}, v{w}, 1, s[0:1]"))],
                ));
            } else if fnv == WATER && at == set[0] {
                t.push((fnv, at, vec![0xBF8C_C07F], vec![WAIT], vec![leak(format!("v_mov_b32 v{h}, v{w}"))]));
            } else {
                t.push((fnv, at, vec![zero], vec![leak(format!("v_mov_b32 v{h}, 0"))], vec![leak(format!("v_mov_b32 v{h}, v{w}"))]));
            }
        }
    }
    t
}

#[test]
fn each_rule_replaces_what_the_title_has_there_and_nothing_else() {
    let table = table();
    for fnv in [CULL, MASK, SSR, OPAQUE, WATER, GLASS, WATER_RAYS[0], WATER_RAYS[1]] {
        let rules = rules(fnv);
        let listed: Vec<_> = table.iter().filter(|e| e.0 == fnv).collect();
        assert_eq!(rules.len(), listed.len(), "{fnv}: the rules and the table");
        for (rule, (_, at, title, was, now)) in rules.iter().zip(&listed) {
            assert_eq!(rule.from, *at, "{fnv}");
            // The stretch is the title's words there, and they are what the rule says.
            assert_eq!(rule.to - rule.from, 4 * title.len(), "{fnv} {at:#x}");
            assert_eq!(text_at(*at, title), *was, "{fnv} {at:#x}: the title's");
            // The rule's own words, then `s_nop` to the end of the stretch.
            let mut words = rule.words.clone();
            words.resize(title.len(), 0xBF80_0000);
            assert_eq!(text_at(*at, &words), *now, "{fnv} {at:#x}: the rule's");
        }
        // One rule a program keeps the word, from `s7` as the program is entered.
        let keeps: Vec<&Rule> = rules.iter().filter(|r| r.words.contains(&0xBEE1_0307)).collect();
        if [SSR, OPAQUE, WATER_RAYS[0], WATER_RAYS[1]].contains(&fnv) {
            assert!(keeps.is_empty());
        } else {
            assert_eq!(keeps.len(), 1, "{fnv}");
            assert_eq!((keeps[0].from, keeps[0].words[0]), (0x0, 0xBEE1_0307), "{fnv}");
        }
        // No two rules of a program overlap.
        for (a, b) in rules.iter().zip(rules.iter().skip(1)) {
            assert!(a.to <= b.from, "{fnv}: {:#x} and {:#x}", a.from, b.from);
        }
    }
}

#[test]
fn by_the_word_each_program_computes_the_titles_values_or_beers() {
    const ON: u32 = 31;
    // The cull: `v20 | word`, which `v_cmpx_ne_u32 exec, 0, v20` (0xa4c) tests, is the
    // title's pick by 0 and picks every pixel by 31.
    let picked = |pick: u32, word: u32| pick | word;
    for pick in [0u32, 1, 2, 3] {
        assert_eq!(picked(pick, 0), pick);
        assert_ne!(picked(pick, ON), 0);
    }
    // The material mask: the noise is `fract(s99 * x + s98)` for the `fract` `x` the title
    // multiplied by 52.98. By 0 (`s99` 52.98, `s98` 0) it is the title's; by 31 (`s99` 0,
    // `s98` -2^-24) it is the greatest float below 1, and `term > noise` is `term >= 1`.
    let fract = |x: f32| x - x.floor();
    let scale = f32::from_bits(0x4253_EE82);
    let s99_s98 = |word: u32| if word != 0 { (0.0, f32::from_bits(0xB380_0000)) } else { (scale, 0.0) };
    for x in [0.0f32, 0.123_456, 0.5, 0.999_999_9] {
        let (a, b) = s99_s98(0);
        assert_eq!(fract(a.mul_add(x, b)).to_bits(), fract(scale * x).to_bits(), "{x}");
        let (a, b) = s99_s98(ON);
        assert_eq!(fract(a.mul_add(x, b)).to_bits(), 0x3F7F_FFFF, "{x}");
    }
    let noise = f32::from_bits(0x3F7F_FFFF);
    for term in [0.0f32, 0.5, 0.999_999_9, 1.0, 1.5] {
        assert_eq!(term > noise, term >= 1.0, "{term}");
    }
    // The resolves: `s[98:99]` is all ones by 31, 0 by 0, and `s58 & !s98` the weight of
    // the earlier frames: by 31 it is 0.0, and the colour stored, `current + (history -
    // current) * s58` (`v_sub_f32`, then `v_fmac_f32`), is the pixel's own ray. A pixel
    // whose centre is valid then counts as having history, which `v_cmp_ne_u32 vcc, 0,
    // v21` (`v20`) tests: its `v42` (`v52`) is the word, 31, where the title has 0.
    let s98 = |word: u32| if word != 0 { u32::MAX } else { 0 };
    for s58 in [0.25f32, 0.5, 0.9375] {
        assert_eq!(f32::from_bits(s58.to_bits() & !s98(0)), s58);
        let none = f32::from_bits(s58.to_bits() & !s98(ON));
        assert_eq!(none.to_bits(), 0);
        for (current, history) in [(0.0f32, 1.0f32), (0.37, 12.5), (4096.0, 0.001)] {
            assert_eq!((history - current).mul_add(none, current), current);
        }
    }
    let flag = |word: u32, centre_valid: bool| if centre_valid { word } else { 0 };
    assert_eq!(flag(0, true), 0);
    assert_ne!(flag(ON, true), 0);
    assert_eq!(flag(ON, false), 0);
}

// The water's two ray pre-passes.
const WATER_RAYS: [&str; 2] = [
    "0xd28b_9c54_f7b3_33fa", // 049459e0c78e0d50
    "0xdc7f_bbab_bafa_d7e6", // 11276d0c8bbe180a
];

#[test]
fn without_rr_the_wider_intermediate_keeps_the_exact_table_address() {
    for x in 0..16384u32 {
        for y in [0u32, 1, 127, 128, 1079, 4319, 16383] {
            let index = ((y << 7) & 0x3f80) | ((x & 0x3fff) & !0x3f80);
            assert_eq!(index, ((y & 127) << 7) | (x & 127));
            assert!(index < 16384);
        }
    }
}
