//! The sun's shadow at the full rate: the two passes that sort the screen's tiles by
//! class give every tile the title traces the class of level 0, by the rules of
//! `code.rs` for 67353810417f6c19 (each group's count of each class's tiles) and
//! 4e9b58cc637d9272 (each tile written into the lists of its classes).
//!
//! In both, a tile to trace gets the class `22 + level`, made by one add; the rule makes
//! that add a move of 22. The two passes must agree: the second writes a tile into the
//! list the first counted it in. What a rule replaces is held here as the title's word,
//! one each, as `reflection_raw.rs` does.
//!
//! Here, not in `src/`, and read from the text of the data file, as that test does; the
//! same layout of `code.rs` is assumed (`Code {`, `fnv: 0x..,`, `from: 0x..,`, `to: 0x..,`
//! and `every_host: ..,` each on one line, `words: &[` closed by `]` outside comments).

use std::path::Path;

const COUNT: &str = "0xf674_d57a_15df_1e2c"; // 67353810417f6c19, 4800 bytes of code
const LISTS: &str = "0x4fdb_e2f0_c8d3_ea21"; // 4e9b58cc637d9272, 4544 bytes of code

/// A rule of `code.rs`: its place in the table (among all rules), its key's length,
/// the bytes it replaces, whether it holds on every host, and its words.
struct Rule {
    nth: usize,
    len: usize,
    from: usize,
    to: usize,
    every_host: bool,
    words: Vec<u32>,
}

/// Every rule of `code.rs`, in table order, with its `fnv` as written.
fn all_rules() -> Vec<(String, Rule)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash/code.rs");
    let text = std::fs::read_to_string(path).unwrap();
    let field = |rule: &str, name: &str| -> String {
        let value = rule.split(&format!("{name}: ")).nth(1).unwrap();
        value.split(',').next().unwrap().trim().to_owned()
    };
    let number = |value: String| match value.strip_prefix("0x") {
        Some(hex) => usize::from_str_radix(&hex.replace('_', ""), 16).unwrap(),
        None => value.replace('_', "").parse().unwrap(),
    };
    let mut rules = Vec::new();
    for (nth, rule) in text.split("Code {").skip(1).enumerate() {
        // (Some entries take their words from a constant: none of those is the sun's.)
        let mut words = Vec::new();
        let list = rule.split("words: &[").nth(1).unwrap_or("]");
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
        rules.push((
            field(rule, "fnv"),
            Rule {
                nth,
                len: number(field(rule, "len")),
                from: number(field(rule, "from")),
                to: number(field(rule, "to")),
                every_host: field(rule, "every_host") == "true",
                words,
            },
        ));
    }
    rules
}

/// The rules whose `fnv` is `fnv`, in table order.
fn rules(fnv: &str) -> Vec<Rule> {
    all_rules().into_iter().filter(|(f, _)| f == fnv).map(|(_, r)| r).collect()
}

/// `words` in SP3 syntax (the programs are of 64-lane waves).
fn text(words: &[u32]) -> Vec<String> {
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(0xBF81_0000u32.to_le_bytes()); // s_endpgm, so the decoder ends there
    let insts = fidelity_shader::gfx10::decode(&bytes).unwrap();
    insts[..insts.len() - 1].iter().map(|i| i.text(true)).collect()
}

/// (the program's key, its code's length, where the class is made, its register, the
/// title's word there)
const PASSES: [(&str, usize, usize, &str, u32); 2] =
    [(COUNT, 4800, 0x248, "v3", 0x4A06_0696), (LISTS, 4544, 0x244, "v5", 0x4A0A_0A96)];

#[test]
fn each_pass_makes_the_class_of_level_0_where_the_title_adds_the_level() {
    for (fnv, len, at, class, title) in PASSES {
        let rules = rules(fnv);
        assert_eq!(rules.len(), 1, "{fnv}: one rule");
        let rule = &rules[0];
        assert_eq!((rule.len, rule.from, rule.to), (len, at, at + 4), "{fnv}");
        // The title's add of the level to 22 becomes a move of 22 to the same register.
        assert_eq!(text(&[title]), [format!("v_add_nc_u32 {class}, 22, {class}")], "{fnv}");
        assert_eq!(text(&rule.words), [format!("v_mov_b32 {class}, 22")], "{fnv}");
    }
}

#[test]
fn the_two_passes_agree_on_every_host() {
    // The second pass writes a tile at a place the first pass's counts make, in the list of
    // the class the first counted it in: a host that took one rule and not the other would
    // write tiles over the lists of other classes.
    for (fnv, ..) in PASSES {
        assert!(rules(fnv).iter().all(|r| r.every_host), "{fnv}: on every host");
    }
    // And on the same class: what each move writes.
    let [count, lists] = PASSES.map(|(fnv, ..)| {
        let moved = text(&rules(fnv)[0].words).remove(0);
        moved.rsplit_once(", ").map(|(_, value)| value.to_owned()).unwrap()
    });
    assert_eq!((count.as_str(), lists.as_str()), ("22", "22"));
}

#[test]
fn a_rule_writes_its_word_alone_and_no_other_rule_is_there() {
    let all = all_rules();
    for (fnv, ..) in PASSES {
        let rule = &rules(fnv)[0];
        // No `s_nop` behind its word: nothing but its word is written.
        assert_eq!(rule.to - rule.from, 4 * rule.words.len(), "{fnv}");
        // No other rule has the program's key (its length and FNV-1a), so none overlaps.
        let same: Vec<usize> =
            all.iter().filter(|(f, r)| f == fnv && r.len == rule.len).map(|(_, r)| r.nth).collect();
        assert_eq!(same, [rule.nth], "{fnv}");
    }
}

/// The class the title gives a tile to trace (both passes, 0x1e8-0x248 and 0x1e4-0x244): `flags`
/// is the first dword of the pass's constants, `word` the tile's.
fn titles_class(flags: u32, word: u32) -> u32 {
    let bias = (flags >> 22) & 3;
    // One less where the tile's bit 6 and the constants' bit 18 are set (`s_max_i32` with 0).
    let less = word >> 6 & 1 == 1 && flags >> 18 & 1 == 1;
    let base = if less { bias.saturating_sub(1) } else { bias };
    // With the constants' bit 7, the tile's bits 4 and 5 are added and the sum held to 2.
    let own = (word >> 4 & 1) + (word >> 5 & 1);
    let level = if flags >> 7 & 1 == 1 { (base + own).min(2) } else { base };
    22 + level
}

#[test]
fn the_titles_classes_of_a_tile_to_trace_start_at_22_its_level_0() {
    let mut seen = std::collections::BTreeSet::new();
    for bias in 0..4u32 {
        for bits in 0..4u32 {
            let flags = bias << 22 | (bits & 1) << 7 | (bits >> 1 & 1) << 18;
            for tile in 0..8u32 {
                // bit 0: to trace; bits 4, 5: the tile's rate bits; bit 6: one level less.
                let word = 1 | (tile & 1) << 4 | (tile >> 1 & 1) << 5 | (tile >> 2 & 1) << 6;
                seen.insert(titles_class(flags, word));
            }
        }
    }
    // The title's classes of a tile to trace are 22 and up, each a level: 22 is level 0,
    // which it gives where nothing lowers the rate. The rule gives that one to every tile.
    assert_eq!(seen.iter().copied().min(), Some(22));
    assert_eq!(titles_class(0, 1), 22);
    assert!(seen.iter().all(|&c| (22..=25).contains(&c)));
}
