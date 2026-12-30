//! The programs that are Fidelity's here, and what each does another way (`docs/FIDELITY.md`, "Programs").
//!
//! Only what Ray Reconstruction is better for: all else Fidelity changed is not here, and none of these serves without it ([`super::words::expected`]).
use std::collections::BTreeMap;
use std::sync::OnceLock;

use super::super::desc::Stage::{self, Compute};
use super::written::Written;

/// Those Fidelity's translator makes another way, by its rules for single programs (`larp-shader`, `emit/by_hash`).
const TRANSLATED: &[(u64, Stage)] = &[
    // The sun's shadow: every tile with rays is of the fullest class, so that it comes to the programs below, which trace each pixel (CS_CalcRT-
    // ClassificationListCounts, and the one that sorts the tiles into the classes' lists).
    (0x6735_3810_417f_6c19, Compute),
    (0x4e9b_58cc_637d_9272, Compute),
    // Which pixels are to have reflections: both halves of a tile agree.
    (0xf0c9_1b4d_2578_f5bf, Compute),
];

/// Programs that hand something on to each other another way than the pack's do: all of a group are Fidelity's, or none.
const TOGETHER: &[&[(u64, Stage)]] = &[
    // The sun's tiles: one counts them by class, the other writes the lists of the classes one behind the other by those counts.
    &[(0x6735_3810_417f_6c19, Compute), (0x4e9b_58cc_637d_9272, Compute)],
];

/// Those that do another thing than the pack's only while Ray Reconstruction takes the frames ([`super::words`]): what they hand on is then the rays'
/// own, not cleaned of noise before it is cleaned.
const FOR_RAY_RECONSTRUCTION: &[(u64, Stage)] = &[
    (0x03e3_e267_83a5_799b, Compute), // CS_RayBudgeting_Cull_RayBinning
    (0x7168_dd78_1ca7_efb9, Compute), // CS_RayPrePass_Opaque_SSR
    (0xfd83_93c7_f4e0_e3da, Compute), // the opaque ray pre-pass
    (0x6338_1c32_50b2_87fa, Compute), // SpatialFilter_Std
    (0xff6f_df23_ce0b_9048, Compute), // SpatialFilter
    (0x7188_3e40_620a_567a, Compute), // CS_TemporalResolve2_Opaque_FrameStatistics
    (0x4031_c6c0_5fa7_ec48, Compute), // CS_TemporalResolveOpaque_FrameStatistics
    (0xdce0_85c0_7b94_14b6, Compute), // BilateralBlur
    (0x1069_ceb5_74bc_92ca, Compute), // CS_TemporalResolveAlpha (glass)
    // The water's reflections: their resolve, and the two that place their rays. (None of them draws the water itself.)
    (0x441c_0b39_40dd_fa2d, Compute),
    (0x0494_59e0_c78e_0d50, Compute),
    (0x1127_6d0c_8bbe_180a, Compute),
];

macro_rules! written {
    ($($hash:literal $(views $views:literal)?;)*) => {
        &[$((
            parsed($hash),
            Written {
                code: include_bytes!(concat!("../../../shaders/fidelity/", $hash, ".compute.dxil")),
                views: concat!("", $(include_str!(concat!("../../../shaders/fidelity/", $hash, ".compute.", $views)))?),
            },
        )),*]
    };
}

const fn parsed(hash: &str) -> u64 {
    match u64::from_str_radix(hash, 16) {
        Ok(h) => h,
        Err(_) => panic!("a hash of sixteen digits"),
    }
}

/// Those written by hand, all of them compute programs (`shaders/fidelity/`).
const WRITTEN: &[(u64, Written)] = written! {
    // The sun's shadow: four rays a pixel, leaves by their cut-out, and raw for Ray Reconstruction.
    "1250dc0656b3c091" views "views";
    "43ce3255529b200a" views "views";
    "534b3645dd344ab2" views "views";
    "813783478ebb80e6" views "views";
    "881646f629ed5b13" views "views";
    "a41f0b553a07e79d" views "views";
    "b1e1f8b58b12a8bb" views "views";
    "e9c39e7efe3c508d" views "views";
    "fb515ca95d694c18" views "views";
    "ffd9788ba9fec033" views "views";
    // Light from the probes over time: no trails behind what moves.
    "34fb51b8a0312e82";
};

/// External drop-in compute DXIL replacements loaded from `<exe_dir>\shader-replace\`
/// unless `LARP_SHADER_REPLACE=0`. Never overrides Hustler's built-in RR/Fidelity hashes.
fn external() -> &'static BTreeMap<u64, Written> {
    static EXT: OnceLock<BTreeMap<u64, Written>> = OnceLock::new();
    EXT.get_or_init(|| {
        let mut map = BTreeMap::new();
        let disabled = std::env::var("LARP_SHADER_REPLACE")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        if disabled {
            tracing::info!("PC renderer: external shader-replace disabled (LARP_SHADER_REPLACE=0)");
            return map;
        }
        let Ok(exe) = std::env::current_exe() else { return map };
        let dir = exe.with_file_name("shader-replace");
        let Ok(entries) = std::fs::read_dir(&dir) else { return map };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
            let Some(stem) = name.strip_suffix(".compute.dxil") else { continue };
            if stem.len() != 16 {
                continue;
            }
            let Ok(hash) = u64::from_str_radix(stem, 16) else { continue };
            // Never override Hustler's own RR / Fidelity shaders.
            if has_builtin(hash, Compute) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else { continue };
            if !bytes.starts_with(b"DXBC") {
                continue;
            }
            let views_path = dir.join(format!("{stem}.compute.views"));
            let views_str = std::fs::read_to_string(&views_path).unwrap_or_default();
            let code: &'static [u8] = Box::leak(bytes.into_boxed_slice());
            let views: &'static str = Box::leak(views_str.into_boxed_str());
            map.insert(hash, Written { code, views });
        }
        if !map.is_empty() {
            tracing::info!("PC renderer: loaded {} external compute shader replacements from {}", map.len(), dir.display());
        }
        map
    })
}

pub(super) fn has_external() -> bool {
    !external().is_empty()
}

pub(super) fn has_external_hash(hash: u64, stage: Stage) -> bool {
    stage == Compute && external().contains_key(&hash)
}

fn has_builtin(hash: u64, stage: Stage) -> bool {
    TRANSLATED.contains(&(hash, stage)) || FOR_RAY_RECONSTRUCTION.contains(&(hash, stage)) || (stage == Compute && WRITTEN.iter().any(|w| w.0 == hash))
}

pub(super) fn has(hash: u64, stage: Stage) -> bool {
    has_builtin(hash, stage) || has_external_hash(hash, stage)
}

pub(super) fn written(hash: u64, stage: Stage) -> Option<&'static Written> {
    if stage != Compute {
        return None;
    }
    WRITTEN.iter().find(|w| w.0 == hash).map(|w| &w.1).or_else(|| external().get(&hash))
}

/// The group a program is in, and its number.
pub(super) fn together(hash: u64, stage: Stage) -> Option<(usize, &'static [(u64, Stage)])> {
    TOGETHER.iter().copied().enumerate().find(|(_, group)| group.contains(&(hash, stage)))
}

/// All that a program here comes of besides the translator.
pub(super) fn feed(to: &mut dyn FnMut(&[u8])) {
    TRANSLATED.iter().chain(FOR_RAY_RECONSTRUCTION).for_each(|(hash, _)| to(&hash.to_le_bytes()));
    TOGETHER.iter().for_each(|group| to(&group.iter().flat_map(|(hash, _)| hash.to_le_bytes()).collect::<Vec<_>>()));
    for (hash, w) in WRITTEN {
        [&hash.to_le_bytes()[..], w.code, w.views.as_bytes()].into_iter().for_each(&mut *to);
    }
    for (hash, w) in external() {
        [&hash.to_le_bytes()[..], w.code, w.views.as_bytes()].into_iter().for_each(&mut *to);
    }
}

#[cfg(test)]
pub(super) fn all_written() -> impl Iterator<Item = (u64, &'static Written)> {
    WRITTEN.iter().map(|w| (w.0, &w.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_program_stands_in_the_list_once() {
        let mut all: Vec<(u64, Stage)> =
            TRANSLATED.iter().chain(FOR_RAY_RECONSTRUCTION).copied().chain(WRITTEN.iter().map(|w| (w.0, Compute))).collect();
        let count = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), count);
        assert!(all.iter().all(|&(hash, stage)| has(hash, stage)));
        assert!(!has(0, Compute) && !has(all[0].0, Stage::Quad));
    }

    #[test]
    fn a_program_is_in_one_group_at_the_most_and_none_of_a_group_is_missing() {
        let mut all: Vec<(u64, Stage)> = TOGETHER.concat();
        assert!(all.iter().all(|&(hash, stage)| has(hash, stage)));
        let count = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), count);
        assert_eq!(together(0x4e9b_58cc_637d_9272, Compute).map(|(n, group)| (n, group.len())), Some((0, 2)));
        assert_eq!(together(0x34fb_51b8_a031_2e82, Compute), None);
    }
}
