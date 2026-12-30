//! Lists of rectangles: the engine gives three corners of each, and the console draws the whole of it. Direct3D 12 has no such list. Its corners are
//! drawn as triangles, and a geometry stage adds the fourth (`shaders/rectangles.hlsl` says how it follows from the three).
//!
//! That stage takes what the vertex program hands on and hands on the same, so it is another program for other values. The game's 93 vertex
//! programs for rectangles hand on five kinds of them.
use std::sync::OnceLock;

use super::values::{self, Value};

const STAGES: [&[u8]; 5] = [
    include_bytes!("../../shaders/rectangles.dxil"),
    include_bytes!("../../shaders/rectangles_t2.dxil"),
    include_bytes!("../../shaders/rectangles_t4.dxil"),
    include_bytes!("../../shaders/rectangles_t4_t4.dxil"),
    include_bytes!("../../shaders/rectangles_c4_t2.dxil"),
];

/// The stage behind the vertex program with this code.
pub(super) fn stage(vertex: &[u8]) -> Result<&'static [u8], String> {
    static TAKES: OnceLock<Vec<Vec<Value>>> = OnceLock::new();
    let takes = TAKES.get_or_init(|| STAGES.iter().map(|code| values::taken(code).unwrap_or_default()).collect());
    let handed = values::handed_on(vertex)?;
    let which = takes.iter().position(|takes| *takes == handed);
    which.map(|i| STAGES[i]).ok_or_else(|| {
        let all: Vec<_> = handed.iter().map(ToString::to_string).collect();
        format!("no geometry stage for rectangles whose corners have {}", all.join(", "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_stage_is_signed_and_hands_on_what_it_takes() {
        let said = STAGES.map(|code| {
            assert!(code.starts_with(b"DXBC") && code[4..20].iter().any(|&b| b != 0), "compiled with dxil.dll beside dxc.exe");
            assert_eq!(values::taken(code).unwrap(), values::handed_on(code).unwrap());
            assert!(stage(code).unwrap() == code);
            values::taken(code).unwrap().iter().skip(1).map(ToString::to_string).collect::<Vec<_>>().join(", ")
        });
        let (first, second) = ("texcoord0 (row 1, xyzw)", "texcoord1 (row 2, xyzw)");
        let want = ["", "texcoord0 (row 1, xy)", first, &format!("{first}, {second}"), "color0 (row 1, xyzw), texcoord0 (row 2, xy)"];
        assert_eq!(said.each_ref().map(String::as_str), want);
        // (A program for the pixels hands on no corner.)
        assert!(stage(super::super::pipelines::QUAD_MASK_SHADER).is_err());
    }

    #[test]
    #[ignore = "needs HUSTLER_TEST_PACK, with its list of pipelines beside it"]
    fn every_rectangle_of_the_games_has_one() {
        let file = super::super::pack::tests::real();
        let pack = super::super::pack::Pack::open(&file).unwrap();
        let mut of = std::collections::BTreeSet::new();
        for p in super::super::created::pipelines(&file.with_extension("pipelines")).unwrap() {
            if p.graphics.as_ref().is_some_and(|g| g.topology == super::super::desc::TOPOLOGY_RECTANGLES) {
                of.extend(p.vertex);
            }
        }
        let without: Vec<_> = of
            .iter()
            .filter_map(|&hash| {
                let program = pack.program(hash, super::super::desc::Stage::Vertex);
                program.and_then(|p| stage(&p.code).map(drop)).err().map(|why| format!("{hash:016x}: {why}"))
            })
            .collect();
        println!("{} vertex programs draw rectangles", of.len());
        assert!(of.len() > 80 && without.is_empty(), "{without:?}");
    }
}
