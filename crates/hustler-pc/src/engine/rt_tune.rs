// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
//! Opt-in RT/BVH & RTGI tuners for `Stock` / `Tuned` / `Boost` parity across
//! Native PC and Classic builds.
//!
//! Default OFF: when no tuner env is enabled, zero bytes are patched and zero
//! runtime writes occur. Static patches verify original executable bytes first.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static BVH_CLAMP_DONE: AtomicBool = AtomicBool::new(false);

const RTGI_RAY_BUDGET_DEFAULT: f32 = 0.80;
const RTGI_RAY_BUDGET_MIN: f32 = 0.50;

/// All 4 RT quality tier `+0x08` entries (Low/Med/High/Ultra) + runtime mirror `0x146B4DCE8`.
const RTGI_RAY_BUDGET_RVAS: [usize; 5] = [
    0x6B4_D768, // Low  +0x08
    0x6B4_D868, // Med  +0x08 (Series S)
    0x6B4_D968, // High +0x08 (Series X)
    0x6B4_DA68, // Ultra +0x08
    0x6B4_DCE8, // Runtime mirror
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TuneTier {
    Off,
    BvhClampOnly,
    TierA,
}

fn parse_bool(value: Option<&str>) -> Option<bool> {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => Some(true),
        Some("0" | "off" | "false" | "no") => Some(false),
        _ => None,
    }
}

fn resolve_tier(pongo: Option<&str>, tier_a: Option<&str>) -> TuneTier {
    if parse_bool(pongo) == Some(false) {
        return TuneTier::Off;
    }
    if parse_bool(tier_a) == Some(true) {
        return TuneTier::TierA;
    }
    if parse_bool(pongo) == Some(true) {
        return TuneTier::BvhClampOnly;
    }
    TuneTier::Off
}

fn tune_tier() -> TuneTier {
    static TIER: OnceLock<TuneTier> = OnceLock::new();
    *TIER.get_or_init(|| {
        resolve_tier(
            std::env::var("LARP_PONGO_RT_TUNE").ok().as_deref(),
            std::env::var("LARP_TIER_A_TUNE").ok().as_deref(),
        )
    })
}

fn parse_rt_icb_tune(value: Option<&str>) -> Option<[u32; 4]> {
    let raw = value?.trim().to_ascii_lowercase();
    match raw.as_str() {
        "" | "0" | "off" | "false" | "no" => None,
        "1" | "on" | "true" | "yes" | "med" | "default" => Some([160, 160, 48, 48]),
        "2" | "strong" | "half" => Some([128, 128, 32, 32]),
        _ => None,
    }
}

fn rt_icb_tune() -> Option<[u32; 4]> {
    static VAL: OnceLock<Option<[u32; 4]>> = OnceLock::new();
    *VAL.get_or_init(|| parse_rt_icb_tune(std::env::var("LARP_RT_ICB_TUNE").ok().as_deref()))
}

fn parse_rtgi_ray_budget(value: Option<&str>) -> Option<f32> {
    let raw = value?.trim().to_ascii_lowercase();
    match raw.as_str() {
        "" | "0" | "off" | "false" | "no" => None,
        "1" | "on" | "true" | "yes" => Some(RTGI_RAY_BUDGET_DEFAULT),
        _ => {
            let v: f32 = raw.parse().ok()?;
            if !v.is_finite() || v <= 0.0 || v >= 0.999 {
                None
            } else {
                Some(v.clamp(RTGI_RAY_BUDGET_MIN, 0.99))
            }
        }
    }
}

fn rtgi_ray_budget() -> Option<f32> {
    static VAL: OnceLock<Option<f32>> = OnceLock::new();
    *VAL.get_or_init(|| parse_rtgi_ray_budget(std::env::var("LARP_RTGI_RAY_BUDGET").ok().as_deref()))
}

fn to_bytes_f32_12(a: &[f32; 12]) -> [u8; 48] {
    let mut out = [0u8; 48];
    for (i, v) in a.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out
}

fn to_bytes_f32_4(a: &[f32; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (i, v) in a.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out
}

fn to_bytes_f32_3(a: &[f32; 3]) -> [u8; 12] {
    let mut out = [0u8; 12];
    for (i, v) in a.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    out
}

/// Applies opt-in static `.data` RT/RTGI patches before the title starts.
///
/// # Safety
/// `base` is the mapped image of `title::BUILD` (`b99f876b...`) and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) {
    TITLE_BASE.store(base, Ordering::Release);

    // 1. Asymmetric `IC_B`-Only far-cell cadence (`LARP_RT_ICB_TUNE=1|2`).
    if let Some(icb) = rt_icb_tune() {
        let mut old_icb = [0u8; 16];
        let mut new_icb = [0u8; 16];
        for (i, (&ov, &nv)) in [256u32, 256, 64, 64].iter().zip(icb.iter()).enumerate() {
            old_icb[i * 4..i * 4 + 4].copy_from_slice(&ov.to_le_bytes());
            new_icb[i * 4..i * 4 + 4].copy_from_slice(&nv.to_le_bytes());
        }
        // SAFETY: verified exact build and original `[256,256,64,64]` before title start.
        match unsafe { larp_loader::patch(base + 0x6B4_DE0C, &old_icb, &new_icb) } {
            Ok(()) => tracing::info!(ic_b = ?icb, "rt_tune: IC_B far-cell cadence applied (IC_A near kept 100% Stock)"),
            Err(e) => tracing::warn!(ic_b = ?icb, "rt_tune: IC_B patch at +0x6b4de0c skipped: {e}"),
        }
    }

    // 2. RTGI `ray_budget` across all 4 RT tiers + runtime mirror (`LARP_RTGI_RAY_BUDGET=0.80`).
    if let Some(budget) = rtgi_ray_budget() {
        let old_one = 1.0f32.to_le_bytes();
        let new_val = budget.to_le_bytes();
        let mut patched = 0usize;
        for &rva in &RTGI_RAY_BUDGET_RVAS {
            // SAFETY: verified exact build and original `1.0f32` before title start.
            if unsafe { larp_loader::patch(base + rva, &old_one, &new_val) }.is_ok() {
                patched += 1;
            }
        }
        tracing::info!(ray_budget = budget, sites = patched, expected = RTGI_RAY_BUDGET_RVAS.len(), "rt_tune: RTGI ray_budget applied (3/3 GI bounce bits kept ON)");
    }

    let tier = tune_tier();
    if tier == TuneTier::Off {
        BVH_CLAMP_DONE.store(true, Ordering::Release);
        return;
    }
    if tier != TuneTier::TierA {
        return;
    }

    // 3. Tier-A RT roughness/ray-distance/fade table tuning (keeps IC cadence, pool tier & 3/3 GI bounce ON).
    let old_rough: [f32; 12] = [0.75, 1.0, 0.75, 0.75, 0.75, 1.0, 0.75, 0.75, 0.75, 1.0, 0.75, 0.75];
    let new_rough: [f32; 12] = [0.50, 1.0, 0.50, 0.50, 0.50, 1.0, 0.50, 0.50, 0.50, 1.0, 0.50, 0.50];
    // SAFETY: exact verified bytes in mapped `title::BUILD` before title start.
    let ok_rough = unsafe { larp_loader::patch(base + 0x6B4_D8E0, &to_bytes_f32_12(&old_rough), &to_bytes_f32_12(&new_rough)) }.is_ok();
    let ok_r50 = unsafe { larp_loader::patch(base + 0x6B4_D8B0, &to_bytes_f32_4(&[0.3, 0.4, 0.3, 0.3]), &to_bytes_f32_4(&[0.2, 0.3, 0.2, 0.2])) }.is_ok();
    let ok_40 = unsafe { larp_loader::patch(base + 0x6B4_D8A0, &24u32.to_le_bytes(), &16u32.to_le_bytes()) }.is_ok();
    let ok_ray_dist = unsafe { larp_loader::patch(base + 0x6B4_D93C, &to_bytes_f32_3(&[50.0, 50.0, 50.0]), &to_bytes_f32_3(&[35.0, 35.0, 35.0])) }.is_ok();
    let ok_fade = unsafe { larp_loader::patch(base + 0x6B4_E010, &to_bytes_f32_4(&[75.0, 150.0, 75.0, 75.0]), &to_bytes_f32_4(&[55.0, 110.0, 55.0, 55.0])) }.is_ok();

    tracing::info!(
        rt_roughness = ok_rough,
        rt_r50 = ok_r50,
        rt_40 = ok_40,
        rt_ray_dist = ok_ray_dist,
        rt_fade = ok_fade,
        "rt_tune: Tier-A static RT table applied (LARP_TIER_A_TUNE=1; LARP_PONGO_RT_TUNE=0 disables)"
    );
}

/// Sanity bounds for initialized RAGE9 BVH distance floats (never overwrite zero/uninitialized slots,
/// and never raise presets like `bvh_quality=low` that are already below `want`).
fn clamp_bvh_distance(cur: f32, want: f32) -> Option<f32> {
    if cur.is_finite() && cur > want + 0.5 && cur <= 2000.0 {
        Some(want)
    } else {
        None
    }
}

fn bvh_struct_initialized(f40: f32, f78: f32) -> bool {
    f40.is_finite() && (50.0..=2000.0).contains(&f40) && f78.is_finite() && (50.0..=2000.0).contains(&f78)
}

/// Applies runtime post-settings BVH 300m clamp & Tier-A distance clamps idempotently
/// once the title's `bvh_mgr` initializes. Single atomic fast-path when disabled or done.
pub(crate) fn apply_runtime_clamps(trigger: &str) {
    if BVH_CLAMP_DONE.load(Ordering::Acquire) {
        return;
    }
    let tier = tune_tier();
    if tier == TuneTier::Off {
        BVH_CLAMP_DONE.store(true, Ordering::Release);
        return;
    }
    let base = TITLE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }

    let is_tier_a = tier == TuneTier::TierA;
    let want_bvh_max: f32 = 300.0;
    let bvh_mul: f32 = 0.75;
    let want_bvh_110: f32 = 150.0 * bvh_mul;

    let mut small_cull_ok = false;
    let mut tree_ok = false;
    let mut bvh_max_ok = false;
    let mut bvh_struct_ok = false;
    let mut bvh_mirror_f4_ok = false;
    let mut bvh_mirror_110_ok = false;

    // SAFETY: verified exact `title::BUILD` `.data` globals on the single-threaded settings hook.
    unsafe {
        if is_tier_a {
            let sc_ptr = (base + 0x684_984C) as *mut f32;
            let sc_cur = sc_ptr.read_unaligned();
            if (sc_cur - 1.0).abs() < 0.05 || (sc_cur - 1.35).abs() < 0.01 {
                sc_ptr.write_unaligned(1.35);
                small_cull_ok = true;
            }
            let ti_s_ptr = (base + 0x68B_D190) as *mut f32;
            let ti_d_ptr = (base + 0x68B_D14C) as *mut f32;
            let ti_s = ti_s_ptr.read_unaligned();
            let ti_d = ti_d_ptr.read_unaligned();
            if ((ti_s - 1.0).abs() < 0.05 || (ti_s - 0.75).abs() < 0.01)
                && ((ti_d - 300.0).abs() < 1.0 || (ti_d - 200.0).abs() < 1.0)
            {
                ti_s_ptr.write_unaligned(0.75);
                ti_d_ptr.write_unaligned(200.0);
                tree_ok = true;
            }
        }

        // `bvh_max_dist_float` (`+0x6ADE5B0`: 1200m -> 300m, saves ~100-150 MiB TLAS/BLAS VRAM on 6 GB).
        let bvh_max_ptr = (base + 0x6AD_E5B0) as *mut f32;
        let bvh_cur = bvh_max_ptr.read_unaligned();
        if bvh_cur > want_bvh_max + 1.0 || (bvh_cur - want_bvh_max).abs() < 1.0 {
            bvh_max_ptr.write_unaligned(want_bvh_max);
            bvh_max_ok = true;
        }

        let mut seen_bvh = None;
        let bvh_mgr = ((base + 0x852_7DC8) as *const usize).read_unaligned();
        if bvh_mgr >= 0x10000 {
            let cfg = bvh_mgr + 0x140;
            let f40 = ((cfg + 0x40) as *const f32).read_unaligned();
            let f78 = ((cfg + 0x78) as *const f32).read_unaligned();
            let bvh_ready = if is_tier_a {
                let want_f40 = (400.0 * bvh_mul).min(want_bvh_max);
                let want_f78 = (500.0 * bvh_mul).min(want_bvh_max);
                if (f40 - 400.0).abs() < 0.5 && (f78 - 500.0).abs() < 0.5 {
                    for (off, orig) in [
                        (0x40usize, 400.0f32),
                        (0x74, 64.0),
                        (0x78, 500.0),
                        (0xE4, 150.0),
                        (0x108, 160.0),
                        (0x114, 100.0),
                        (0x118, 80.0),
                        (0x11C, 400.0),
                    ] {
                        ((cfg + off) as *mut f32).write_unaligned((orig * bvh_mul).min(want_bvh_max));
                    }
                    bvh_struct_ok = true;
                    true
                } else if (f40 - want_f40).abs() < 0.5 && (f78 - want_f78).abs() < 0.5 {
                    bvh_struct_ok = true;
                    true
                } else if bvh_struct_initialized(f40, f78) {
                    // Preset like `bvh_quality=low` has lower base distances: clamp strictly downward (`min(cur, want)`).
                    for (off, orig) in [
                        (0x40usize, 400.0f32),
                        (0x74, 64.0),
                        (0x78, 500.0),
                        (0xE4, 150.0),
                        (0x108, 160.0),
                        (0x114, 100.0),
                        (0x118, 80.0),
                        (0x11C, 400.0),
                    ] {
                        let ptr = (cfg + off) as *mut f32;
                        let cur = ptr.read_unaligned();
                        let want = (orig * bvh_mul).min(want_bvh_max);
                        if let Some(clamped) = clamp_bvh_distance(cur, want) {
                            ptr.write_unaligned(clamped);
                        }
                    }
                    bvh_struct_ok = true;
                    true
                } else {
                    false
                }
            } else if bvh_struct_initialized(f40, f78) {
                for off in [0x40usize, 0x78, 0x11C] {
                    let ptr = (cfg + off) as *mut f32;
                    let cur = ptr.read_unaligned();
                    if let Some(clamped) = clamp_bvh_distance(cur, want_bvh_max) {
                        ptr.write_unaligned(clamped);
                    }
                }
                bvh_struct_ok = true;
                true
            } else {
                false
            };

            if bvh_ready {
                let f_f4_ptr = (cfg + 0xF4) as *mut f32;
                let f_f4 = f_f4_ptr.read_unaligned();
                seen_bvh = Some((f40, f78, f_f4));
                if let Some(clamped) = clamp_bvh_distance(f_f4, want_bvh_max) {
                    f_f4_ptr.write_unaligned(clamped);
                    bvh_mirror_f4_ok = true;
                } else if f_f4.is_finite() && f_f4 >= 50.0 && f_f4 <= want_bvh_max + 1.0 {
                    bvh_mirror_f4_ok = true;
                }

                if is_tier_a {
                    let f_110_ptr = (cfg + 0x110) as *mut f32;
                    let f_110 = f_110_ptr.read_unaligned();
                    if f_110 > want_bvh_110 && f_110 <= 400.0 {
                        f_110_ptr.write_unaligned(want_bvh_110);
                        bvh_mirror_110_ok = true;
                    } else if (f_110 - want_bvh_110).abs() < 0.5 {
                        bvh_mirror_110_ok = true;
                    }
                }
                if bvh_mirror_f4_ok || bvh_struct_ok {
                    BVH_CLAMP_DONE.store(true, Ordering::Release);
                }
            }
        }
        if bvh_mirror_f4_ok || bvh_struct_ok || trigger == "settings_applied" {
            tracing::info!(
                trigger,
                tier = ?tier,
                small_cull = small_cull_ok,
                tree_imposter = tree_ok,
                bvh_max = bvh_max_ok,
                bvh_struct = bvh_struct_ok,
                bvh_mirror_f4 = bvh_mirror_f4_ok,
                bvh_mirror_110 = bvh_mirror_110_ok,
                bvh_seen = ?seen_bvh,
                "rt_tune: runtime BVH/LOD clamps applied"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_defaults_off_and_respects_kill_switch() {
        assert_eq!(resolve_tier(None, None), TuneTier::Off);
        assert_eq!(resolve_tier(Some("0"), Some("1")), TuneTier::Off);
        assert_eq!(resolve_tier(Some("off"), Some("on")), TuneTier::Off);
        assert_eq!(resolve_tier(None, Some("1")), TuneTier::TierA);
        assert_eq!(resolve_tier(Some("1"), None), TuneTier::BvhClampOnly);
        assert_eq!(resolve_tier(Some("1"), Some("1")), TuneTier::TierA);
    }

    #[test]
    fn icb_and_rtgi_parsers_handle_defaults_and_bounds() {
        assert_eq!(parse_rt_icb_tune(None), None);
        assert_eq!(parse_rt_icb_tune(Some("0")), None);
        assert_eq!(parse_rt_icb_tune(Some("1")), Some([160, 160, 48, 48]));
        assert_eq!(parse_rt_icb_tune(Some("2")), Some([128, 128, 32, 32]));

        assert_eq!(parse_rtgi_ray_budget(None), None);
        assert_eq!(parse_rtgi_ray_budget(Some("0")), None);
        assert_eq!(parse_rtgi_ray_budget(Some("1")), Some(0.80));
        assert_eq!(parse_rtgi_ray_budget(Some("0.80")), Some(0.80));
        assert_eq!(parse_rtgi_ray_budget(Some("0.20")), Some(0.50));
        assert_eq!(parse_rtgi_ray_budget(Some("1.0")), None);
    }

    #[test]
    fn bvh_distance_clamp_never_raises_low_preset_or_writes_uninitialized() {
        assert!(!bvh_struct_initialized(0.0, 0.0));
        assert!(!bvh_struct_initialized(f32::NAN, 500.0));
        assert!(bvh_struct_initialized(250.0, 350.0));
        assert!(bvh_struct_initialized(400.0, 500.0));

        assert_eq!(clamp_bvh_distance(400.0, 300.0), Some(300.0));
        assert_eq!(clamp_bvh_distance(250.0, 300.0), None, "low preset already below 300m must stay untouched");
        assert_eq!(clamp_bvh_distance(300.0, 300.0), None);
        assert_eq!(clamp_bvh_distance(0.0, 300.0), None);
        assert_eq!(clamp_bvh_distance(f32::NAN, 300.0), None);
        assert_eq!(clamp_bvh_distance(5000.0, 300.0), None);
    }
}
