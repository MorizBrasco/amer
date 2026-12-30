//! Issue #2806: the shadow-mask atlas of the constant-cost local shadows is
//! written and read as `round(63 v) << 2 | min(class, 3)` by its seven
//! replacements and by the rule of the translated FullRes writer, so that the
//! tiled lighting's byte / 255 reads the visibility: the value above the class,
//! and the value itself. With its square root there (`round(63 sqrt(v)) << 2`,
//! as the console packs it and as the Checkerboard writer's rule still stores
//! it: its shortcut in `code.rs`) the lighting shows sqrt(v), a pixel 5% lit as
//! 22%. No replacement of the atlas keeps the console's `class << 6 | value`.
//!
//! The atlas's two denoise programs also store, in a lane of their eight lane
//! reads, the mean of the nine values: the console stores their sum, up to 9
//! where the byte's 6 bits hold 0..1.
//!
//! Here, not in `src/`: `emit/by_hash.rs` is among `fidelity_shader::sources`, and
//! a test added to it would change the key of every kept translation. The rules
//! are read from the text of `emit/by_hash/code.rs`, whose table is the
//! crate's own. That ties this test to the layout of `code.rs`: each rule
//! starting at `Code {`, its `fnv: 0x..,` on one line and its `words: &[`
//! list closed by `]` outside comments. A reflow of that file that breaks
//! these can fail this test without any regression in the rules.

use std::path::Path;

/// The words of every rule of `code.rs` whose `fnv` is `fnv`, in table order.
fn rule_words(fnv: &str) -> Vec<u32> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emit/by_hash/code.rs");
    let text = std::fs::read_to_string(path).unwrap();
    let mut words = Vec::new();
    for rule in text.split("Code {").skip(1) {
        if !rule.contains(&format!("fnv: {fnv},")) {
            continue;
        }
        let list = rule.split("words: &[").nth(1).unwrap();
        // Up to the list's `]`, past the comments (which name registers as `s[36:37]`).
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
    }
    assert!(!words.is_empty(), "no rule with fnv {fnv}");
    words
}

/// `words` in SP3 syntax.
fn text(words: &[u32]) -> Vec<String> {
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(0xBF81_0000u32.to_le_bytes()); // s_endpgm, so the decoder ends there
    let insts = fidelity_shader::gfx10::decode(&bytes).unwrap();
    insts[..insts.len() - 1]
        .iter()
        .map(|i| i.text(false))
        .collect()
}

#[test]
fn translated_writers_keep_the_visibility_in_the_high_bits() {
    // e6ac855a4cddb16d (ScreenSpaceOnlyCheckerboard) shifts the value it
    // stores with class 0 and puts the value above the class in the one it
    // encodes.
    assert_eq!(
        text(&rule_words("0x342a_9848_c7dc_1377")),
        [
            "s_and_b32 s39, s80, exec_lo",
            "s_mov_b32 s36, exec_lo",
            "v_fma_f32 v9, lit(0x427c0000), v9, 0.5",
            "v_cvt_u32_f32 v5, v9",
            "v_lshlrev_b32 v5, 2, v5",
            "v_lshl_or_b32 v6, v6, 2, v7",
        ]
    );
    // The Checkerboard rule merges two `s_and_b32`: the title's words it
    // replaces decode as s0 = s80 & exec_lo, s36 = exec_lo, s39 = exec_lo & s0,
    // so s39 (and SCC, s39 != 0) is s80 & exec_lo, what the merged one computes.
    assert_eq!(
        text(&[0x8700_7E50, 0xBEA4_037E, 0x8727_007E]),
        [
            "s_and_b32 s0, s80, exec_lo",
            "s_mov_b32 s36, exec_lo",
            "s_and_b32 s39, exec_lo, s0",
        ]
    );
    // eb9a057a81d18c42 (ScreenSpaceOnlyFullRes) squares the square root it is
    // given, rounds 63 times that and shifts it, class 0, with the exec save it
    // drops read from the one it keeps.
    assert_eq!(
        text(&rule_words("0x40c3_10aa_bce1_82f4")),
        [
            "s_mov_b64 s[36:37], exec",
            "v_mul_f32 v5, v5, v5",
            "v_mul_f32 v5, lit(0x427c0000), v5",
            "v_cvt_rpi_i32_f32 v5, v5",
            "v_lshlrev_b32 v5, 2, v5",
            "s_mov_b64 exec, s[36:37]",
        ]
    );
}

/// The FullRes writer's stored byte for a visibility `v`, as its rule computes it on the
/// square root the title gives it: `floor(63 (sqrt v)^2 + 0.5) << 2`, in f32 as the card does.
fn full_res_byte(v: f32) -> u32 {
    let root = v.sqrt();
    let x = 63.0f32 * (root * root);
    // v_cvt_rpi_i32_f32: floor(x + 0.5), 0 for NaN.
    let r = if x.is_nan() { 0 } else { (x + 0.5).floor() as i32 as u32 };
    r << 2
}

#[test]
fn full_res_writer_stores_the_value_itself() {
    // The value above the two class bits is v rounded to 6 bits, as the replacements read it
    // (times 1/63), and the lighting's byte / 255 is v to within 5/255 (that rounding, and 252
    // for 1), not sqrt(v): 5% lit shows as 5%, not 22%.
    for i in 0..=1000 {
        let v = i as f32 / 1000.0;
        let byte = full_res_byte(v);
        assert_eq!(byte & 3, 0, "{v}: class bits");
        let value = byte >> 2;
        assert!(value <= 63, "{v}: {byte}");
        assert!((value as f32 / 63.0 - v).abs() <= 0.5 / 63.0 + 1e-6, "{v}: read as {value}/63");
        let shown = byte as f32 / 255.0;
        assert!((shown - v).abs() <= 5.0 / 255.0, "{v}: shown as {shown}");
    }
    assert_eq!(full_res_byte(0.05) >> 2, 3);
    assert_eq!(full_res_byte(1.0) >> 2, 63);
    assert_eq!(full_res_byte(0.0), 0);
    assert_eq!(full_res_byte(f32::NAN), 0);
}

#[test]
fn replacements_keep_the_visibility_in_the_high_bits() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../hustler-pc/shaders/fidelity");
    for hash in [
        "96ccb14ef981fd85",
        "0e64f14fae060d04",
        "002e93a6cc2aa355",
        "07c93bfb77fecebb",
        "dbdbf36298727135",
        "b1eb5db361c10621",
        "c07823591d4c66c0",
    ] {
        let text = std::fs::read_to_string(dir.join(format!("{hash}.compute.hlsl"))).unwrap();
        let code: Vec<&str> = text
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect();
        let stores = code.iter().filter(|l| l.contains("mad(63.0f")).count();
        let ours = code
            .iter()
            .filter(|l| l.contains("mad(63.0f") && l.contains("<< 2u) |"))
            .count();
        assert!(
            stores > 0 && stores == ours,
            "{hash}: {ours} of {stores} stores ours"
        );
        let class_at_6 = code.iter().any(|l| l.contains(">> 6u) & 3u"));
        assert!(!class_at_6, "{hash} reads the class at bit 6");
    }
}

/// Whether `line` is `precise float _a = _b * _b;`: a value times itself. A comment
/// after the statement does not hide it.
fn squares(line: &str) -> bool {
    let statement = line.split("//").next().unwrap_or(line).trim();
    let Some(rest) = statement.strip_prefix("precise float _") else {
        return false;
    };
    let Some((_, product)) = rest.split_once(" = ") else {
        return false;
    };
    let Some((a, b)) = product.strip_suffix(';').and_then(|p| p.split_once(" * ")) else {
        return false;
    };
    a == b && a.starts_with('_')
}

#[test]
fn replacements_store_the_value_itself() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../hustler-pc/shaders/fidelity");
    // Each program's reads and stores of the atlas.
    for (hash, reads, stores) in [
        ("96ccb14ef981fd85", 8, 4),
        ("0e64f14fae060d04", 4, 4),
        ("002e93a6cc2aa355", 2, 2),
        ("07c93bfb77fecebb", 1, 1),
        ("dbdbf36298727135", 2, 2),
        ("b1eb5db361c10621", 9, 2),
        ("c07823591d4c66c0", 9, 2),
    ] {
        let text = std::fs::read_to_string(dir.join(format!("{hash}.compute.hlsl"))).unwrap();
        let code: Vec<&str> = text
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect();
        // A store rounds 63 times the value: no square root of it.
        let stored: Vec<&&str> = code.iter().filter(|l| l.contains("mad(63.0f")).collect();
        assert_eq!(stored.len(), stores, "{hash}: stores");
        for line in stored {
            assert!(
                !line.contains("sqrt("),
                "{hash} stores a square root: {}",
                line.trim()
            );
        }
        // A read takes the 6 bits times 1/63, 0 kept as 0, and that is the value: the
        // statement after those two does not square it.
        let read: Vec<usize> = (0..code.len())
            .filter(|&i| code[i].contains("0.01587301678955554962158203125f * "))
            .collect();
        assert_eq!(read.len(), reads, "{hash}: reads");
        for i in read {
            assert!(
                code[i + 1].contains("== 0.0f) ? 0.0f : "),
                "{hash}: {}",
                code[i + 1].trim()
            );
            assert!(
                !squares(code[i + 2]),
                "{hash} squares a read: {}",
                code[i + 2].trim()
            );
        }
    }
    assert!(squares("    precise float _15974 = _15970 * _15970;"));
    assert!(squares(
        "    precise float _15974 = _15970 * _15970; // squared"
    ));
    assert!(!squares("    precise float _15974 = _15970; // no square"));
    assert!(!squares("    precise float _15967 = 0.5f * _15966;"));
}

/// The names in `precise float _m = <1/9> * _s;`: (`_m`, `_s`).
fn ninth(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim().strip_prefix("precise float ")?;
    let (mean, product) = rest.split_once(" = ")?;
    let sum = product
        .strip_prefix("0.111111111938953399658203125f * ")?
        .strip_suffix(';')?;
    (mean.starts_with('_') && sum.starts_with('_')).then_some((mean, sum))
}

#[test]
fn denoise_stores_the_mean_of_the_nine_lanes() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../hustler-pc/shaders/fidelity");
    // The two denoise programs, and whether a group of the program is two tiles.
    for (hash, two_tiles) in [("b1eb5db361c10621", false), ("c07823591d4c66c0", true)] {
        let text = std::fs::read_to_string(dir.join(format!("{hash}.compute.hlsl"))).unwrap();
        let code: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with("//"))
            .collect();
        // Eight reads of other lanes' values.
        let reads = code.iter().filter(|l| l.contains("= xch[")).count();
        assert_eq!(reads, 8, "{hash}: reads");
        // Their sum with the lane's own, times 1/9, once. The lanes of the reads take that
        // mean, and nothing takes the sum.
        let means: Vec<(&str, &str)> = code.iter().filter_map(|l| ninth(l)).collect();
        assert_eq!(means.len(), 1, "{hash}: the mean");
        let (mean, sum) = means[0];
        let last_add = format!("precise float {sum} = asfloat(");
        assert!(
            code.iter().any(|l| l.starts_with(&last_add)),
            "{hash}: {sum} is not the reads' sum"
        );
        let takes = |name: &str| {
            let select = format!(" ? asuint({name}) : ");
            code.iter()
                .filter(|l| l.starts_with("uint ") && l.contains(&select))
                .count()
        };
        assert_eq!(takes(mean), 1, "{hash}: the mean is not what is stored");
        assert_eq!(takes(sum), 0, "{hash}: the sum is stored");
        // Where a group is two tiles, the columns two lanes away stay in the lane's own
        // tile (v0 & 4 at the least, v0 | 3 at the most); one tile needs no such bound.
        let low = code.iter().any(|l| l.contains("(_73 & 4u)"));
        let high = code.iter().any(|l| l.contains("(_73 | 3u)"));
        assert_eq!((low, high), (two_tiles, two_tiles), "{hash}: columns");
    }
    assert_eq!(
        ninth("    precise float _5348 = 0.111111111938953399658203125f * _5347;"),
        Some(("_5348", "_5347"))
    );
    assert_eq!(
        ninth("    precise float _5347 = asfloat(_5309) + asfloat(_5303);"),
        None
    );
}
