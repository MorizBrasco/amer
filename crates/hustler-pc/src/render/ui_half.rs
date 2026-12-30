// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
//! Half-size host copies of the title's 4K interface targets, on a card
//! short of memory (`<= 9,600 MiB` VRAM — covers 4/6/8 GB GPUs) whose
//! configured output fits in `<= 1920x1080`.
//!
//! Whatever the output, the title draws its interface (start screen,
//! menus, HUD) into two 3840x2160 RGBA8 targets (`TARGET | UNORDERED`,
//! created via `with_memory` / `own_memory`) and hands one to `screen.rs`
//! with each present. On a 1080p output every second row and column is
//! downsampled away at present time; keeping the host copies at 1920x1080
//! saves ~120–160 MiB of VRAM with identical 1:1 sharpness at 1080p.
//!
//! 1440p / 4K / ultrawide outputs and `>= 10 GB` cards stay at native 4K
//! automatically. Opt out with `LARP_UI_HALF=0` (or force on with
//! `LARP_UI_HALF=1` when output fits in 1080p).
use std::sync::OnceLock;

use super::textures::{DEPTH, Shape, TARGET, UNORDERED};

/// The title's 4K interface target size, and its half-size copy.
pub(crate) const FULL: (u64, u32) = (3840, 2160);
pub(crate) const HALF: (u64, u32) = (1920, 1080);

/// `D3D12_RESOURCE_DIMENSION_TEXTURE2D`.
const TEX2D: u32 = 3;
/// `DXGI_FORMAT_R8G8B8A8_UNORM`, render target + unordered access.
const RGBA8_UNORM: u32 = 28;
const TARGET_UNORDERED: u32 = TARGET | UNORDERED;
/// `DXGI_FORMAT_R32G8X24_TYPELESS`, depth target only.
const DEPTH_FORMAT: u32 = 19;

fn override_flag() -> Option<bool> {
    static FLAG: OnceLock<Option<bool>> = OnceLock::new();
    *FLAG.get_or_init(|| match std::env::var("LARP_UI_HALF").ok().as_deref().map(str::trim) {
        Some("0" | "false" | "FALSE" | "off" | "OFF" | "no" | "NO") => Some(false),
        Some("1" | "true" | "TRUE" | "on" | "ON" | "yes" | "YES") => Some(true),
        _ => None,
    })
}

fn eligible_for_card(shares: bool, flag: Option<bool>) -> bool {
    match flag {
        Some(v) => v,
        None => shares,
    }
}

fn fits_1080p(output: Option<(u32, u32)>) -> bool {
    output.is_some_and(|(w, h)| w > 0 && h > 0 && u64::from(w) <= HALF.0 && h <= HALF.1)
}

fn enabled_now() -> bool {
    eligible_for_card(super::card::share_pool(), override_flag()) && fits_1080p(crate::engine::budget::output_size())
}

/// Whether a title texture of `shape` (`own_memory`: created with its own
/// memory, NOT at an alias-pool / video-plane address) is a 4K interface
/// colour target that should be made at 1920x1080.
pub(crate) fn wanted(shape: &Shape, own_memory: bool, eligible: bool) -> bool {
    own_memory
        && eligible
        && shape.dimension == TEX2D
        && (shape.width, shape.height) == FULL
        && shape.format == RGBA8_UNORM
        && (shape.flags & 7) == TARGET_UNORDERED
        && shape.mips <= 1
        && shape.depth <= 1
        && shape.samples <= 1
}

/// Whether a title texture of `shape` outside the alias pool (`own_memory`)
/// is a 4K depth+stencil target that should be halved alongside the UI targets.
pub(crate) fn depth_wanted(shape: &Shape, own_memory: bool, eligible: bool) -> bool {
    own_memory
        && eligible
        && shape.dimension == TEX2D
        && (shape.width, shape.height) == FULL
        && shape.format == DEPTH_FORMAT
        && (shape.flags & 7) == DEPTH
        && shape.mips <= 1
        && shape.depth <= 1
        && shape.samples <= 1
}

/// Runtime check for whether `shape` (`own_memory`) should be allocated at 1920x1080.
pub(crate) fn should_halve(shape: &Shape, own_memory: bool) -> bool {
    if (shape.width, shape.height) != FULL || !own_memory {
        return false;
    }
    let eligible = enabled_now();
    wanted(shape, own_memory, eligible) || depth_wanted(shape, own_memory, eligible)
}

/// Whether the title's viewport reaches past 1920x1080 (drawn for the 4K target).
#[inline]
pub(crate) fn exceeds([x, y, w, h, ..]: [f32; 6]) -> bool {
    x + w > HALF.0 as f32 || y + h > HALF.1 as f32
}

/// Halves a 4K viewport onto the 1920x1080 copy.
#[inline]
pub(crate) fn viewport([x, y, w, h, from, to]: [f32; 6]) -> [f32; 6] {
    [x * 0.5, y * 0.5, w * 0.5, h * 0.5, from, to]
}

/// Halves a 4K scissor rect onto the 1920x1080 copy (rounded outward so every
/// touched pixel remains covered).
#[inline]
pub(crate) fn scissor([left, top, right, bottom]: [i32; 4]) -> [i32; 4] {
    [left.div_euclid(2), top.div_euclid(2), (right + 1).div_euclid(2), (bottom + 1).div_euclid(2)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(w: u64, h: u32, format: u32, flags: u32, mips: u32) -> Shape {
        Shape { dimension: TEX2D, width: w, height: h, depth: 1, mips, format, samples: 1, flags }
    }

    #[test]
    fn only_4k_own_memory_interface_targets_match() {
        let ui = shape(3840, 2160, RGBA8_UNORM, TARGET_UNORDERED, 1);
        assert!(wanted(&ui, true, true));
        // Alias pool / at_address textures must not be halved.
        assert!(!wanted(&ui, false, true));
        // Big card / >1080p output.
        assert!(!wanted(&ui, true, false));
        // Non-matching formats, flags, sizes, mips.
        assert!(!wanted(&shape(3840, 2160, 29, TARGET_UNORDERED, 1), true, true));
        assert!(!wanted(&shape(3840, 2160, RGBA8_UNORM, TARGET, 1), true, true));
        assert!(!wanted(&shape(3840, 2160, RGBA8_UNORM, TARGET_UNORDERED, 2), true, true));
        assert!(!wanted(&shape(1920, 1080, RGBA8_UNORM, TARGET_UNORDERED, 1), true, true));
    }

    #[test]
    fn depth_target_outside_pool_matches_strictly() {
        let ds = shape(3840, 2160, DEPTH_FORMAT, DEPTH, 1);
        assert!(depth_wanted(&ds, true, true));
        assert!(!depth_wanted(&ds, false, true));
        assert!(!depth_wanted(&shape(3840, 2160, DEPTH_FORMAT, DEPTH | UNORDERED, 1), true, true));
    }

    #[test]
    fn output_resolution_and_override_gate_properly() {
        assert!(fits_1080p(Some((1920, 1080))));
        assert!(fits_1080p(Some((1280, 720))));
        assert!(!fits_1080p(Some((2560, 1440))));
        assert!(!fits_1080p(Some((2560, 1080))));
        assert!(!fits_1080p(Some((3840, 2160))));
        assert!(!fits_1080p(None));

        assert!(eligible_for_card(true, None));
        assert!(!eligible_for_card(false, None));
        assert!(!eligible_for_card(true, Some(false)));
        assert!(eligible_for_card(true, Some(true)));
        assert!(eligible_for_card(false, Some(true)));
    }

    #[test]
    fn viewport_and_scissor_halving_is_exact() {
        let vp = [0.0, 0.0, 3840.0, 2160.0, 0.0, 1.0];
        assert!(exceeds(vp));
        assert_eq!(viewport(vp), [0.0, 0.0, 1920.0, 1080.0, 0.0, 1.0]);
        assert!(!exceeds([0.0, 0.0, 1920.0, 1080.0, 0.0, 1.0]));
        assert_eq!(scissor([1, 3, 3839, 2159]), [0, 1, 1920, 1080]);
        assert_eq!(scissor([0, 0, 3840, 2160]), [0, 0, 1920, 1080]);
    }
}
