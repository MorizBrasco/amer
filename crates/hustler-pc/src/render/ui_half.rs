// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
//! Half-size host copies of the title's 4K interface & Pause Map targets, on a card
//! short of memory (`<= 9,600 MiB` VRAM — covers 4/6/8 GB GPUs) whose
//! configured output fits in `<= 1920x1080`.
//!
//! Whatever the output, the title draws its interface (start screen, menus, HUD) and
//! Pause Map into 3840x2160 targets (`own_memory` RGBA8 UI planes + `pool 0` / non-own
//! BGRA8 Map RTs, RGBA8_SRGB menu RT, and D32S8 UI/Map depth buffers). On a
//! `<= 1080p` output every second row and column is downsampled away; keeping the host
//! copies at 1920x1080 saves ~230–264 MiB of physical VRAM (and eliminates the +96–128 MiB
//! Map-open spike on 4 GB GPUs) with identical 1:1 sharpness at `<= 1080p`.
//!
//! `A8_UNORM` (`fmt=65`, 8 MiB Pause Map fog-of-war alpha mask) is intentionally kept
//! at native 4K so screen-space UV / texel sampling never stretches fog shadows 2x over
//! the map.
//!
//! 1440p / 4K / ultrawide outputs and `>= 10 GB` cards stay at native 4K automatically.
//! Opt out globally with `LARP_UI_HALF=0`, opt out of pool/non-own 4K halving with
//! `LARP_UI_HALF_POOL=0`, or opt out of Pause Map `BGRA8`+`D32S8` halving with
//! `LARP_UI_HALF_MAP=0`.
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
/// `DXGI_FORMAT_B8G8R8A8_UNORM`, render target / target+UAV (Pause Map pool 0 targets).
const BGRA8_UNORM: u32 = 87;
const TARGET_UNORDERED: u32 = TARGET | UNORDERED;
/// `DXGI_FORMAT_R32G8X24_TYPELESS`, depth target only (UI & Pause Map depth+stencil).
const DEPTH_FORMAT: u32 = 19;
/// Max `pool 0` step span for the Pause Map depth target (`tex660`: `steps=[180..181]`, span 1).
/// UI depth (`tex7`) spans `steps=[133..191]` (span 58); non-pool depth (`tex5`) has `None`.
const MAP_DEPTH_MAX_STEP_SPAN: u32 = 4;

/// Pixel shader hash of the Pause Map composite pass (`tex647`/`tex648`/`tex645` + blurred
/// fog `tex558` -> `tex644`). It queries `GetDimensions(tex647)` (returning 1920x1080 when
/// halved) and multiplies `(W*u, H*v)` by `cb128` (`b0.6`, 0x150 B) registers 7 and 8
/// (inverse screen-to-world X/Y columns). Scaling those two columns by `2.0` restores exact
/// 1:1 fog-of-war alignment with `+0 MiB` VRAM overhead.
const MAP_COMPOSITE_PS: u64 = 0xa81ef4e3589ae3fa;
const MAP_COMPOSITE_CBV_SLOT: u8 = 0;
const MAP_COMPOSITE_CBV_ENTRY: u32 = 6;
/// Byte range of `cb128` registers 7 and 8 (`2 * 16 = 32` bytes = 8 `f32` lanes).
pub(crate) const MAP_COMPOSITE_CBV_MIN_BYTES: usize = 9 * 16;
const MAP_COMPOSITE_XY_START: usize = 7 * 16;
const MAP_COMPOSITE_XY_END: usize = 9 * 16;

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

fn map_override_flag() -> Option<bool> {
    static FLAG: OnceLock<Option<bool>> = OnceLock::new();
    *FLAG.get_or_init(|| parse_env_bool("LARP_UI_HALF_MAP"))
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

fn map_enabled_now() -> bool {
    map_override_flag().unwrap_or(true)
}

fn is_map_depth_span(pool_steps: Option<[u32; 2]>) -> bool {
    pool_steps.is_some_and(|[first, last]| last >= first && last - first <= MAP_DEPTH_MAX_STEP_SPAN)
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

/// Whether a non-`own_memory` 4K UI / Pause Map colour target (`RGBA8_SRGB` UI RT,
/// and optionally `BGRA8` Pause Map RTs when `map_ok` is true) should be allocated at
/// 1920x1080. `A8_UNORM` (Pause Map fog-of-war mask) is always excluded.
pub(crate) fn pool_color_wanted(shape: &Shape, own_memory: bool, eligible: bool, pool_ok: bool, map_ok: bool) -> bool {
    if own_memory || !eligible || !pool_ok || !is_4k_2d_single(shape) {
        return false;
    }
    let flags = shape.flags & 7;
    match (shape.format, flags) {
        (RGBA8_SRGB, TARGET) => true,
        (BGRA8_UNORM, TARGET | TARGET_UNORDERED) => map_ok,
        _ => false,
    }
}

/// Whether a title texture of `shape` is a 4K depth+stencil target (`D32S8`, `DEPTH` only,
/// never UAV) that should be halved alongside the UI & Pause Map targets.
/// When `map_ok` is false, short-window `pool 0` Map depth (`tex660`, `steps=[180..181]`)
/// stays 4K so its dimensions always match the 4K `BGRA8` Pause Map RTVs.
pub(crate) fn depth_wanted(
    shape: &Shape,
    own_memory: bool,
    eligible: bool,
    pool_ok: bool,
    map_ok: bool,
    pool_steps: Option<[u32; 2]>,
) -> bool {
    (own_memory || pool_ok)
        && eligible
        && is_4k_2d_single(shape)
        && shape.format == DEPTH_FORMAT
        && (shape.flags & 7) == DEPTH
        && (map_ok || !is_map_depth_span(pool_steps))
}

/// Looks up the `pool 0` step window for `(object, address)` if present.
fn pool_steps_of(object: usize, address: u64) -> Option<[u32; 2]> {
    if object < 0x1_0000 || address == 0 {
        return None;
    }
    crate::engine::pool::all().iter().find_map(|pool| {
        let it = pool.at(address).filter(|it| it.object == object)?;
        (it.steps[0] <= it.steps[1]).then_some(it.steps)
    })
}

/// Runtime check for whether `shape` (`own_memory`) should be allocated at 1920x1080.
pub(crate) fn should_halve(shape: &Shape, own_memory: bool, object: usize, address: u64) -> bool {
    if (shape.width, shape.height) != FULL {
        return false;
    }
    let eligible = enabled_now();
    if !eligible {
        return false;
    }
    let pool_ok = pool_enabled_now();
    let map_ok = map_enabled_now();
    wanted(shape, own_memory, eligible)
        || pool_color_wanted(shape, own_memory, eligible, pool_ok, map_ok)
        || depth_wanted(
            shape,
            own_memory,
            eligible,
            pool_ok,
            map_ok,
            if !map_ok && !own_memory && shape.format == DEPTH_FORMAT { pool_steps_of(object, address) } else { None },
        )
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

/// Whether `pixel` is the Pause Map composite shader whose `cb128` inverse-screen columns
/// need `2.0` compensation when the 4K Map targets are halved to 1920x1080.
#[inline]
pub(crate) const fn is_map_composite_ps(pixel: Option<u64>) -> bool {
    matches!(pixel, Some(MAP_COMPOSITE_PS))
}

/// Whether table CBV `(slot, entry)` is `cb128` (`b0.6`) of the Pause Map composite shader.
#[inline]
pub(crate) const fn is_map_composite_cbv(slot: u8, entry: u32) -> bool {
    slot == MAP_COMPOSITE_CBV_SLOT && entry == MAP_COMPOSITE_CBV_ENTRY
}

/// Scales `cb128` registers 7 and 8 (`+0x70..+0x90`, 8 little-endian `f32` lanes) by `2.0`
/// in place so `GetDimensions(1920x1080) * uv * (2 * col)` matches `GetDimensions(3840x2160) * uv * col`.
pub(crate) fn scale_map_composite_cbuf(bytes: &mut [u8]) -> bool {
    if bytes.len() < MAP_COMPOSITE_XY_END {
        return false;
    }
    for lane in bytes[MAP_COMPOSITE_XY_START..MAP_COMPOSITE_XY_END].chunks_exact_mut(4) {
        let v = f32::from_le_bytes([lane[0], lane[1], lane[2], lane[3]]);
        lane.copy_from_slice(&(v * 2.0).to_le_bytes());
    }
    true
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
        // Pause Map BGRA8 RTs (TARGET and TARGET|UNORDERED) require map_ok.
        assert!(pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, TARGET, 1), false, true, true, true));
        assert!(pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, TARGET_UNORDERED, 1), false, true, true, true));
        assert!(!pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, TARGET, 1), false, true, true, false));
        assert!(!pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, TARGET_UNORDERED, 1), false, true, true, false));
        // UI RGBA8_SRGB (TARGET only) stays halved even when map_ok is false.
        assert!(pool_color_wanted(&shape(3840, 2160, RGBA8_SRGB, TARGET, 1), false, true, true, true));
        assert!(pool_color_wanted(&shape(3840, 2160, RGBA8_SRGB, TARGET, 1), false, true, true, false));
        // Pause Map A8_UNORM (fmt=65) fog-of-war mask is NEVER halved (prevents 2x stretched fog shadows).
        assert!(!pool_color_wanted(&shape(3840, 2160, 65, TARGET, 1), false, true, true, true));
        // Opt-out / ineligible / own_memory.
        assert!(!pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, TARGET, 1), false, true, false, true));
        assert!(!pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, TARGET, 1), false, false, true, true));
        assert!(!pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, TARGET, 1), true, true, true, true));
        // Never touch unverified HDR/composite pool formats (fmt 24 R10G10B10A2, fmt 26 R11G11B10F) or UAV-only.
        assert!(!pool_color_wanted(&shape(3840, 2160, 24, TARGET_UNORDERED, 1), false, true, true, true));
        assert!(!pool_color_wanted(&shape(3840, 2160, 26, TARGET, 1), false, true, true, true));
        assert!(!pool_color_wanted(&shape(3840, 2160, BGRA8_UNORM, UNORDERED, 1), false, true, true, true));
        assert!(!pool_color_wanted(&shape(3840, 2160, RGBA8_SRGB, TARGET_UNORDERED, 1), false, true, true, true));
        assert!(!pool_color_wanted(&shape(1920, 1080, BGRA8_UNORM, TARGET, 1), false, true, true, true));
    }

    #[test]
    fn depth_target_matches_own_and_pool_when_enabled() {
        let ds = shape(3840, 2160, DEPTH_FORMAT, DEPTH, 1);
        assert!(depth_wanted(&ds, true, true, false, true, None));
        assert!(!depth_wanted(&ds, false, true, false, true, None));
        assert!(depth_wanted(&ds, false, true, true, true, None));
        assert!(depth_wanted(&ds, false, true, true, true, Some([180, 181])));
        // When map_ok is false: UI depth (tex5 None, tex7 [133..191]) stays halved,
        // while Pause Map depth (tex660 [180..181]) stays 4K to match 4K BGRA8 RTVs.
        assert!(depth_wanted(&ds, false, true, true, false, None));
        assert!(depth_wanted(&ds, false, true, true, false, Some([133, 191])));
        assert!(!depth_wanted(&ds, false, true, true, false, Some([180, 181])));
        assert!(!depth_wanted(&ds, false, false, true, true, None));
        assert!(!depth_wanted(&shape(3840, 2160, DEPTH_FORMAT, DEPTH | UNORDERED, 1), false, true, true, true, None));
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

    #[test]
    fn map_composite_cbuf_scales_only_xy_inverse_matrix_columns() {
        assert!(is_map_composite_ps(Some(0xa81ef4e3589ae3fa)));
        assert!(!is_map_composite_ps(Some(0xb4cd8ffc694ed96e)));
        assert!(!is_map_composite_ps(None));
        assert!(is_map_composite_cbv(0, 6));
        assert!(!is_map_composite_cbv(0, 5));
        assert!(!is_map_composite_cbv(1, 6));

        // Too-short buffer must be rejected without modifying any bytes.
        let mut short = vec![0xABu8; MAP_COMPOSITE_CBV_MIN_BYTES - 4];
        assert!(!scale_map_composite_cbuf(&mut short));
        assert!(short.iter().all(|&b| b == 0xAB));

        // Full 0x150-byte cb128 (b0.6): only registers 7 and 8 (f32 lanes 28..36) double.
        let mut raw = [0u8; 0x150];
        for lane in 0..(0x150 / 4) {
            let val = if lane % 2 == 0 { (lane as f32) + 0.25 } else { -((lane as f32) + 0.5) };
            raw[lane * 4..(lane + 1) * 4].copy_from_slice(&val.to_le_bytes());
        }
        let before = raw;
        assert!(scale_map_composite_cbuf(&mut raw));
        for lane in 0..(0x150 / 4) {
            let orig = f32::from_le_bytes(before[lane * 4..(lane + 1) * 4].try_into().unwrap());
            let now = f32::from_le_bytes(raw[lane * 4..(lane + 1) * 4].try_into().unwrap());
            if (28..36).contains(&lane) {
                assert_eq!(now, orig * 2.0, "lane {lane} in reg 7..8 must double");
            } else {
                assert_eq!(now.to_bits(), orig.to_bits(), "lane {lane} outside reg 7..8 must stay bit-exact");
            }
        }
    }
}
