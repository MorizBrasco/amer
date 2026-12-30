//! GI Ultra's water reflections: CS_TemporalResolve2_Water (9a33a94e28209a2f) at the screen's
//! resolution, the five rules of `emit/by_hash/code.rs` for it (skuza-oss/vodka 0.7.3,
//! 8ae22b0: Nerr/larp-nerr f73e22b via aqu1nex, VODKA #533; PoolBoyVI, VODKA #1285; TibixDev,
//! larp-amd #720), with larp-gpu's dispatch of the full-size record (`draw/water.rs`). At full
//! resolution a 16 x 16 tile is four groups of 8 x 8, each lane writes its own pixel once and
//! takes the previous frame's texel at its own coordinates; at half resolution the program is
//! the title's: a group a tile, each lane writing the 2 x 2 pixels of its texel. Adapted from
//! Vodka's `reflection_tests.rs` (which adapts MarkPorohnja's VODKA #902 tests).
//!
//! Here, not in `src/`: `emit/by_hash.rs` is among `fidelity_shader::sources`, and a test added to
//! it would change the key of every kept translation. The rules are read from the text of
//! `emit/by_hash/code.rs`, as `shadow_atlas.rs` reads them: each rule starting at `Code {`,
//! one field a line, and its `words: &[` list closed by `]` outside comments.

use std::collections::HashMap;
use std::path::Path;

/// The program's code as stored: its length and FNV-1a, the key of its rules.
const LEN: usize = 78528;
const FNV: &str = "0x50dd_1599_dd20_8467";

/// A rule of `code.rs`: the stretch it replaces and its words.
struct Rule {
    from: usize,
    to: usize,
    every_host: bool,
    words: Vec<u32>,
}

fn number(text: &str) -> u64 {
    let text = text.trim().trim_end_matches(',').replace('_', "");
    match text.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).unwrap(),
        None => text.parse().unwrap(),
    }
}

/// The rules of `code.rs` for the water resolve, in table order.
fn rules() -> Vec<Rule> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash/code.rs");
    let text = std::fs::read_to_string(path).unwrap();
    let mut rules = Vec::new();
    for rule in text.split("Code {").skip(1) {
        if !rule.contains(&format!("fnv: {FNV},")) {
            continue;
        }
        let field = |name: &str| {
            let line = rule.lines().map(str::trim).find(|l| l.starts_with(&format!("{name}:"))).unwrap();
            line.split_once(':').unwrap().1.split("//").next().unwrap().trim().to_owned()
        };
        assert_eq!(number(&field("len")), LEN as u64);
        let mut words = Vec::new();
        let list = rule.split("words: &[").nth(1).unwrap();
        for line in list.lines().map(|l| l.split("//").next().unwrap().trim()) {
            let (line, end) = match line.split_once(']') {
                Some((line, _)) => (line, true),
                None => (line, false),
            };
            words.extend(line.split(',').map(str::trim).filter(|w| !w.is_empty()).map(|w| number(w) as u32));
            if end {
                break;
            }
        }
        rules.push(Rule {
            from: number(&field("from")) as usize,
            to: number(&field("to")) as usize,
            every_host: field("every_host").trim_end_matches(',') == "true",
            words,
        });
    }
    rules
}

fn rule(from: usize) -> Rule {
    rules().into_iter().find(|r| r.from == from).unwrap_or_else(|| panic!("no rule at {from:#x}"))
}

/// `words` in SP3 syntax (the program is of 64-lane waves).
fn text(words: &[u32]) -> Vec<String> {
    text_at(0, words)
}

/// `words`, which start at `at` in their program, in SP3 syntax, with a branch as its name and
/// its target's place in the program (`s_branch 0xc0`): a branch's word holds the distance in
/// words from the instruction after it.
fn text_at(at: usize, words: &[u32]) -> Vec<String> {
    const S_NOP: u32 = 0xBF80_0000;
    let own = |w: u32| matches!(w >> 16, 0xBF81 | 0xBF82 | 0xBF84 | 0xBF85 | 0xBF87);
    // None of these rules' words is an instruction's second: each is decoded alone.
    let plain: Vec<u32> = words.iter().map(|&w| if own(w) { S_NOP } else { w }).collect();
    let mut bytes: Vec<u8> = plain.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(0xBF81_0000u32.to_le_bytes()); // s_endpgm, so the decoder ends there
    let insts = fidelity_shader::gfx10::decode(&bytes).unwrap();
    let mut out: Vec<String> = insts[..insts.len() - 1].iter().map(|i| i.text(true)).collect();
    // A line for each word that is an instruction of its own; a rule with a branch has no
    // instruction of two words.
    if words.iter().any(|&w| own(w)) {
        assert_eq!(out.len(), words.len(), "a branch among instructions of two words");
        for (k, &w) in words.iter().enumerate().filter(|(_, w)| own(**w)) {
            let to = (at + 4 * k + 4).wrapping_add_signed(4 * isize::from(w as u16 as i16));
            out[k] = match w >> 16 {
                0xBF81 => "s_endpgm".to_owned(),
                0xBF82 => format!("s_branch {to:#x}"),
                0xBF84 => format!("s_cbranch_scc0 {to:#x}"),
                0xBF85 => format!("s_cbranch_scc1 {to:#x}"),
                0xBF87 => format!("s_cbranch_vccnz {to:#x}"),
                _ => unreachable!(),
            };
        }
    }
    out
}

/// The registers of one lane as the rules' instructions see them.
#[derive(Default)]
struct Lane {
    r: HashMap<String, u32>,
    scc: bool,
}

impl Lane {
    fn get(&self, op: &str) -> u32 {
        match op.parse::<i64>() {
            Ok(n) => n as u32,
            Err(_) => *self.r.get(op).unwrap_or_else(|| panic!("{op} read before it is written")),
        }
    }

    fn run(&mut self, text: &str) {
        let (name, ops) = text.split_once(' ').unwrap();
        let ops: Vec<&str> = ops.split(", ").collect();
        let (a, b) = (ops.get(1).map(|o| self.get(o)), ops.get(2).map(|o| self.get(o)));
        let value = match name {
            "v_cvt_u32_f32" => f32::from_bits(a.unwrap()) as u32,
            "s_add_i32" | "v_add_nc_u32" => a.unwrap().wrapping_add(b.unwrap()),
            "s_sub_i32" => a.unwrap().wrapping_sub(b.unwrap()),
            "s_lshr_b32" => a.unwrap() >> b.unwrap(),
            "s_lshl_b32" => a.unwrap() << b.unwrap(),
            "s_and_b32" => a.unwrap() & b.unwrap(),
            // dst = b << a, dst = b >> a
            "v_lshlrev_b32" => b.unwrap() << a.unwrap(),
            "v_lshrrev_b32" => b.unwrap() >> a.unwrap(),
            "s_cmp_eq_u32" => {
                self.scc = self.get(ops[0]) == a.unwrap();
                return;
            }
            _ => panic!("instruction {text}"),
        };
        self.r.insert(ops[0].to_owned(), value);
    }
}

#[test]
fn the_five_rules_fill_their_stretches_and_no_other() {
    let rules = rules();
    assert_eq!(rules.len(), 5);
    let mut taken = vec![false; LEN];
    for r in &rules {
        assert!(r.every_host);
        assert_eq!((r.from % 4, r.to % 4), (0, 0));
        // The head has unused words, padded with s_nop, and the history one; the others fit
        // exactly, without erasing the next instruction.
        let padding = match r.from {
            0x88 => 16,
            0x11e8c => 1,
            _ => 0,
        };
        assert_eq!(r.to, r.from + 4 * (r.words.len() + padding), "{:#x}", r.from);
        assert!(r.to <= LEN);
        assert!(!taken[r.from..r.to].contains(&true), "{:#x}", r.from);
        taken[r.from..r.to].fill(true);
    }
}

#[test]
fn water_history_halves_only_the_half_resolution_candidates() {
    let rule = rule(0x11e8c);
    assert_eq!(rule.to, 0x11ea8);
    let insts = text_at(rule.from, &rule.words);
    assert_eq!(
        insts,
        [
            "s_and_b64 vcc, exec, s[6:7]",
            "v_cvt_u32_f32 v14, v14",
            "v_cvt_u32_f32 v15, v15",
            "s_cbranch_vccnz 0x11f48",
            "v_lshrrev_b32 v14, 1, v14",
            "v_lshrrev_b32 v15, 1, v15",
        ]
    );
    // The width comparison is uniform. At full resolution the branch takes the converted pair
    // directly to 0x11f48; at half resolution the reconstruction at 0x11ea8 gets the title's
    // halved texel pair.
    for (cx, cy) in [(1u32, 1u32), (1280, 719), (3838, 2158), (16382, 16382)] {
        for x in cx - 1..=cx + 1 {
            for y in cy - 1..=cy + 1 {
                let mut lane = Lane::default();
                lane.r.insert("v14".to_owned(), (x as f32).to_bits());
                lane.r.insert("v15".to_owned(), (y as f32).to_bits());
                for inst in &insts[1..3] {
                    lane.run(inst);
                }
                assert_eq!((lane.get("v14"), lane.get("v15")), (x, y));
                for inst in &insts[4..] {
                    lane.run(inst);
                }
                let old = |p: u32| (0.5 * p as f32) as u32;
                assert_eq!((lane.get("v14"), lane.get("v15")), (old(x), old(y)));
            }
        }
    }
}

#[test]
fn water_depth_and_normal_tap_inputs_at_adjacent_tiles() {
    // PoolBoyVI's VODKA #1285 (f9b352b3) documents the title's loop head and its offset pairs:
    // the word after the shifts (0x1d8, the title's) and the pairs of its table at 0x131e0.
    // This characterizes addresses, not which samples contribute.
    const PAIRS: [u32; 8] = [0, 0, 1, 0, 0, 1, 1, 1];
    let head = text(&rule(0x88).words);
    let mut coords = text(&rule(0x1d0).words);
    coords.extend(text(&[0x8F02_814A]));
    assert_eq!(coords[2], "s_lshl_b32 s2, s74, 1");

    // Last and first columns across x = 32, at the bottom of the tiles, from the trace texels
    // directly. At full resolution the left lane's +1 taps reach the next tile even though its
    // only store is at x = 31.
    for (scale, group, (x, y), (px, py)) in [
        (1u32, 0, (15, 23), (30, 46)),
        (1, 1, (16, 23), (32, 46)),
        (2, 3, (31, 47), (31, 47)),
        (2, 6, (32, 47), (32, 47)),
    ] {
        let mut lane = Lane::default();
        for (reg, value) in [("s75", scale), ("s16", scale * scale), ("s10", group), ("v10", x), ("v11", y)] {
            lane.r.insert(reg.to_owned(), value);
        }
        for inst in head.iter().chain(&coords[..2]) {
            lane.run(inst);
        }
        assert_eq!((lane.get("v10"), lane.get("v11")), (x, y));
        assert_eq!((lane.get("v0"), lane.get("v1")), (px, py));
        for pass in 0..4 {
            lane.r.insert("s74".to_owned(), pass);
            lane.run(&coords[2]);
            let index = lane.get("s2") as usize;
            assert_eq!(index, 2 * pass as usize);
            // s0 + v0 and s1 + v1 at 0x210 and 0x214.
            let tap = (PAIRS[index] + lane.get("v0"), PAIRS[index + 1] + lane.get("v1"));
            assert_eq!(tap, (px + pass % 2, py + pass / 2), "scale {scale}, texel ({x}, {y}), pass {pass}");
        }
    }
}

#[test]
fn water_writes_each_pixel_once_at_both_resolutions() {
    let head = text(&rule(0x88).words);
    let shifts = text(&rule(0x1d0).words);
    // The packed path must land on the same instruction as the unpacked path's fallthrough.
    // The store and the branch are checked apart: the image instruction has two words.
    let packed = rule(0x12f7c);
    assert_eq!(text_at(packed.from, &packed.words), ["s_branch 0x12f8c"]);
    let tail = rule(0x12f8c);
    assert_eq!((tail.from, tail.to), (0x12f8c, 0x12fa4));
    assert_eq!(&tail.words[..2], &[0x4A0C_0081, 0x87EA_087E]);
    let compare = text(&tail.words[2..3]);
    assert_eq!(compare, ["s_cmp_eq_u32 s96, 0"]);
    assert_eq!(&tail.words[3..5], &[0xF020_1F08, 0x0000_0D00]);
    assert_eq!(text_at(tail.to - 4, &tail.words[5..]), ["s_cbranch_scc1 0x131d4"]);

    // `s75`: 1 at half resolution, 2 at full; `s16` the groups of a tile; `s10` the group.
    for scale in [1u32, 2] {
        let groups = scale * scale;
        let mut pixels = std::collections::HashSet::new();
        for group in 0..groups * 2 {
            for thread in 0..64 {
                let mut lane = Lane::default();
                for (name, value) in [("s75", scale), ("s16", groups), ("s10", group)] {
                    lane.r.insert(name.to_owned(), value);
                }
                for inst in &head {
                    lane.run(inst);
                }
                let tile = lane.get("s6");
                let quarter = lane.get("s17");
                assert_eq!((tile, quarter), (group / groups, group % groups));
                // Adjacent 16 x 16 output tiles. The title adds the quarter's 8 x 8 origin and
                // the lane's coordinates before the shifts.
                let x = tile * scale * 8 + quarter % scale * 8 + thread % 8;
                let y = quarter / scale * 8 + thread / 8;
                lane.r.insert("v10".to_owned(), x);
                lane.r.insert("v11".to_owned(), y);
                for inst in &shifts {
                    lane.run(inst);
                }
                assert_eq!((lane.get("v10"), lane.get("v11")), (x, y));
                let base = (lane.get("v0"), lane.get("v1"));
                assert_eq!(base, (x * 2 / scale, y * 2 / scale));
                lane.run(&compare[0]);
                let side = if lane.scc { 1 } else { 2 };
                assert_eq!(side, 2 / scale);
                for dy in 0..side {
                    for dx in 0..side {
                        let pixel = (base.0 + dx, base.1 + dy);
                        assert!(pixel.0 < 32 && pixel.1 < 16 && pixels.insert(pixel), "{pixel:?}");
                    }
                }
            }
        }
        assert_eq!(pixels.len(), 32 * 16);
    }
}
