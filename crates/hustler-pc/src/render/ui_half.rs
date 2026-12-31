// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
//! Half-size host copies of the title's 4K interface & Pause Map targets, on a card
//! short of memory (`<= 9,600 MiB` VRAM — covers 4/6/8 GB GPUs) whose
//! configured output fits in `<= 1920x1080`.
//!
//! Whatever the output, the title draws its interface (start screen, menus, HUD) and
//! Pause Map into 3840x2160 targets (`own_memory` RGBA8 UI planes + `pool 0` / non-own
//! BGRA8 Map RTs, RGBA8_SRGB menu RT, A8 mask, and D32S8 UI/Map depth buffers). On a
//! `<= 1080p` output every second row and column is downsampled away; keeping the host
//! copies at 1920x1080 saves ~238–270 MiB of physical VRAM (and eliminates the +96–128 MiB
//! Map-open spike on 4 GB GPUs) with identical 1:1 sharpness at `<= 1080p`.
//!
//! 1440p / 4K / ultrawide outputs and `>= 10 GB` cards stay at native 4K automatically.
//! Opt out globally with `LARP_UI_HALF=0`, or opt out of pool/non-own 4K halving only
//! with `LARP_UI_HALF_POOL=0`.
use std::sync::OnceLock;

use super::textures::{DEPTH, Shape, TARGET, UNORDERED};

/// The title's 4K interface target size, and its half-size copy.
pub(crate) const FULL: (u64, u32) = (3840, 2160);
pub(crate) const HALF: (u64, u32) = (1920, 1080);

/// `D3D12_RESOURCE_DIMENSION_TEXTURE2D`.
const TEX2D: u32 = 3;
/// `DXGI_FORMAT_R8G8B8A8_UNORM`, render target + unordered access (`own_memory` UI planes).
const RGBA8_UNORM: u32 = 28;
/// `DXGI_FORMAT_R8G8B8A8_UNORM_SRGB`, render target (menu/UI target).
const RGBA8_SRGB: u32 = 29;
/// `DXGI_FORMAT_A8_UNORM`, render target (Pause Map mask).
const A8_UNORM: u32 = 65;
/// `DXGI_FORMAT_B8G8R8A8_UNORM`, render target / target+UAV (Pause Map pool 0 targets).
const BGRA8_UNORM: u32 = 87;
const TARGET_UNORDERED: u32 = TARGET | UNORDERED;
/// `DXGI_FORMAT_R32G8X24_TYPELESS`, depth target only (UI & Pause Map depth+stencil).
const DEPTH_FORMAT: u32 = 19;

fn parse_env_bool(name: &str) -> Option<bool> {
    match std::env::var(name).ok().as_deref().map(str::trim) {
        Some("0" | "false" | "FALSE" | "off" | "OFF" | "no" | "NO") => Some(false),
        Some("1" | "true" | "TRUE" | "on" | "ON" | "yes" | "YES") => Some(true),
        _ => None,
    }
}

fn override_flag() -> Option<bool> {
    static FLAG: OnceLock<Option<bool>> = OnceLock::new();
    *FLAG.get_or_init(|| parse_env_bool("LARP_UI_HALF"))
}

fn pool_override_flag() -> Option<bool> {
    static FLAG: OnceLock<Option<bool>> = OnceLock::new();
    *FLAG.get_or_init(|| parse_env_bool("LARP_UI_HALF_POOL"))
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

fn pool_enabled_now() -> bool {
    pool_override_flag().unwrap_or(true)
}

fn is_4k_2d_single(shape: &Shape) -> bool {
    shape.dimension == TEX2D
        && (shape.width, shape.height) == FULL
        && shape.mips <= 1
        && shape.depth <= 1
        && shape.samples <= 1
}

/// Whether a title texture of `shape` (`own_memory`: created with its own
/// memory, NOT at an alias-pool / video-plane address) is a 4K interface
/// colour target that should be made at 1920x1080.
pub(crate) fn wanted(shape: &Shape, own_memory: bool, eligible: bool) -> bool {
    own_memory
        && eligible
        && is_4k_2d_single(shape)
        && shape.format == RGBA8_UNORM
        && (shape.flags & 7) == TARGET_UNORDERED
}

/// Whether a non-`own_memory` 4K UI / Pause Map colour target (`BGRA8` Map RTs,
/// `RGBA8_SRGB` UI RT, `A8_UNORM` Map mask — verified 0 compute UAV writes and 0 copies)
/// should be allocated at 1920x1080.
pub(crate) fn pool_color_wanted(shape: &Shape, own_memory: bool, eligible: bool, pool_ok: bool) -> bool {
    if own_memory || !eligible || !pool_ok || !is_4k_2d_single(shape) {
        return false;
    }
    let flags = shape.flags & 7;
    matches!(
        (shape.format, flags),
        (BGRA8_UNORM, TARGET | TARGET_UNORDERED) | (RGBA8_SRGB, TARGET) | (A8_UNORM, TARGET)
    )
}

/// Whether a title texture of `shape` is a 4K depth+stencil target (`D32S8`, `DEPTH` only,
/// never UAV) that should be halved alongside the UI & Pause Map targets.
pub(crate) fn depth_wanted(shape: &Shape, own_memory: bool, eligible: bool, pool_ok: bool) -> bool {
    (own_memory || pool_ok)
        && eligible
        && is_4k_2d_single(shape)
        && shape.format == DEPTH_FORMAT
        && (shape.flags & 7) == DEPTH
}

/// Runtime check for whether `shape` (`own_memory`) should be allocated at 1920x1080.
pub(crate) fn should_halve(shape: &Shape, own_memory: bool) -> bool {
    if (shape.width, shape.height) != FULL {
        return false;
    }
    let eligible = enabled_now();
    if !eligible {
        return false;
    }
    let pool_ok = pool_enabled_now();
    wanted(shape, own_memory, eligible)
        || pool_color_wanted(shape, own_memory, eligible, pool_ok)
        || depth_wanted(shape, own_memory, eligible, pool_ok)
}

/// Whether the current draw's viewport and scissor must be halved for `ui_half`.
///
/// Always scales when any bound colour RTV is halved (preserving sub-rect HUD/Map
/// viewports inside the 4K canvas). When a non-halved scene RTV (`<= 1080p`) shares a
/// halved 4K DSV (`tex7`), leaves the viewport untouched so 3D rendering is never shrunk.
/// For depth-only draws (no colour RTV), scales only if the viewport exceeds 1920x1080.
#[inline]
pub(crate) fn should_scale_viewport(color_halved: bool, depth_halved: bool, has_color: bool, vp: [f32; 6]) -> bool {
    color_halved || (!has_color && depth_halved && exceeds(vp))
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
        // Alias pool / at_address textures must not match `wanted` (handled by `pool_color_wanted`).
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
    fn pool_4k_map_and_ui_targets_match_strictly() {
        // Pause Map BGRA8 RTs (TARGET and TARGET|UNORDERED).
        assert!(pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, TARGET, 1), false, true, true));
        assert!(pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, TARGET_UNORDERED, 1), false, true, true));
        // UI RGBA8_SRGB and Map A8_UNORM mask (TARGET only).
        assert!(pool_color_wanted(&shape(3840, 2160, RGBA8_SRGB, TARGET, 1), false, true, true));
        assert!(pool_color_wanted(&shape(3840, 2160, A8_UNORM, TARGET, 1), false, true, true));
        // Opt-out / ineligible / own_memory.
        assert!(!pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, TARGET, 1), false, true, false));
        assert!(!pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, TARGET, 1), false, false, true));
        assert!(!pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, TARGET, 1), true, true, true));
        // Never touch unverified HDR/composite pool formats (fmt 24 R10G10B10A2, fmt 26 R11G11B10F) or UAV-only.
        assert!(!pool_color_wanted(&shape(3840, 2160, 24, TARGET_UNORDERED, 1), false, true, true));
        assert!(!pool_color_wanted(&shape(3840, 2160, 26, TARGET, 1), false, true, true));
        assert!(!pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, UNORDERED, 1), false, true, true));
        assert!(!pool_color_wanted(&shape(3840, 2160, RGBA8_SRGB, TARGET_UNORDERED, 1), false, true, true));
        assert!(!pool_color_wanted(&shape(1920, 1080, BGRA8_UNORM, TARGET, 1), false, true, true));
    }

    #[test]
    fn depth_target_matches_own_and_pool_when_enabled() {
        let ds = shape(3840, 2160, DEPTH_FORMAT, DEPTH, 1);
        assert!(depth_wanted(&ds, true, true, false));
        assert!(!depth_wanted(&ds, false, true, false));
        assert!(depth_wanted(&ds, false, true, true));
        assert!(!depth_wanted(&ds, false, false, true));
        assert!(!depth_wanted(&shape(3840, 2160, DEPTH_FORMAT, DEPTH | UNORDERED, 1), false, true, true));
    }

    #[test]
    fn output_resolution_and_override_gate_properly() {
        assert!(fits_1080p(Some((1920, 1080))));
        assert!(fits_1080p(Some((1600, 900))));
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
    fn viewport_scaling_guards_scene_rt_sharing_halved_depth() {
        let vp_4k = [0.0, 0.0, 3840.0, 2160.0, 0.0, 1.0];
        let vp_sub_hud = [0.0, 0.0, 400.0, 200.0, 0.0, 1.0];
        let vp_720p = [0.0, 0.0, 1280.0, 720.0, 0.0, 1.0];
        // Non-halved scene RT (1280x720) paired with halved 4K DSV (tex7): MUST NOT scale!
        assert!(!should_scale_viewport(false, true, true, vp_720p));
        // Halved UI/Map RT (with or without halved DSV): MUST scale even for small HUD sub-rects.
        assert!(should_scale_viewport(true, true, true, vp_4k));
        assert!(should_scale_viewport(true, true, true, vp_sub_hud));
        assert!(should_scale_viewport(true, false, true, vp_sub_hud));
        // Depth-only pass onto halved DSV: scale only if viewport exceeds 1080p.
        assert!(should_scale_viewport(false, true, false, vp_4k));
        assert!(!should_scale_viewport(false, true, false, vp_720p));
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
