//! The sign of the hit distance the reflections' two spatial filters store, by the
//! rules of `code.rs` that name `s[100:101]`, `s100` or a thread's mark (`v56` in
//! SpatialFilter_Std, `v66` in SpatialFilter).
//!
//! A filter stores a texel's hit distance times -1 where the sum of its samples'
//! weights is above 0, and times +1 where it is not: a flag (`v7` [`v10`]) is set to 0,
//! set to 1 where the sum is divided by, and picks the sign. Its resolve takes the
//! absolute value. With the raw reflections' rules (`reflection_raw.rs`) a pixel with a
//! ray of its own and a pixel the filter fills from its neighbours' rays both have a
//! sum above 0, so the sign no longer tells them apart, and Ray Reconstruction's guides
//! (`larp_gpu`'s `rr/convert.hlsl`) took both as rays of their own.
//!
//! The rules: while the layer's word (user-data dword 6, `s6` as the program is
//! entered) is 31, the flag is set only where the distance is the pixel's own ray's;
//! while it is 0, wherever the title's is. Offsets are SpatialFilter_Std's, with
//! SpatialFilter's in brackets; what a rule replaces is held here as the title's words,
//! as `reflection_raw.rs` does.
//!
//! Here, not in `src/`, and read from the text of the data file, as that test does; the
//! same layout of `code.rs` is assumed (`Code {`, `fnv: 0x..,`, `from: 0x..,` and
//! `to: 0x..,` each on one line, `words: &[` closed by `]` outside comments).

use std::collections::HashMap;
use std::path::Path;

const STD: &str = "0x5760_82ff_a6c8_171c"; // 63381c3250b287fa, SpatialFilter_Std
const FULL: &str = "0x0af3_8db4_05c5_9ec3"; // ff6fdf23ce0b9048, SpatialFilter

/// What differs between the two builds: the mark, which is the first VGPR past those
/// the build's header gives it (56 and 66), the flag, and the places.
struct Build {
    fnv: &'static str,
    mark: &'static str,
    flag: &'static str,
    /// The `v_nop` after the pixel's word is loaded, before bit 29 is tested.
    init: usize,
    /// The first `s_nop` where a pixel with a ray of its own has the count 0 (the raw
    /// reflections' rule ends there).
    own: usize,
    /// Where the title sets the flag to 1.
    flag_at: usize,
    /// The `s_nop` after the `v_min_f32` with which a ray that missed takes a
    /// neighbour's distance.
    fill: usize,
    /// The title's words at `flag_at`: `v_mov_b32 flag, 1`.
    title_flag: u32,
    /// The title's words where the flag is read and picks the sign.
    title_read: [u32; 3],
}

const BUILDS: [Build; 2] = [
    Build {
        fnv: STD,
        mark: "v56",
        flag: "v7",
        init: 0x694,
        own: 0x738,
        flag_at: 0x10fc,
        fill: 0x1294,
        title_flag: 0x7E0E_0281,
        title_read: [0x7D8A_0E80, 0xD501_000A, 0x01A9_E6F2],
    },
    Build {
        fnv: FULL,
        mark: "v66",
        flag: "v10",
        init: 0x2810,
        own: 0x2874,
        flag_at: 0x338c,
        fill: 0x3524,
        title_flag: 0x7E14_0281,
        title_read: [0x7D8A_1480, 0xD501_000A, 0x01A9_E6F2],
    },
];

const S_NOP: u32 = 0xBF80_0000;
const V_NOP: u32 = 0x7E00_0000;

/// A rule of `code.rs`: its place in the table (among all rules), the bytes it
/// replaces and its words.
struct Rule {
    nth: usize,
    from: usize,
    to: usize,
    words: Vec<u32>,
}

impl Rule {
    /// Its instructions ([`text_at`]).
    fn text(&self) -> Vec<String> {
        text_at(self.from, &self.words)
    }

    /// Whether it is one of the sign's: it names the mask or a mark.
    fn of_the_sign(&self) -> bool {
        self.text().iter().any(|t| ["s[100:101]", "s100", "v56", "v66"].iter().any(|r| t.contains(r)))
    }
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
    for (nth, rule) in text.split("Code {").skip(1).enumerate() {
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
        rules.push(Rule { nth, from: field(rule, "from"), to: field(rule, "to"), words });
    }
    assert!(!rules.is_empty(), "no rule with fnv {fnv}");
    rules
}

/// The sign's rules of a build, in table order: the head's, the mark's two, the flag's
/// and the fill's.
fn sign_rules(fnv: &str) -> [Rule; 5] {
    let sign: Vec<Rule> = rules(fnv).into_iter().filter(Rule::of_the_sign).collect();
    sign.try_into().unwrap_or_else(|r: Vec<Rule>| panic!("{fnv}: {} rules of the sign", r.len()))
}

/// `words`, which start at `at` in their program, in SP3 syntax (the programs are of
/// 64-lane waves), with a branch as its name and its target's place in the program: a
/// branch's word holds the distance in words from the instruction after it, and the
/// decoder takes no branch out of what it is given. (As `reflection_raw.rs` has it: the
/// sign's rules have no branch, the tiles' have.)
fn text_at(at: usize, words: &[u32]) -> Vec<String> {
    let own = |w: u32| matches!(w >> 16, 0xBF81 | 0xBF82 | 0xBF84 | 0xBF85 | 0xBF88);
    let plain: Vec<u32> = words.iter().map(|&w| if own(w) { S_NOP } else { w }).collect();
    let mut bytes: Vec<u8> = plain.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(0xBF81_0000u32.to_le_bytes()); // s_endpgm, so the decoder ends there
    let insts = fidelity_shader::gfx10::decode(&bytes).unwrap();
    let mut out: Vec<String> = insts[..insts.len() - 1].iter().map(|i| i.text(true)).collect();
    if words.iter().any(|&w| own(w)) {
        // A line a word: no instruction of two words beside a branch.
        assert_eq!(out.len(), words.len(), "a branch among instructions of two words");
        for (k, &w) in words.iter().enumerate().filter(|(_, w)| own(**w)) {
            let to = (at + 4 * k + 4).wrapping_add_signed(4 * isize::from(w as u16 as i16));
            out[k] = match w >> 16 {
                0xBF81 => "s_endpgm".to_owned(),
                0xBF82 => format!("s_branch {to:#x}"),
                0xBF84 => format!("s_cbranch_scc0 {to:#x}"),
                0xBF85 => format!("s_cbranch_scc1 {to:#x}"),
                _ => format!("s_cbranch_execz {to:#x}"),
            };
        }
    }
    out
}

#[test]
fn each_rule_takes_a_word_the_title_has_nothing_in_but_the_flags() {
    for b in &BUILDS {
        let [head, init, own, flag, fill] = sign_rules(b.fnv);
        let at = |r: &Rule| (r.from, r.to);
        assert_eq!(at(&head), (0x20, 0x28), "{}", b.fnv);
        assert_eq!(head.text(), ["s_cmp_eq_u32 s6, 0", "s_cselect_b64 s[100:101], -1, 0"], "{}", b.fnv);
        assert_eq!(at(&init), (b.init, b.init + 4), "{}", b.fnv);
        assert_eq!(init.text(), [format!("v_mov_b32 {}, s100", b.mark)], "{}", b.fnv);
        assert_eq!(at(&own), (b.own, b.own + 4), "{}", b.fnv);
        assert_eq!(own.text(), [format!("v_mov_b32 {}, -1", b.mark)], "{}", b.fnv);
        assert_eq!(at(&flag), (b.flag_at, b.flag_at + 4), "{}", b.fnv);
        assert_eq!(flag.text(), [format!("v_mov_b32 {}, {}", b.flag, b.mark)], "{}", b.fnv);
        assert_eq!(at(&fill), (b.fill, b.fill + 4), "{}", b.fnv);
        assert_eq!(fill.text(), [format!("v_and_b32 {f}, s100, {f}", f = b.flag)], "{}", b.fnv);
        // What they replace: the title's `v_nop` and `s_nop`, and where it sets the flag
        // to 1 (which, with what reads it, is held here as the title's words).
        assert_eq!(text_at(b.init, &[V_NOP]), ["v_nop"]);
        assert_eq!(text_at(b.own, &[S_NOP]), ["s_nop 0x0000"]);
        assert_eq!(text_at(b.flag_at, &[b.title_flag]), [format!("v_mov_b32 {}, 1", b.flag)], "{}", b.fnv);
        assert_eq!(
            text_at(0, &b.title_read),
            [format!("v_cmp_ne_u32 vcc, 0, {}", b.flag), "v_cndmask_b32 v10, 1.0, -1.0, vcc".to_owned()],
            "{}: the one reader: a flag not 0 is a distance times -1",
            b.fnv
        );
        // Each fills its stretch: nothing but its words is written.
        for r in [&head, &init, &own, &flag, &fill] {
            assert_eq!(r.to - r.from, 4 * r.words.len(), "{}: the rule at {:#x}", b.fnv, r.from);
        }
    }
}

#[test]
fn the_head_comes_after_the_tiles_and_the_raw_reflections_word() {
    for b in &BUILDS {
        let all = rules(b.fnv);
        let [head, ..] = sign_rules(b.fnv);
        // The tiles' rule of the head, 0x0..0x28: its words take 0x0..0x1c and the raw
        // reflections' word 0x1c. Rules are written in table order, each with `s_nop`
        // after its words, so this one has to come after the tiles' rule; it is once a
        // group, before the passes' loop comes back in at 0x28.
        let tiles = all.iter().find(|r| r.from == 0).unwrap();
        assert_eq!((tiles.from, tiles.to, tiles.words.len()), (0x0, 0x28, 7), "{}", b.fnv);
        assert!(tiles.nth < head.nth, "{}", b.fnv);
        let word = all.iter().find(|r| r.from == 0x1c).unwrap();
        assert_eq!(word.text(), ["s_mov_b32 s97, s6"], "{}", b.fnv);
        // No other rule lies in any of the sign's stretches but the tiles' padding.
        for r in sign_rules(b.fnv) {
            let over: Vec<usize> = all
                .iter()
                .filter(|o| o.nth != r.nth && o.from < r.to && r.from < o.to)
                .map(|o| o.from)
                .collect();
            let want: &[usize] = if r.from == 0x20 { &[0x0] } else { &[] };
            assert_eq!(over, want, "{}: the rule at {:#x}", b.fnv, r.from);
        }
    }
}

#[test]
fn only_these_rules_name_the_mask_and_the_marks() {
    for b in &BUILDS {
        let sign = sign_rules(b.fnv);
        let mut written = Vec::new();
        for rule in rules(b.fnv) {
            let text = rule.text();
            let mine = sign.iter().any(|s| s.nth == rule.nth);
            assert_eq!(rule.of_the_sign(), mine, "{}: the rule at {:#x}", b.fnv, rule.from);
            // An instruction's first operand is what it writes.
            for t in text {
                let first = t.split_once(' ').map_or("", |(_, ops)| ops.split(", ").next().unwrap()).to_owned();
                if ["s[100:101]", "s100", "v56", "v66"].contains(&first.as_str()) {
                    written.push(t);
                }
            }
        }
        // The mask once, as the program is entered; the mark where each pixel of the pass
        // starts, and again where it has a ray of its own.
        assert_eq!(
            written,
            [
                "s_cselect_b64 s[100:101], -1, 0".to_owned(),
                format!("v_mov_b32 {}, s100", b.mark),
                format!("v_mov_b32 {}, -1", b.mark),
            ],
            "{}",
            b.fnv
        );
    }
}

/// A lane's registers, as the rules leave them.
#[derive(Clone, Default)]
struct Lane {
    regs: HashMap<String, u32>,
    scc: bool,
}

impl Lane {
    fn get(&self, op: &str) -> u32 {
        match op.parse::<i32>() {
            Ok(n) => n as u32,
            Err(_) => *self.regs.get(op).unwrap_or_else(|| panic!("{op} read before it is written")),
        }
    }

    /// Runs the instructions the sign's rules hold.
    fn run(&mut self, text: &[String]) {
        for t in text {
            let (name, ops) = t.split_once(' ').unwrap();
            let ops: Vec<&str> = ops.split(", ").collect();
            match name {
                "s_cmp_eq_u32" => self.scc = self.get(ops[0]) == self.get(ops[1]),
                "s_cselect_b64" => {
                    // A 64-bit inline constant: -1 is all ones in both halves.
                    let v = if self.scc { self.get(ops[1]) } else { self.get(ops[2]) };
                    let (lo, hi) = ops[0].trim_start_matches("s[").trim_end_matches(']').split_once(':').unwrap();
                    self.regs.insert(format!("s{lo}"), v);
                    self.regs.insert(format!("s{hi}"), v);
                }
                "v_mov_b32" => {
                    let v = self.get(ops[1]);
                    self.regs.insert(ops[0].to_owned(), v);
                }
                "v_and_b32" => {
                    let v = self.get(ops[1]) & self.get(ops[2]);
                    self.regs.insert(ops[0].to_owned(), v);
                }
                _ => panic!("{t}: not one of the sign's"),
            }
        }
    }
}

/// A pixel of a pass, as far as the flag goes.
#[derive(Clone, Copy, Debug)]
struct Pixel {
    /// Bit 29 of its word clear: a ray of its own this frame.
    own: bool,
    /// Its count of its neighbours' samples, as the title makes it.
    count: u32,
    /// Its sum of weights above 0 (the filter divides by it).
    weighed: bool,
    /// Its distance is 10000.0 where the filter looks for a neighbour's, and a
    /// neighbour with a ray of its own and a distance from 0 to under 10000.0 is found.
    fill: bool,
}

/// The sign a filter stores the pixel's hit distance with: -1 or +1, by the rules of
/// `b` with the word `word`.
fn sign(b: &Build, word: u32, p: Pixel) -> i32 {
    let [head, init, own, flag, fill] = sign_rules(b.fnv).map(|r| r.text());
    let mut lane = Lane::default();
    lane.regs.insert("s6".to_owned(), word);
    lane.run(&head);
    lane.run(&init);
    // The raw reflections' shift, where only the pixels with a ray of their own are in
    // EXEC; then the count's branch.
    if p.own && p.count >> (word & 31) == 0 {
        lane.run(&own);
    }
    lane.regs.insert(b.flag.to_owned(), 0);
    if p.weighed {
        lane.run(&flag);
    }
    if p.fill {
        lane.run(&fill);
    }
    if lane.get(b.flag) != 0 { -1 } else { 1 }
}

#[test]
fn the_sign_is_the_titles_while_the_word_is_0_and_says_a_rays_own_while_it_is_31() {
    let mut pixels = Vec::new();
    for own in [false, true] {
        for count in [0u32, 2, 8, 255] {
            for weighed in [false, true] {
                for fill in [false, true] {
                    pixels.push(Pixel { own, count, weighed, fill });
                }
            }
        }
    }
    for b in &BUILDS {
        for &p in &pixels {
            // The title's: -1 where the sum of weights is above 0.
            let title = if p.weighed { -1 } else { 1 };
            assert_eq!(sign(b, 0, p), title, "{}: {p:?}", b.fnv);
            // While Ray Reconstruction takes the frames: -1 only where the distance is a
            // ray's own. (Such a pixel's sum is its own sample's weight, 1.)
            let own = p.own && p.weighed && !p.fill;
            assert_eq!(sign(b, 31, p), if own { -1 } else { 1 }, "{}: {p:?}", b.fnv);
        }
    }
}
