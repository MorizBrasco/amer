// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) EngineHook / Tequila / Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Classifies graphics pipelines that are redrawn every frame vs one-shot bakes/tables (`LARP_PC_NO_DROP_ONCE=1` enables).
//!
//! During steady gameplay, cold graphics draws share an 8 ms/frame wait budget (`super::programs`) to avoid frame stalls.
//! When opted in (`LARP_PC_NO_DROP_ONCE=1`), only pipelines proven to draw scene geometry into the scene's own targets
//! against scene depth may be skipped; everything else waits synchronously for its PSO.
//!
//! Default is OFF because forcing synchronous waits on depth-only passes (Early-Z, shadow cascades) and non-MRT passes
//! causes severe 100-2900 ms PSO compilation stalls when exploring new city areas beyond the 3584 preloaded PSOs;
//! `PLAY_GRACE` (10s after world load) already protects initial world-spawn bakes/LUTs.
//!
//! Credits: EngineHook `dfd0ad8` (`pipeline_deferred`) & Tequila v2.0.0 (`no_drop_once.rs`, GPL-3.0-or-later).
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_WRITE_MASK_ZERO;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_D32_FLOAT_S8X24_UINT as SCENE_DEPTH, DXGI_FORMAT_R8_UNORM as COVER, DXGI_FORMAT_R8G8_UNORM as TWO, DXGI_FORMAT_R8G8B8A8_UNORM as FOUR,
    DXGI_FORMAT_R8G8B8A8_UNORM_SRGB as COLOUR, DXGI_FORMAT_R11G11B10_FLOAT as SMALL_LIGHT, DXGI_FORMAT_R16G16_FLOAT as MOTION,
    DXGI_FORMAT_R16G16B16A16_FLOAT as LIGHT, DXGI_FORMAT_R32_FLOAT as DISTANCE,
};

use super::desc::Pipeline;

/// Pixel programs that target scene-like formats but are not guaranteed to redraw every frame.
const ONCE: [u64; 28] = [
    // `PS_StudioPedTextured_Eight`: eyes, hair and glasses of a portrait.
    0x0429_7025_d4d1_c7d2,
    0x0b9a_d6a0_7878_9b24,
    0x1144_bd85_b1f7_8e34,
    0x1c84_5098_7aed_28b6,
    0x22c4_b783_40fa_88a9,
    0x2624_06e2_8964_8ab3,
    0x2d39_d042_e9ec_c70b,
    0x41d8_54e1_f62a_9f0d,
    0x48dc_b306_9bb2_10f3,
    0x7acd_6341_e708_697d,
    0x8375_dadb_5040_7c89,
    0x8eba_26d4_abcc_f2ce,
    0x9ad9_5969_0b63_ad02,
    0xa188_c075_47fd_55ee,
    0xa8e5_2249_9f27_7924,
    0xb052_0949_34bf_e924,
    0xb462_78f4_cb06_2906,
    0xb8ae_dbc6_a86e_4ce3,
    0xc097_2624_5601_78bc,
    0xdd28_5116_21aa_ada8,
    0xddf7_cf09_5c49_366e,
    0xed87_48e4_50d5_57e0,
    0xf27e_a913_3bda_91a1,
    0xf6de_be38_acf4_52d0,
    // Reflection sky cube passes: `ps_sky_`, `ps_stars_`, `ps_moon_cube_reflection`, `ps_sun_cube_reflection_scattering`.
    0xeab0_2da2_8f1c_99d9,
    0x6937_95a7_3217_af97,
    0x7cbe_3422_3b09_04e4,
    0xabb9_2437_6e6c_f494,
];

fn enabled_from(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// `LARP_PC_NO_DROP_ONCE=1`: opt-in synchronous wait for non-scene/one-shot passes (default OFF to keep 8 ms/frame gameplay cap).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = enabled_from(std::env::var("LARP_PC_NO_DROP_ONCE").ok().as_deref());
        tracing::info!(on, "PC renderer: one-shot bakes/tables strict sync PSO wait (LARP_PC_NO_DROP_ONCE=1 enables)");
        on
    })
}

/// Whether a draw using `of` is guaranteed to redraw next frame (scene geometry into scene targets against scene depth)
/// and may therefore safely be skipped when the per-frame gameplay PSO wait budget is exhausted.
#[cold]
pub(super) fn comes_again(of: &Pipeline) -> bool {
    let Some(g) = &of.graphics else { return false };
    if g.depth_format != SCENE_DEPTH || !g.depth.DepthEnable.as_bool() {
        return false;
    }
    let Some(targets) = g.targets.RTFormats.get(..g.targets.NumRenderTargets as usize) else { return false };
    let only_tested = g.depth.DepthWriteMask == D3D12_DEPTH_WRITE_MASK_ZERO;
    let of_the_picture = match targets {
        // Scene G-buffer (standard 6-target & compact 3-target foliage/terrain).
        [COLOUR, FOUR, FOUR, FOUR, FOUR | MOTION, FOUR] | [COLOUR, FOUR, MOTION] => true,
        // Entity mask.
        [FOUR, TWO] => true,
        // Alpha prepass distance/coverage.
        [DISTANCE, COVER, COVER] => only_tested,
        // Forward-lit glass, hair, smoke, sparks (depth-tested, no depth write).
        [LIGHT | SMALL_LIGHT] => only_tested,
        // Depth-only (shadow cascades, early-Z) and all bakes/LUTs/maps/atlases wait synchronously.
        _ => false,
    };
    of_the_picture && of.pixel.is_none_or(|p| !ONCE.contains(&p))
}

#[cfg(test)]
pub(super) mod tests {
    use windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_WRITE_MASK_ALL;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_UNKNOWN};

    use super::*;

    pub(in super::super) fn words([vertex, pixel]: [u64; 2], targets: &[u32], depth: u32, tests: bool, writes: bool) -> Vec<u8> {
        let mut record = vec![2, 0];
        record.extend(vertex.to_le_bytes());
        record.push(1);
        record.extend(pixel.to_le_bytes());
        record.push(1);
        let mut part = |kind: u32, words: &[u32]| {
            record.extend([kind, 4 * words.len() as u32].iter().chain(words).flat_map(|w| w.to_le_bytes()));
        };
        let mut formats = [0; 9];
        formats[..targets.len()].copy_from_slice(targets);
        formats[8] = targets.len() as u32;
        part(14, &[3]);
        part(15, &formats);
        part(16, &[depth]);
        part(21, &[tests.into(), writes.into(), 8, 0, 0xffff, 1, 1, 1, 8, 1, 1, 1, 8, 0]);
        record
    }

    pub(in super::super) const MATERIAL: &[u32] = &[29, 28, 28, 28, 34, 28];

    fn pipeline(pixel: u64, targets: &[u32], depth: u32, tests: bool, writes: bool) -> Pipeline {
        super::super::created::pipeline(&words([1, pixel], targets, depth, tests, writes)).unwrap()
    }

    #[test]
    fn env_switch_defaults_off_and_honors_enable() {
        assert!([None, Some(""), Some("0"), Some("off"), Some("FALSE"), Some(" no ")].into_iter().all(|v| !enabled_from(v)));
        assert!([Some("1"), Some("on"), Some("TRUE"), Some(" yes ")].into_iter().all(enabled_from));
    }

    #[test]
    fn what_is_made_once_or_not_known_to_come_again_is_never_left_out() {
        type Pass = (&'static str, u64, &'static [u32], u32, bool, bool);
        let passes: [Pass; 19] = [
            ("the lights' table", 0, &[10], 0, false, false),
            ("the same after Beckmann, and of iridescence", 0, &[26], 0, false, false),
            ("the same of thin films", 0, &[34], 0, false, false),
            ("light of areas", 0, &[35], 0, false, false),
            ("clothes baked", 0xc0a7_fe77_b186_2e10, &[29, 28, 28, 28, 28], 0, false, false),
            ("clothes baked, their mask", 0xc0a7_fe77_b186_2e10, &[], 20, false, false),
            ("clothes blended", 0x0d15_75a3_96df_e513, &[29, 28, 28, 28, 28], 0, false, false),
            ("a page of the ground", 0, &[28, 28, 28], 0, false, false),
            ("a kept cascade of the sun's shadow", 0, &[], 55, true, true),
            ("a lamp's kept shadow", 0, &[], 118, true, true),
            ("a coloured shadow", 0, &[86, 56], 55, true, true),
            ("where puddles are", 0, &[41], 55, true, true),
            ("where water flows", 0, &[28], 0, true, true),
            ("trails in the grass", 0, &[49], 0, false, false),
            ("light of a portrait", 0, &[10, 42], 55, true, false),
            ("light of the scene, by tiles", 0, &[10, 42], 118, true, false),
            ("the map", 0, &[87, 87], 20, true, true),
            ("depth ahead of the rest", 0, &[], 20, true, true),
            ("a layer of water resolved", 0, &[10], 20, true, true),
        ];
        for (what, pixel, targets, depth, tests, writes) in passes {
            assert!(!comes_again(&pipeline(pixel, targets, depth, tests, writes)), "{what}");
        }
    }

    #[test]
    fn the_geometry_of_the_picture_may_come_a_little_later() {
        let passes: [(&str, u64, &[u32], bool); 8] = [
            ("PS_DeferredTextured", 0xf87d_da0c_8e09_d11c, MATERIAL, true),
            ("PS_MirrorReflectionTexturedDeferred", 0xd17d_6624_933a_8856, MATERIAL, true),
            ("PS_Textured_Eight", 0x4c1d_7c40_575a_dd7a, &[10], false),
            ("PS_MirrorReflectionTextured_Eight", 0x91a5_b54d_36e8_407d, &[26], false),
            ("PS_AlphaPrepass", 0x70b9_d663_8d0e_4af4, &[41, 61, 61], false),
            ("PS_PedEntityMaskD", 0x11b1_da4f_fbca_172b, &[28, 49], false),
            ("a decal on it", 0, &[29, 28, 28, 28, 28, 28], false),
            ("foliage", 0, &[29, 28, 34], true),
        ];
        for (what, pixel, targets, writes) in passes {
            assert!(comes_again(&pipeline(pixel, targets, 20, true, writes)), "{what}");
            for (depth, tests) in [(20, false), (55, true), (118, true), (0, true)] {
                assert!(!comes_again(&pipeline(pixel, targets, depth, tests, writes)), "{what} with depth {depth}");
            }
        }
    }

    #[test]
    fn programs_that_look_like_it_and_are_not_known_to_come_again_wait() {
        for pixel in ONCE {
            for targets in [&[10][..], &[26]] {
                assert!(!comes_again(&pipeline(pixel, targets, 20, true, false)), "{pixel:016x}");
            }
        }
        let mut different = ONCE.to_vec();
        different.sort_unstable();
        different.dedup();
        assert_eq!(different.len(), ONCE.len());
    }

    #[test]
    fn dispatches_and_descriptions_without_sense_wait() {
        let compute = Pipeline { compute: Some(7), mesh: None, vertex: None, pixel: None, graphics: None };
        assert!(!comes_again(&compute));
        let mut of = pipeline(7, MATERIAL, 20, true, true);
        let mut without = of.clone();
        if let Some(g) = &mut without.graphics {
            g.depth_format = DXGI_FORMAT_UNKNOWN;
        }
        assert!(comes_again(&of) && !comes_again(&without), "drawn without a depth buffer");
        if let Some(g) = &mut of.graphics {
            g.targets.NumRenderTargets = 9;
        }
        assert!(!comes_again(&of), "more targets than there are");
    }

    #[test]
    fn the_words_are_read_as_they_are_meant() {
        let of = pipeline(7, MATERIAL, 20, true, true);
        let g = of.graphics.as_ref().unwrap();
        assert_eq!((of.vertex, of.pixel, g.depth_format), (Some(1), Some(7), SCENE_DEPTH));
        assert_eq!(g.targets.RTFormats[..6], [29, 28, 28, 28, 34, 28].map(DXGI_FORMAT));
        assert_eq!((g.targets.NumRenderTargets, g.depth.DepthEnable.as_bool(), g.depth.DepthWriteMask), (6, true, D3D12_DEPTH_WRITE_MASK_ALL));
    }
}
