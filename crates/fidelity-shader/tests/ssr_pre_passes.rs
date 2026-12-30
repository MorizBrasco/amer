//! The rule by hash of the screen-space reflections' ray pre-passes (#2935), read from
//! the data file as `emit::by_hash` reads it (`include!`).
//!
//! Here, not in `src/emit/by_hash.rs`: that file is among the translator's sources
//! (`fidelity_shader::sources`), and a test added to it would change the key of every kept
//! translation. The data files are not.

/// The names the entries of `WHOLE` give their rule by (`by_hash::Rule`, which is the
/// crate's own).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rule {
    WaveWide,
    LanePairs,
    ConsoleBranches,
    WaveWideMade,
    LocalWaves,
}

const WHOLE: &[(u64, Rule)] = include!("../src/emit/by_hash/whole.rs");

/// Their stripped forms leave 4x4 squares in the reflections on car paint and glass
/// on a host of 32-lane waves; wave-wide, every skip kept, they do not.
#[test]
fn ssr_ray_pre_passes_run_wave_wide() {
    let programs: [(u64, &str); 2] = [
        (0x7168dd781ca7efb9, "CS_RayPrePass_Opaque_SSR"),
        (0xd2b169b82f67ec5b, "CS_RayPrePass_Alpha"),
    ];
    for (hash, name) in programs {
        let rule = WHOLE.iter().find(|e| e.0 == hash).map(|e| e.1);
        assert_eq!(rule, Some(Rule::WaveWide), "{name} ({hash:016x})");
    }
}
