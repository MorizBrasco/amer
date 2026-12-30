//! The reflections' two spatial filters and their opaque temporal resolve while DLSS
//! Ray Reconstruction takes the frames (`larp_gpu`'s `rr::raw`), by the rules of
//! `code.rs` that name `s97`; and, at GI Ultra, the resolve and the blur that run in
//! their place.
//!
//! The layer writes a word at user-data dword 6 of the three programs, which is `s6`
//! as a program is entered: 31 while Ray Reconstruction takes the frames, 0 otherwise.
//! The rules keep it in `s97` and shift one value of each program right by it:
//!
//! - the filters, a thread's count of its neighbours' samples, where only the pixels
//!   with a ray of their own are in EXEC: by 31 it is 0, and such a pixel takes its own
//!   ray alone, which is the title's path where the filter's radius is under a texel;
//! - the resolve, the weight of the earlier frames: by 31 it is 0.0, and the pixel
//!   stores this frame's colour.
//!
//! By 0 each value is the title's. What a rule replaces is held here as the title's
//! words, a few each, as `reflection_filter.rs` and `reflection_cache.rs` do.
//!
//! Here, not in `src/`, and read from the text of the data file, as those two do; the
//! same layout of `code.rs` is assumed (`Code {`, `fnv: 0x..,`, `from: 0x..,` and
//! `to: 0x..,` each on one line, `words: &[` closed by `]` outside comments).

use std::path::Path;

const STD: &str = "0x5760_82ff_a6c8_171c"; // 63381c3250b287fa, SpatialFilter_Std
const FULL: &str = "0x0af3_8db4_05c5_9ec3"; // ff6fdf23ce0b9048, SpatialFilter
const OPAQUE: &str = "0x425f_4f8e_ab8c_7578"; // 71883e40620a567a, the resolve
const ULTRA: &str = "0xe827_beb1_db4e_c962"; // 4031c6c05fa7ec48, the resolve at GI Ultra
const BLUR: &str = "0x6721_298c_9635_0f88"; // dce085c07b9414b6, BilateralBlur, after it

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

    /// Whether it is one of the raw reflections': it names `s97`.
    fn raw(&self) -> bool {
        self.text().iter().any(|t| t.contains("s97"))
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

/// The raw reflections' rules of a program, in table order: the one that keeps the
/// word and the one that shifts by it.
fn raw_rules(fnv: &str) -> [Rule; 2] {
    let raw: Vec<Rule> = rules(fnv).into_iter().filter(Rule::raw).collect();
    raw.try_into().unwrap_or_else(|r: Vec<Rule>| panic!("{fnv}: {} rules name s97", r.len()))
}

/// `words`, which start at `at` in their program, in SP3 syntax (the programs are of
/// 64-lane waves), with a branch as its name and its target's place in the program: a
/// branch's word holds the distance in words from the instruction after it, and the
/// decoder takes no branch out of what it is given.
fn text_at(at: usize, words: &[u32]) -> Vec<String> {
    const S_NOP: u32 = 0xBF80_0000;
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

/// What `v_lshrrev_b32 dst, s97, src` leaves in `dst` for `value` in `src` and `word`
/// in `s97`: the instruction shifts by the low five bits.
fn shifted(value: u32, word: u32) -> u32 {
    value >> (word & 31)
}

/// The word while Ray Reconstruction takes the frames (`larp_gpu`'s `rr::raw::ON`).
const ON: u32 = 31;

#[test]
fn each_program_keeps_the_word_before_anything_writes_s6() {
    // The filters: in the first word the tiles' rule of the head leaves as `s_nop`.
    for fnv in [STD, FULL] {
        let [keep, _] = raw_rules(fnv);
        assert_eq!((keep.from, keep.to), (0x1c, 0x20), "{fnv}");
        assert_eq!(keep.text(), ["s_mov_b32 s97, s6"], "{fnv}");
        // That rule: 0x0..0x28, of which its words take 0x0..0x1c. Rules are written in
        // table order, each with `s_nop` after its words, so this one has to come later.
        let all = rules(fnv);
        let head = all.iter().find(|r| r.from == 0).unwrap();
        assert_eq!((head.from, head.to, head.words.len()), (0x0, 0x28, 7), "{fnv}");
        assert!(head.from + 4 * head.words.len() <= keep.from && keep.to <= head.to, "{fnv}");
        assert!(head.nth < keep.nth, "{fnv}: the word's rule before the head's");
        // It runs once a group: the passes' loop comes back in behind it (0x28), and the
        // title's code first writes `s6` at 0x50 (`reflection_filter.rs`: "0x28-0x60, the
        // title's: `s6`").
        let back: Vec<String> =
            all.iter().flat_map(Rule::text).filter(|t| t.starts_with("s_branch 0x28")).collect();
        assert_eq!(back.len(), 1, "{fnv}");
        assert!(keep.to <= 0x28, "{fnv}");
    }
    // The resolve: its first three words are a `v_nop`. The 0.25 is the title's least
    // weight of the earlier frames, which the shift's word takes the place of below.
    let [keep, _] = raw_rules(OPAQUE);
    assert_eq!((keep.from, keep.to), (0x0, 0xc));
    assert_eq!(keep.text(), ["s_mov_b32 s97, s6", "s_mov_b32 s98, lit(0x3e800000)"]);
    assert_eq!(f32::from_bits(0x3e80_0000), 0.25);
    // `s6` is user-data dword 6 as a program is entered: the dword `larp_gpu` writes.
    for fnv in [STD, FULL, OPAQUE] {
        let [keep, _] = raw_rules(fnv);
        assert_eq!(keep.words[0], 0xBEE1_0306, "{fnv}");
    }
}

#[test]
fn only_these_rules_name_the_words_registers() {
    // `s97` and `s98` are the raw reflections' alone among the three programs' rules: the
    // stores have `s90`, the tiles `s91`-`s96`. (That the title's code names neither is
    // read from its listing, which is not kept here.)
    for (fnv, writes) in [
        (STD, &["s_mov_b32 s97, s6"][..]),
        (FULL, &["s_mov_b32 s97, s6"][..]),
        (OPAQUE, &["s_mov_b32 s97, s6", "s_mov_b32 s98, lit(0x3e800000)"][..]),
        (ULTRA, &["s_mov_b32 s97, s7", "s_mov_b32 s98, lit(0x3f666666)"][..]),
        (BLUR, &["s_mov_b32 s97, s6"][..]),
    ] {
        let mut written = Vec::new();
        for rule in rules(fnv) {
            let text = rule.text();
            let names = text.iter().any(|t| t.contains("s97") || t.contains("s98"));
            assert_eq!(names, rule.raw(), "{fnv}: the rule at {:#x}", rule.from);
            // An instruction's first operand is what it writes.
            written.extend(text.into_iter().filter(|t| {
                let first = t.split_once(' ').map_or("", |(_, ops)| ops.split(", ").next().unwrap());
                first == "s97" || first == "s98"
            }));
        }
        // Each is written once, as the program is entered, and only read after.
        assert_eq!(written, writes, "{fnv}");
    }
}

#[test]
fn a_pixel_with_a_ray_of_its_own_takes_no_neighbours_sample() {
    // (the program, where, the count's register, the saved mask, the branch's target)
    for (fnv, at, count, mask, to) in
        [(STD, 0x728, "v32", "s[24:25]", 0x75c), (FULL, 0x2864, "v17", "s[42:43]", 0x2898)]
    {
        let [_, shift] = raw_rules(fnv);
        assert_eq!((shift.from, shift.to), (at, at + 0x10), "{fnv}");
        assert_eq!(
            shift.text(),
            [
                format!("v_lshrrev_b32 {count}, s97, {count}"),
                format!("s_mov_b64 {mask}, exec"),
                format!("v_cmpx_eq_u32 exec, 0, {count}"),
                format!("s_cbranch_execz {to:#x}"),
            ],
            "{fnv}"
        );
    }
    // What the rules replace: the title's three instructions and a wait. The three are the
    // rule's last three, one word further on, and the branch still goes where it went.
    for (fnv, title) in [
        (STD, [0xBE98_047E, 0x7DA4_4080, 0xBF88_000A, 0xBF8C_C07F]),
        (FULL, [0xBEAA_047E, 0x7DA4_2280, 0xBF88_000A, 0xBF8C_C07F]),
    ] {
        let [_, shift] = raw_rules(fnv);
        let was = text_at(shift.from, &title);
        assert_eq!(was[3], "s_waitcnt lgkmcnt(0)", "{fnv}");
        assert_eq!(shift.text()[1..], was[..3], "{fnv}");
        assert_eq!(shift.words[1..3], title[..2], "{fnv}");
        assert_eq!(shift.words[3], title[2] - 1, "{fnv}: the branch, a word shorter");
    }
}

#[test]
fn the_resolve_mixes_no_earlier_frame_in() {
    let [_, shift] = raw_rules(OPAQUE);
    assert_eq!((shift.from, shift.to), (0x1c84, 0x1c8c));
    assert_eq!(shift.text(), ["v_max_f32 v7, s98, v21", "v_lshrrev_b32 v7, s97, v7"]);
    // What it replaces: the title's `max` with the 0.25 as a literal, of two words.
    assert_eq!(text_at(0x1c84, &[0x200E_2AFF, 0x3E80_0000]), ["v_max_f32 v7, lit(0x3e800000), v21"]);
}

#[test]
fn a_rule_fills_its_stretch_and_only_the_word_lies_in_anothers() {
    for fnv in [STD, FULL, OPAQUE, ULTRA, BLUR] {
        let all = rules(fnv);
        for rule in raw_rules(fnv) {
            // No `s_nop` behind its words: nothing but its words is written.
            assert_eq!(rule.to - rule.from, 4 * rule.words.len(), "{fnv}: the rule at {:#x}", rule.from);
            let over: Vec<usize> = all
                .iter()
                .filter(|o| o.nth != rule.nth && o.from < rule.to && rule.from < o.to)
                .map(|o| o.from)
                .collect();
            // The filters' word is in the padding of the tiles' rule of the head (above).
            let want: &[usize] = if fnv != OPAQUE && rule.from == 0x1c { &[0x0] } else { &[] };
            assert_eq!(over, want, "{fnv}: the rule at {:#x}", rule.from);
        }
    }
}

#[test]
fn a_shift_by_the_word_is_the_titles_value_or_none() {
    // The filters' count: 0 where the radius is under a texel, else 2 to the title's most.
    for count in [0u32, 2, 3, 8, 16, 64, 255] {
        assert_eq!(shifted(count, 0), count);
        assert_eq!(shifted(count, ON), 0);
    }
    // The resolve's weight: a float from 0.25 to 0.98, or `1 - 1 / n`. Its sign bit is
    // clear, so by 31 its bits are 0, which is 0.0, and the colour stored,
    // `current + (history - current) * w` (three `v_fmac_f32`), is the current one.
    for n in 1..=64u32 {
        let w = (1.0 - 1.0 / n as f32).clamp(0.25, 0.98);
        assert_eq!(f32::from_bits(shifted(w.to_bits(), 0)).to_bits(), w.to_bits());
        let none = f32::from_bits(shifted(w.to_bits(), ON));
        assert_eq!(none.to_bits(), 0);
        for (current, history) in [(0.0f32, 1.0f32), (0.37, 12.5), (4096.0, 0.001), (1.0e-6, 65504.0)] {
            assert_eq!((history - current).mul_add(none, current), current);
        }
    }
}

#[test]
fn at_ultra_each_program_keeps_the_word_as_it_is_entered() {
    // The resolve reads dword 6 itself (`s6` at 0x1080, the title's argument) and writes
    // `s7` at 0x38 before reading it: its word is at dword 7. The blur writes `s6` at
    // 0x1c before reading it: its word is at dword 6. Both in their first `v_nop`.
    let [keep, _] = raw_rules(ULTRA);
    assert_eq!((keep.from, keep.to), (0x0, 0xc));
    assert_eq!(keep.text(), ["s_mov_b32 s97, s7", "s_mov_b32 s98, lit(0x3f666666)"]);
    assert_eq!(keep.words[0], 0xBEE1_0307);
    let [keep, _] = raw_rules(BLUR);
    assert_eq!((keep.from, keep.to), (0x0, 0xc));
    assert_eq!(keep.words, [0xBEE1_0306, 0xBF80_0000, 0xBF80_0000]);
    assert_eq!(keep.text()[0], "s_mov_b32 s97, s6");
}

#[test]
fn at_ultra_the_resolve_mixes_no_earlier_frame_in_where_the_pixel_has_a_ray() {
    let [keep, shift] = raw_rules(ULTRA);
    assert_eq!((shift.from, shift.to), (0x1e70, 0x1e98));
    // The title's: the weight without a ray this frame, 1.0 or 0.9 (a literal), then
    // `1 - 1 / n` made in `v11`, which `v_cndmask_b32 v13, v4, v11, s[20:21]` at 0x1e98
    // (not replaced) takes where the pixel has a ray.
    let title = [
        0xD501_0004, 0x0011_FEF2, 0x3F66_6666, 0x0E12_1909, 0x0818_0F10, 0x2012_12F2, 0x7E12_1109, 0x7E16_0B09,
        0x7E16_570B, 0x0816_16F2,
    ];
    let was = text_at(0x1e70, &title);
    assert_eq!(was[0], "v_cndmask_b32 v4, 1.0, lit(0x3f666666), s[4:5]");
    assert_eq!(was[7], "v_sub_f32 v11, 1.0, v11");
    let now = shift.text();
    // The literal is in `s98`, the seven after it a word earlier, and the shift last.
    assert_eq!(now[0], was[0].replace("lit(0x3f666666)", "s98"));
    assert_eq!(keep.words[1..], [0xBEE2_03FF, 0x3F66_6666]);
    assert_eq!(now[1..8], was[1..8]);
    assert_eq!(shift.words[2..9], title[3..10]);
    assert_eq!(now[8], "v_lshrrev_b32 v11, s97, v11");
    // `1 - 1 / n` for n frames kept is a float from 0 to 1: by 31 it is 0.0, by 0 itself.
    for n in 1..=64u32 {
        let w = 1.0 - 1.0 / n as f32;
        assert_eq!(f32::from_bits(shifted(w.to_bits(), ON)), 0.0);
        assert_eq!(shifted(w.to_bits(), 0), w.to_bits());
    }
}

#[test]
fn at_ultra_the_blur_takes_no_mean_by_the_word() {
    let [_, rule] = raw_rules(BLUR);
    assert_eq!((rule.from, rule.to), (0x110, 0x11c));
    assert_eq!(rule.text(), ["v_and_or_b32 v2, v2, 4, s97", "s_mov_b64 s[52:53], exec"]);
    // The title's: bit 2 of the packed word, the mask the store branch (0x788) takes back,
    // and a wait, a no-op in translation.
    let was = text_at(0x110, &[0x3604_0484, 0xBEB4_047E, 0xBF8C_C07F]);
    assert_eq!(was, ["v_and_b32 v2, 4, v2", "s_mov_b64 s[52:53], exec", "s_waitcnt lgkmcnt(0)"]);
    // `v_cmpx_eq_u32 exec, 0, v2` at 0x124 keeps the pixels that take the mean: by 0 the
    // bit is the title's, by 31 no pixel is kept.
    let tested = |packed: u32, word: u32| (packed & 4) | word;
    for packed in [0u32, 1, 4, 5, 0xffff_fffb] {
        assert_eq!(tested(packed, 0), packed & 4);
        assert_ne!(tested(packed, ON), 0);
    }
}
