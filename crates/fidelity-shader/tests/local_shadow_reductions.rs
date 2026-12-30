//! The local shadows' two ray-traced passes with a tile per group of 64 threads,
//! CS_TraceShadowRays_Full (07c93bfb77fecebb) and TraceShadowRays_Fullres
//! (4e816e1ef600ddcf): the console runs a group as one wave of 64 lanes, and
//! reduces the tile's values (the visibilities' sums, the occluders' minimum,
//! the ballots that set the tile's flags) over all 64. The host runs it as two
//! waves of 32 (`[WaveSize(32)]`), so a reduction that stays in a host wave is
//! over half the tile: lane 0 then wrote the mean of the tile's upper four rows
//! for all eight, which showed as 8 x 4 blocks at the soft edges of local
//! lights' shadows. Each replacement now puts each host wave's reduction in its
//! group-shared array and takes both, behind a barrier.
//!
//! Read from the text of the replacements (`crates/hustler-pc/shaders/fidelity`): each
//! `WaveActiveSum` or `WaveActiveMin` gives a name ending in `_wave`, which a
//! host wave stores in the group-shared array, and the name without it is
//! made, after a barrier, from two of the array's dwords. That ties the test to
//! the files' form (one statement a line, SPIRV-Cross's names): a rewrite that
//! keeps the reductions whole can fail it.

use std::path::Path;

/// The two programs, and their group-shared array.
const PROGRAMS: [(&str, &str); 2] = [("07c93bfb77fecebb", "_79"), ("4e816e1ef600ddcf", "_65")];

/// The program's lines, without the lines that are comments.
fn code(hash: &str) -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("../hustler-pc/shaders/fidelity/{hash}.compute.hlsl"));
    let text = std::fs::read_to_string(path).unwrap();
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//"))
        .map(str::to_owned)
        .collect()
}

/// The name a statement `<type> <name> = ...;` gives.
fn defined(line: &str) -> Option<&str> {
    let (head, _) = line.split_once(" = ")?;
    let name = head.rsplit(' ').next()?;
    name.starts_with('_').then_some(name)
}

/// The dword indices `array[<n>u]` in `text`, in order.
fn dwords(text: &str, array: &str) -> Vec<u32> {
    let open = format!("{array}[");
    text.match_indices(&open)
        .filter_map(|(at, _)| {
            let rest = &text[at + open.len()..];
            rest.split_once("u]").and_then(|(n, _)| n.parse().ok())
        })
        .collect()
}

#[test]
fn tile_reductions_take_both_host_waves() {
    for (hash, array) in PROGRAMS {
        let code = code(hash);
        assert!(code.iter().any(|l| l == "[WaveSize(32)]" || l.starts_with("[WaveSize(32)]")), "{hash}: wave size");
        assert!(code.iter().any(|l| l == "[numthreads(64, 1, 1)]"), "{hash}: group size");
        let size: u32 = code
            .iter()
            .find_map(|l| l.strip_prefix(&format!("groupshared uint {array}[")).and_then(|r| r.strip_suffix("];")))
            .and_then(|n| n.parse().ok())
            .unwrap_or_else(|| panic!("{hash}: no {array}"));
        let reductions: Vec<(usize, &str)> = code
            .iter()
            .enumerate()
            .filter(|(_, l)| l.contains("WaveActiveSum(") || l.contains("WaveActiveMin("))
            .map(|(i, l)| (i, defined(l).unwrap_or_else(|| panic!("{hash}: {l}"))))
            .collect();
        assert!(reductions.len() >= 3, "{hash}: {} reductions", reductions.len());
        for (at, wave) in reductions {
            let name = wave.strip_suffix("_wave").unwrap_or_else(|| panic!("{hash}: {wave} is one host wave's, used as is"));
            // A host wave stores its own.
            let stored = (at..code.len()).find(|&i| {
                code[i].starts_with(&format!("{array}["))
                    && (code[i].ends_with(&format!("= {wave};")) || code[i].ends_with(&format!("= asuint({wave});")))
            });
            let stored = stored.unwrap_or_else(|| panic!("{hash}: {wave} is not stored"));
            // The console wave's is made from two dwords, after a barrier.
            let made = (stored..code.len())
                .find(|&i| defined(&code[i]) == Some(name))
                .unwrap_or_else(|| panic!("{hash}: {name} is not made"));
            assert!(
                code[stored..made].iter().any(|l| l == "GroupMemoryBarrierWithGroupSync();"),
                "{hash}: no barrier between the store of {wave} and {name}"
            );
            let read = dwords(&code[made], array);
            assert_eq!(read.len(), 2, "{hash}: {}", code[made]);
            assert_eq!(read[1], read[0] + 1, "{hash}: {}", code[made]);
            assert!(
                code[made].contains(&format!("min(asfloat({array}[")) || code[made].contains(&format!("min({array}["))
                    || code[made].contains(") + asfloat("),
                "{hash}: {}",
                code[made]
            );
        }
        // No value of "any lane" from one host wave's ballot, its half of the console's 64 bits put
        // where that wave's lanes are and the other half taken as 0. (A branch on one, which a host
        // wave none of whose lanes take it skips, is kept: those lanes do nothing in it.)
        for line in code.iter().filter(|l| defined(l).is_some()) {
            let halves = line.matches("countbits(").count();
            let one_wave = line.contains(" ? 0u : ") && line.contains(" : 0u)) != 0u");
            assert!(!(halves == 2 && one_wave), "{hash}: {line}");
        }
        // Every dword the program names is inside its array.
        for line in &code {
            for n in dwords(line, array) {
                assert!(n < size, "{hash}: {array}[{n}] past {size}: {line}");
            }
        }
    }
}

#[test]
fn the_reads_helpers_take_the_forms() {
    assert_eq!(defined("float _6215 = min(asfloat(_65[2u]), asfloat(_65[3u]));"), Some("_6215"));
    assert_eq!(defined("uint _14819 = min(_79[1165u], _79[1166u]);"), Some("_14819"));
    assert_eq!(dwords("min(asfloat(_65[2u]), asfloat(_65[3u]))", "_65"), [2, 3]);
    assert_eq!(dwords("_65[(_190 ? 0u : _6333) >> 2u]", "_65"), Vec::<u32>::new());
}
