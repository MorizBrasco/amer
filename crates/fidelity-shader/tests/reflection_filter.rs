//! The reflections' two spatial filters when the reflections are traced at the
//! screen's resolution (`global_illumination_quality` ultra), by the rules of
//! `code.rs`. Two things, each a set of rules:
//!
//! - Where a texel's colour is stored (the rules that name `s90`). The filters
//!   store it at the screen's pixels of the texel, `(2 * x + i, 2 * y + j)`,
//!   which is where the temporal resolve loads it at half resolution only. The
//!   rules make the 2 a shift by `s90`, which they set to 1 at half resolution
//!   and to 0 at full, where a texel is a pixel and the resolve loads the colour
//!   at `(x, y)`.
//! - Which texels a group filters (the other rules but the raw reflections',
//!   which name `s97`: `reflection_raw.rs`, and those of the sign of the hit
//!   distance, which name `s100` or the mark: `reflection_hit_sign.rs`). The
//!   title lists the tiles
//!   for these two programs by their corners in pixels over two and runs one
//!   group a tile at either resolution, where the programs take a list in
//!   texels and four groups a tile at full resolution. The rules make a group a
//!   tile at both, its corner in texels, and the program four passes at full
//!   resolution: one for each 8 x 8 of the tile's 16 x 16 texels.
//!
//! Here, not in `src/`, and read from the text of the data file, as
//! `shadow_atlas.rs` and `reflection_cache.rs` do and for the reason the first
//! gives; the same layout of `code.rs` is assumed (`Code {`, `fnv: 0x..,` and
//! `from: 0x..,` each on one line, `words: &[` closed by `]` outside comments).

use std::path::Path;

const STD: &str = "0x5760_82ff_a6c8_171c"; // 63381c3250b287fa
const FULL: &str = "0x0af3_8db4_05c5_9ec3"; // ff6fdf23ce0b9048

/// The rules of `code.rs` whose `fnv` is `fnv`, in table order: where each starts in
/// the program and its words.
fn rules(fnv: &str) -> Vec<(usize, Vec<u32>)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash/code.rs");
    let text = std::fs::read_to_string(path).unwrap();
    let mut rules = Vec::new();
    for rule in text.split("Code {").skip(1) {
        if !rule.contains(&format!("fnv: {fnv},")) {
            continue;
        }
        let from = rule
            .split("from: 0x")
            .nth(1)
            .unwrap()
            .split(',')
            .next()
            .unwrap();
        let from = usize::from_str_radix(from, 16).unwrap();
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
        rules.push((from, words));
    }
    assert!(!rules.is_empty(), "no rule with fnv {fnv}");
    rules
}

/// Whether a rule is one of the stores': it names `s90`.
fn of_the_stores(words: &[u32]) -> bool {
    text(words).iter().any(|t| t.contains("s90"))
}

/// The words of the rules of the stores (`s90`), in table order.
fn rule_words(fnv: &str) -> Vec<u32> {
    rules(fnv)
        .into_iter()
        .filter(|(_, w)| of_the_stores(w))
        .flat_map(|(_, w)| w)
        .collect()
}

/// Whether a rule is one of the raw reflections' (`reflection_raw.rs`): it names `s97`.
fn of_the_raw_reflections(words: &[u32]) -> bool {
    text(words).iter().any(|t| t.contains("s97"))
}

/// Whether a rule is one of the sign of the hit distance's (`reflection_hit_sign.rs`): it
/// names `s[100:101]`, `s100` or the thread's mark (`v56` [`v66`]).
fn of_the_hit_sign(words: &[u32]) -> bool {
    text(words).iter().any(|t| ["s[100:101]", "s100", "v56", "v66"].iter().any(|r| t.contains(r)))
}

/// The rules of the tiles: where each starts, and its instructions ([`text_at`]).
fn tile_rules(fnv: &str) -> Vec<(usize, Vec<String>)> {
    rules(fnv)
        .into_iter()
        .filter(|(_, w)| !of_the_stores(w) && !of_the_raw_reflections(w) && !of_the_hit_sign(w))
        .map(|(at, w)| (at, text_at(at, &w)))
        .collect()
}

/// `words` in SP3 syntax (both programs are of 64-lane waves).
fn text(words: &[u32]) -> Vec<String> {
    text_at(0, words)
}

/// `words`, which start at `at` in their program, in SP3 syntax, with a branch as its
/// name and its target's place in the program (`s_branch 0xc0`): a branch's word holds
/// the distance in words from the instruction after it.
fn text_at(at: usize, words: &[u32]) -> Vec<String> {
    const S_NOP: u32 = 0xBF80_0000;
    let own = |w: u32| matches!(w >> 16, 0xBF81 | 0xBF82 | 0xBF84 | 0xBF85 | 0xBF88);
    // None of these rules' words is an instruction's second: each is decoded alone.
    let plain: Vec<u32> = words
        .iter()
        .map(|&w| if own(w) { S_NOP } else { w })
        .collect();
    let mut bytes: Vec<u8> = plain.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(0xBF81_0000u32.to_le_bytes()); // s_endpgm, so the decoder ends there
    let insts = fidelity_shader::gfx10::decode(&bytes).unwrap();
    let mut out: Vec<String> = insts[..insts.len() - 1]
        .iter()
        .map(|i| i.text(true))
        .collect();
    // A word of the decoder's own text for each word that is an instruction of its own;
    // a two-word instruction (the stores' rules have them) is one line, and none of
    // those rules has a branch.
    if words.iter().any(|&w| own(w)) {
        assert_eq!(
            out.len(),
            words.len(),
            "a branch among instructions of two words"
        );
        for (k, &w) in words.iter().enumerate().filter(|(_, w)| own(**w)) {
            let to = (at + 4 * k + 4).wrapping_add_signed(4 * isize::from(w as u16 as i16));
            out[k] = match w >> 16 {
                0xBF81 => "s_endpgm".to_owned(),
                0xBF82 => format!("s_branch {to:#x}"),
                0xBF84 => format!("s_cbranch_scc0 {to:#x}"),
                0xBF88 => format!("s_cbranch_execz {to:#x}"),
                _ => format!("s_cbranch_scc1 {to:#x}"),
            };
        }
    }
    out
}

/// What the rules' coordinate instructions give a texel `(v0, v1)` when `s90` is
/// `s`: the destination register and its value, in the rules' order. (The only
/// instructions of the rules besides the one that makes `s90`.)
fn coordinates(rule: &[String], s: u32, v0: u32, v1: u32) -> Vec<(String, u32)> {
    let value = |op: &str| match op {
        "v0" => v0,
        "v1" => v1,
        "s90" => s,
        _ => panic!("operand {op}"),
    };
    rule.iter()
        .filter(|t| !t.starts_with("s_sub_i32"))
        .map(|t| {
            let (name, ops) = t.split_once(' ').unwrap();
            let ops: Vec<&str> = ops.split(", ").collect();
            let r = match name {
                // dst = (a << b) | c
                "v_lshl_or_b32" => (value(ops[1]) << value(ops[2])) | value(ops[3]),
                // dst = b << a
                "v_lshlrev_b32" => value(ops[2]) << value(ops[1]),
                _ => panic!("instruction {t}"),
            };
            (ops[0].to_owned(), r)
        })
        .collect()
}

#[test]
fn the_stores_shift_by_s90() {
    // 63381c3250b287fa: `s90`, then the coordinates of the four stores, each y then
    // x: the pixels (0, 1), (1, 1), (1, 0) and (0, 0) of the texel.
    assert_eq!(
        text(&rule_words(STD)),
        [
            "s_sub_i32 s90, 2, s6",
            "v_lshl_or_b32 v8, v1, s90, s90",
            "v_lshlrev_b32 v7, s90, v0",
            "v_lshl_or_b32 v3, v1, s90, s90",
            "v_lshl_or_b32 v2, v0, s90, s90",
            "v_lshlrev_b32 v3, s90, v1",
            "v_lshl_or_b32 v2, v0, s90, s90",
            "v_lshlrev_b32 v3, s90, v1",
            "v_lshlrev_b32 v2, s90, v0",
        ]
    );
    // The words they replace: a wait, and the title's shifts by 1.
    assert_eq!(
        text(&[
            0xBF8C_3F70,
            0xD76F_0008,
            0x0205_0301,
            0x340E_0081,
            0xD76F_0003,
            0x0205_0301,
            0xD76F_0002,
            0x0205_0300,
            0x3406_0281,
            0xD76F_0002,
            0x0205_0300,
            0x3406_0281,
            0x3404_0081,
        ]),
        [
            "s_waitcnt vmcnt(0)",
            "v_lshl_or_b32 v8, v1, 1, 1",
            "v_lshlrev_b32 v7, 1, v0",
            "v_lshl_or_b32 v3, v1, 1, 1",
            "v_lshl_or_b32 v2, v0, 1, 1",
            "v_lshlrev_b32 v3, 1, v1",
            "v_lshl_or_b32 v2, v0, 1, 1",
            "v_lshlrev_b32 v3, 1, v1",
            "v_lshlrev_b32 v2, 1, v0",
        ]
    );
    // ff6fdf23ce0b9048: the same, with its first store's registers.
    assert_eq!(
        text(&rule_words(FULL)),
        [
            "s_sub_i32 s90, 2, s6",
            "v_lshl_or_b32 v12, v1, s90, s90",
            "v_lshlrev_b32 v11, s90, v0",
            "v_lshl_or_b32 v3, v1, s90, s90",
            "v_lshl_or_b32 v2, v0, s90, s90",
            "v_lshlrev_b32 v3, s90, v1",
            "v_lshl_or_b32 v2, v0, s90, s90",
            "v_lshlrev_b32 v3, s90, v1",
            "v_lshlrev_b32 v2, s90, v0",
        ]
    );
}

/// With `s90` = 1 (half resolution: `s6` is 1) the four stores are at the texel's four
/// pixels, as in the title's code; with `s90` = 0 (full: `s6` is 2) all four are at the
/// texel.
#[test]
fn a_texel_is_stored_at_its_pixels() {
    for fnv in [STD, FULL] {
        let rule = text(&rule_words(fnv));
        for (x, y) in [(0, 0), (1, 0), (257, 129), (1327, 551), (2655, 1103)] {
            let pairs = |s| -> Vec<(u32, u32)> {
                let c = coordinates(&rule, s, x, y);
                assert_eq!(c.len(), 8, "{fnv}: four stores' coordinates");
                // A store's y, then its x: (x, y).
                c.chunks(2)
                    .map(|p| {
                        assert!(
                            ["v8", "v12", "v3"].contains(&p[0].0.as_str()),
                            "{fnv}: y in {p:?}"
                        );
                        assert!(
                            ["v7", "v11", "v2"].contains(&p[1].0.as_str()),
                            "{fnv}: x in {p:?}"
                        );
                        (p[1].1, p[0].1)
                    })
                    .collect()
            };
            assert_eq!(
                pairs(1),
                [
                    (2 * x, 2 * y + 1),
                    (2 * x + 1, 2 * y + 1),
                    (2 * x + 1, 2 * y),
                    (2 * x, 2 * y)
                ],
                "{fnv}: half resolution"
            );
            assert_eq!(pairs(0), [(x, y); 4], "{fnv}: full resolution");
        }
    }
}

/// The tiles' rules, as instructions: the head that keeps what a pass needs, the tile
/// and the passes with what follows a pass, the group in the tile and the corner in
/// texels, and the program's two ends.
#[test]
fn a_group_is_a_tile_and_four_passes() {
    for (fnv, table, early, last) in [(STD, 64, 0x29c, 0x14dc), (FULL, 76, 0x2a8, 0x376c)] {
        let rules = tile_rules(fnv);
        let at: Vec<usize> = rules.iter().map(|r| r.0).collect();
        assert_eq!(at, [0x0, 0x64, 0xf0, early, last], "{fnv}");
        assert_eq!(
            rules[0].1,
            [
                format!("s_mov_b32 s{table}, s5").as_str(),
                "s_mov_b32 s5, 0",
                format!("s_mov_b32 s{}, 0", table + 1).as_str(),
                "s_mov_b32 s96, s4",
                "s_mov_b64 s[94:95], exec",
                "s_mov_b32 s92, s10",
                "s_mov_b32 s91, 0",
            ],
            "{fnv}"
        );
        assert_eq!(
            rules[1].1,
            [
                "s_mul_i32 s93, s6, s6",
                "s_mov_b32 s9, s92",
                "s_branch 0xc0",
                "s_add_i32 s91, s91, 1",
                "s_cmp_lt_u32 s91, s93",
                "s_cbranch_scc0 0x94",
                "s_mov_b64 exec, s[94:95]",
                "v_and_b32 v0, 7, v0",
                "v_and_b32 v1, 7, v1",
                "s_mov_b32 s4, s96",
                "s_mov_b32 s5, 0",
                "s_branch 0x28",
                "s_endpgm",
            ],
            "{fnv}"
        );
        // The program's end is the word at 0x94 and what follows a pass starts at 0x70.
        assert_eq!(rules[1].0 + 4 * 12, 0x94, "{fnv}");
        assert_eq!(rules[1].0 + 4 * 3, 0x70, "{fnv}");
        assert_eq!(
            rules[2].1,
            [
                "s_mov_b32 s0, s91",
                "s_add_i32 s6, s6, -1",
                "s_lshl_b32 s3, s3, s6",
                "s_lshl_b32 s2, s2, s6"
            ],
            "{fnv}"
        );
        assert_eq!(rules[3].1, ["s_branch 0x70"], "{fnv}");
        assert_eq!(rules[4].1, ["s_branch 0x70"], "{fnv}");
    }
    // What the rules replace, where it is not `s_nop` or an end: the title's head of
    // SpatialFilter_Std from 0x1c (SpatialFilter's has `s76`, `s77` for `s64`, `s65`), its
    // division of the group's number by `s6 * s6`, and the remainder's last step with `s6 - 1`.
    assert_eq!(
        text(&[0xBEC0_0305, 0xBE85_0380, 0xBEC1_0380]),
        ["s_mov_b32 s64, s5", "s_mov_b32 s5, 0", "s_mov_b32 s65, 0"]
    );
    assert_eq!(
        text(&[
            0x9307_0606,
            0x7E04_0C07,
            0x8189_0780,
            0x7E04_5702,
            0x0E04_04FF,
            0x4F7F_FFFE,
            0x7E04_0F02,
            0x7E10_0502,
            0x9309_0809,
            0x9A89_0908,
            0x8108_0908,
            0x9A89_080A,
            0x9308_0709,
            0x8188_080A,
            0x810A_8109,
            0xBF0B_0807,
            0x8509_090A,
            0x818A_0708,
            0xBF0B_0807,
            0x8508_080A,
            0x810A_8109,
            0xBF0B_0807,
            0x8509_090A,
        ]),
        [
            "s_mul_i32 s7, s6, s6",
            "v_cvt_f32_u32 v2, s7",
            "s_sub_i32 s9, 0, s7",
            "v_rcp_iflag_f32 v2, v2",
            "v_mul_legacy_f32 v2, lit(0x4f7ffffe), v2",
            "v_cvt_u32_f32 v2, v2",
            "v_readfirstlane_b32 s8, v2",
            "s_mul_i32 s9, s9, s8",
            "s_mul_hi_u32 s9, s8, s9",
            "s_add_i32 s8, s8, s9",
            "s_mul_hi_u32 s9, s10, s8",
            "s_mul_i32 s8, s9, s7",
            "s_sub_i32 s8, s10, s8",
            "s_add_i32 s10, s9, 1",
            "s_cmp_le_u32 s7, s8",
            "s_cselect_b32 s9, s10, s9",
            "s_sub_i32 s10, s8, s7",
            "s_cmp_le_u32 s7, s8",
            "s_cselect_b32 s8, s10, s8",
            "s_add_i32 s10, s9, 1",
            "s_cmp_le_u32 s7, s8",
            "s_cselect_b32 s9, s10, s9",
        ]
    );
    assert_eq!(
        text(&[0x8180_0708, 0xBF0B_0807, 0x8500_0800, 0x8106_C106]),
        [
            "s_sub_i32 s0, s8, s7",
            "s_cmp_le_u32 s7, s8",
            "s_cselect_b32 s0, s0, s8",
            "s_add_i32 s6, s6, -1"
        ]
    );
}

/// The registers of a wave as a pass's scalar code and one thread's `v0`, `v1`, `v3` see
/// them, and the few instructions of the rules and of the title's code after them.
#[derive(Default)]
struct Lane {
    r: std::collections::HashMap<String, u32>,
    scc: bool,
}

impl Lane {
    fn get(&self, op: &str) -> u32 {
        match op.parse::<i64>() {
            Ok(n) => n as u32,
            Err(_) => *self
                .r
                .get(op)
                .unwrap_or_else(|| panic!("{op} read before it is written")),
        }
    }

    fn run(&mut self, text: &str) {
        let (name, ops) = text.split_once(' ').unwrap();
        let ops: Vec<&str> = ops.split(", ").collect();
        if name == "s_mov_b64" {
            // The masks: nothing of a lane's own.
            return;
        }
        let (a, b) = (
            ops.get(1).map(|o| self.get(o)),
            ops.get(2).map(|o| self.get(o)),
        );
        let value = match name {
            "s_mov_b32" => a.unwrap(),
            "s_mul_i32" => a.unwrap().wrapping_mul(b.unwrap()),
            "s_add_i32" | "v_add_nc_u32" => a.unwrap().wrapping_add(b.unwrap()),
            "s_lshl_b32" => a.unwrap() << b.unwrap(),
            "s_and_b32" | "v_and_b32" => a.unwrap() & b.unwrap(),
            // dst = b << a, dst = b >> a
            "v_lshlrev_b32" => b.unwrap() << a.unwrap(),
            "v_lshrrev_b32" => b.unwrap() >> a.unwrap(),
            "s_cmp_lt_u32" => {
                self.scc = self.get(ops[0]) < a.unwrap();
                return;
            }
            _ => panic!("instruction {text}"),
        };
        self.r.insert(ops[0].to_owned(), value);
    }
}

/// A group of the title's dispatch filters its tile, the one the list names at the
/// group's number: at half resolution in one pass, the 8 x 8 texels at the list's
/// corner; at full resolution in four, the 16 x 16 texels at twice it, each once.
#[test]
fn a_group_filters_its_tile() {
    // The title's code between the rules and the texel, SpatialFilter_Std's 0x100-0x124
    // without the conversion at 0x120 (SpatialFilter's is the same): `v3` is 1 at full
    // resolution and 0 at half (0xe0-0xe8), `s3, s2` the tile's corner from the list
    // (0xd4, 0xdc).
    let title = text(&[
        0xD516_0003,
        0x0000_0103,
        0x8701_0600,
        0x8F01_8301,
        0x3406_0683,
        0x8101_0301,
        0x4A00_0001,
        0x4A06_0602,
        0x4A02_0303,
    ]);
    assert_eq!(
        title,
        [
            "v_lshrrev_b32 v3, v3, s0",
            "s_and_b32 s1, s0, s6",
            "s_lshl_b32 s1, s1, 3",
            "v_lshlrev_b32 v3, 3, v3",
            "s_add_i32 s1, s1, s3",
            "v_add_nc_u32 v0, s1, v0",
            "v_add_nc_u32 v3, s2, v3",
            "v_add_nc_u32 v1, v3, v1",
        ]
    );
    for fnv in [STD, FULL] {
        let rules = tile_rules(fnv);
        let (head, tile, corner) = (&rules[0].1, &rules[1].1, &rules[2].1);
        for (s6, group, (x, y)) in [
            (1u32, 7u32, (40u32, 16u32)),
            (2, 7, (40, 16)),
            (2, 0, (0, 0)),
            (2, 11_453, (1320, 544)),
        ] {
            let mut texels = Vec::new();
            for thread in 0..64u32 {
                let mut lane = Lane::default();
                for (reg, value) in [
                    ("s4", 0x1000),
                    ("s5", 0x2000),
                    ("s10", group),
                    ("v0", thread & 7),
                    ("v1", thread >> 3),
                ] {
                    lane.r.insert(reg.to_owned(), value);
                }
                head.iter().for_each(|t| lane.run(t));
                let mut passes = 0;
                loop {
                    // 0x28-0x60, the title's: `s6`.
                    lane.r.insert("s6".to_owned(), s6);
                    lane.run(&tile[0]);
                    lane.run(&tile[1]);
                    assert_eq!(tile[2], "s_branch 0xc0");
                    // 0xc0-0xec, the title's: the list's entry at `s9`, and `v3`.
                    assert_eq!(
                        lane.get("s9"),
                        group,
                        "{fnv}: the list's entry is the group's"
                    );
                    for (reg, value) in [("s3", x), ("s2", y), ("v3", s6 - 1)] {
                        lane.r.insert(reg.to_owned(), value);
                    }
                    corner.iter().chain(&title).for_each(|t| lane.run(t));
                    texels.push((lane.get("v0"), lane.get("v1")));
                    passes += 1;
                    // The body loads over `s4`, `s5` and the group's number.
                    for reg in ["s4", "s5", "s10"] {
                        lane.r.insert(reg.to_owned(), 0xDEAD_BEEF);
                    }
                    // The program's end: 0x70.
                    lane.run(&tile[3]);
                    lane.run(&tile[4]);
                    assert_eq!(tile[5], "s_cbranch_scc0 0x94");
                    if !lane.scc {
                        assert_eq!(tile[12], "s_endpgm");
                        break;
                    }
                    tile[6..11].iter().for_each(|t| lane.run(t));
                    assert_eq!(tile[11], "s_branch 0x28");
                    assert_eq!(
                        (lane.get("v0"), lane.get("v1")),
                        (thread & 7, thread >> 3),
                        "{fnv}: the thread again"
                    );
                    assert_eq!(
                        (lane.get("s4"), lane.get("s5")),
                        (0x1000, 0),
                        "{fnv}: the head's"
                    );
                }
                assert_eq!(passes, s6 * s6, "{fnv}: passes");
            }
            let side = 8 * s6;
            let (x0, y0) = (x << (s6 - 1), y << (s6 - 1));
            let mut want: Vec<(u32, u32)> = (0..side)
                .flat_map(|j| (0..side).map(move |i| (x0 + i, y0 + j)))
                .collect();
            want.sort_unstable();
            texels.sort_unstable();
            assert_eq!(
                texels, want,
                "{fnv}: s6 {s6}, group {group}, corner ({x}, {y})"
            );
        }
    }
}
