//! Issue #1474: the reflections' two temporal resolves keep a cache of reflection
//! texels in LDS that the console's builds index as `x * 8 + y`, which holds what
//! a thread group reads at half resolution only. The rules of `code.rs` make it
//! `x * 16 + y`, filled in three passes, with the samples' positions moved behind
//! the colours, and `lds_bytes.rs` gives both programs the LDS that takes.
//!
//! Here, not in `src/`, and read from the text of the two data files, as
//! `shadow_atlas.rs` does and for the reason it gives; the same layout of
//! `code.rs` is assumed (`Code {`, `fnv: 0x..,` on one line, `words: &[` closed
//! by `]` outside comments), and of `lds_bytes.rs` one entry a line.

use std::path::Path;

const OPAQUE: &str = "0x425f_4f8e_ab8c_7578"; // 71883e40620a567a
const ALPHA: &str = "0x4a91_3b36_d8c4_f41d"; // 34992f2b65a789a5

fn data(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash").join(name);
    std::fs::read_to_string(path).unwrap()
}

/// The words of every rule of the cache in `code.rs` whose `fnv` is `fnv`, in table
/// order: the rules that do not name `s97`, which are the raw reflections'
/// (`reflection_raw.rs`).
fn rule_words(fnv: &str) -> Vec<u32> {
    let code = data("code.rs");
    let mut all = Vec::new();
    for rule in code.split("Code {").skip(1) {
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
        if !text(&words).iter().any(|t| t.contains("s97")) {
            all.extend(words);
        }
    }
    assert!(!all.is_empty(), "no rule with fnv {fnv}");
    all
}

/// `words` in SP3 syntax (both programs are of 64-lane waves).
fn text(words: &[u32]) -> Vec<String> {
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(0xBF81_0000u32.to_le_bytes()); // s_endpgm, so the decoder ends there
    let insts = fidelity_shader::gfx10::decode(&bytes).unwrap();
    insts[..insts.len() - 1].iter().map(|i| i.text(true)).collect()
}

/// The LDS `lds_bytes.rs` gives the program whose code has `fnv`.
fn lds_bytes(fnv: &str) -> u32 {
    let text = data("lds_bytes.rs");
    let line = text
        .lines()
        .map(|l| l.split("//").next().unwrap())
        .find(|l| l.contains(fnv))
        .unwrap_or_else(|| panic!("no LDS for fnv {fnv}"));
    let fields: Vec<&str> = line.split(',').map(|f| f.trim().trim_matches(['(', ')'])).collect();
    fields[2].parse().unwrap()
}

#[test]
fn the_cache_has_sixteen_entries_a_column() {
    // 71883e40620a567a: the fill's (x, y) and entry, the position's store and the
    // test of three passes, then the reads (the pixel's own entry, a column's, and
    // the five positions).
    assert_eq!(
        text(&rule_words(OPAQUE)),
        [
            "v_and_b32 v11, 15, v7",
            "v_lshrrev_b32 v12, 4, v7",
            "v_lshl_add_u32 v11, v11, 4, v12",
            "ds_write_b32 v19, v12 offset:3332",
            "v_cmpx_le_u32 exec, lit(0x00000080), v7",
            "v_lshl_add_u32 v6, v12, 4, v11",
            "v_add_lshl_u32 v39, s12, v12, 4",
            "ds_read_b32 v43, v43 offset:3332",
            "ds_read_b32 v43, v43 offset:3332",
            "ds_read_b32 v43, v43 offset:3332",
            "ds_read_b32 v43, v43 offset:3332",
            "ds_read_b32 v42, v42 offset:3332",
        ]
    );
    // The words they replace: the title's 8 entries a column, positions at 4, one pass.
    assert_eq!(
        text(&[
            0x3616_0E87, 0x2C18_0E83, 0xD746_000B, 0x0431_070B, 0xD834_0004, 0x0000_0C13,
            0x7DA8_0EFF, 0xFFFF_FFC0,
        ]),
        [
            "v_and_b32 v11, 7, v7",
            "v_lshrrev_b32 v12, 3, v7",
            "v_lshl_add_u32 v11, v11, 3, v12",
            "ds_write_b32 v19, v12 offset:4",
            "v_cmpx_gt_u32 exec, lit(0xffffffc0), v7",
        ]
    );
    // 34992f2b65a789a5: the same, with its nine `<< 3` of an x.
    assert_eq!(
        text(&rule_words(ALPHA)),
        [
            "v_and_b32 v14, 15, v6",
            "v_lshrrev_b32 v15, 4, v6",
            "v_lshl_add_u32 v14, v14, 4, v15",
            "ds_write_b32 v21, v15 offset:3332",
            "v_cmpx_le_u32 exec, lit(0x00000080), v6",
            "v_lshl_add_u32 v9, v7, 4, v8",
            "v_add_lshl_u32 v27, v27, v7, 4",
            "ds_read_b32 v30, v30 offset:3332",
            "v_lshl_add_u32 v30, v27, 4, v8",
            "ds_read_b32 v30, v30 offset:3332",
            "v_add_lshl_u32 v28, v28, v7, 4",
            "ds_read_b32 v30, v30 offset:3332",
            "v_lshlrev_b32 v26, 4, v23",
            "v_lshlrev_b32 v25, 4, v24",
            "v_lshlrev_b32 v31, 4, v31",
            "ds_read_b32 v27, v27 offset:3332",
            "v_lshlrev_b32 v31, 4, v31",
            "ds_read_b32 v27, v27 offset:3332",
        ]
    );
}

/// The positions start behind the colours of entries 0..255 (three dwords each from
/// byte 260, which the rules leave where they are) and end inside the program's LDS.
#[test]
fn the_cache_fits_its_lds() {
    for fnv in [OPAQUE, ALPHA] {
        let offsets: Vec<u32> = text(&rule_words(fnv))
            .iter()
            .filter(|t| t.starts_with("ds_"))
            .map(|t| t.rsplit("offset:").next().unwrap().parse().unwrap())
            .collect();
        let positions = offsets[0];
        assert_eq!(offsets.len(), 6, "{fnv}: one store and five reads of a position");
        assert!(offsets.iter().all(|&o| o == positions), "{fnv}: {offsets:?}");
        assert!(
            positions.is_multiple_of(4) && positions >= 260 + 12 * 256,
            "{fnv}: positions at {positions}"
        );
        assert!(positions + 4 * 256 <= lds_bytes(fnv), "{fnv}: {} bytes of LDS", lds_bytes(fnv));
    }
}
