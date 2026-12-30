// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Per-View Secondary/Shadow Sub-Texel Culling.
//!
//! Post-hooks the engine's visibility threshold updater to scale the secondary
//! view threshold strictly for secondary/shadow/reflection views when opted in
//! via `LARP_SECONDARY_CULL=<scale>` (default `off`). Main Camera is guarded
//! and remains untouched.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use larp_game::hooks::Hooks;

const SECONDARY_CULL_DEFAULT: f32 = 1.65;
const SECONDARY_CULL_MAX: f32 = 4.0;

static ORIG_VIEW_CULL_UPDATE: AtomicUsize = AtomicUsize::new(0);
static SEC_CULL_POOL_ADDR: AtomicUsize = AtomicUsize::new(0);
static SEC_CULL_MAIN_ADDR: AtomicUsize = AtomicUsize::new(0);
static SEC_CULL_KIND_OFF: AtomicUsize = AtomicUsize::new(0);
static SEC_CULL_MAIN_KIND: AtomicU8 = AtomicU8::new(3);
static SEC_CULL_IN_OFF: AtomicUsize = AtomicUsize::new(0);
static SEC_CULL_OUT_OFF: AtomicUsize = AtomicUsize::new(0);
static SEC_CULL_TARGET_BITS: AtomicU32 = AtomicU32::new(0);
static SEC_CULL_MAIN_CALLS: AtomicU64 = AtomicU64::new(0);
static SEC_CULL_SCALED_CALLS: AtomicU64 = AtomicU64::new(0);
static SEC_CULL_LOGGED: AtomicBool = AtomicBool::new(false);

fn parse_scale(raw: Option<&str>) -> Option<f32> {
    let s = raw.map(str::trim).filter(|s| !s.is_empty())?;
    if s.eq_ignore_ascii_case("0")
        || s.eq_ignore_ascii_case("off")
        || s.eq_ignore_ascii_case("false")
        || s.eq_ignore_ascii_case("no")
    {
        return None;
    }
    if s.eq_ignore_ascii_case("1")
        || s.eq_ignore_ascii_case("on")
        || s.eq_ignore_ascii_case("true")
        || s.eq_ignore_ascii_case("yes")
    {
        return Some(SECONDARY_CULL_DEFAULT);
    }
    match s.parse::<f32>() {
        Ok(v) if v.is_finite() && v > 1.001 => Some(v.min(SECONDARY_CULL_MAX)),
        _ => None,
    }
}

/// Computes the exact multiplicative factor to apply to `[view + 0xC38]` after `0x140770B10`
/// runs so the effective secondary view threshold equals `max(cur_v20, target_scale)`
/// without compounding across frames.
fn cull_factor(cur_v20: f32, target_scale: f32) -> Option<f32> {
    if !cur_v20.is_finite() || !target_scale.is_finite() || cur_v20 <= 0.01 || target_scale <= cur_v20 + 0.005 {
        return None;
    }
    let factor = target_scale / cur_v20;
    if factor.is_finite() && factor > 1.001 && factor <= SECONDARY_CULL_MAX * 100.0 {
        Some(factor)
    } else {
        None
    }
}

/// Mirrors `0x140770B26..0x140770B70` pool bounds & live-slot validation so the post-hook
/// never dereferences an invalid/unallocated `View*` and only scales views `0x140770B10` populated.
#[inline]
unsafe fn is_live_pool_view(pool_ptr_addr: usize, view: usize) -> bool {
    if pool_ptr_addr < 0x10000 || view < 0x10000 {
        return false;
    }
    // SAFETY: `pool_ptr_addr` is verified `.data` global `base + 0x712_B5F0`.
    let pool = unsafe { (pool_ptr_addr as *const usize).read_unaligned() };
    if pool < 0x10000 {
        return false;
    }
    // SAFETY: live visibility view pool descriptor allocated by the title.
    let (arr, stride, cap, flags_arr, live_mask) = unsafe {
        let arr = (pool as *const usize).read_unaligned();
        let stride = ((pool + 0x8) as *const u32).read_unaligned() as usize;
        let cap = ((pool + 0xC) as *const u32).read_unaligned() as usize;
        let flags_arr = ((pool + 0x28) as *const usize).read_unaligned();
        let live_mask = ((pool + 0x30) as *const u32).read_unaligned();
        (arr, stride, cap, flags_arr, live_mask)
    };
    if arr < 0x10000 || flags_arr < 0x10000 || stride < 0xC40 || cap == 0 {
        return false;
    }
    let byte_len = stride.wrapping_mul(cap) & 0xFFFF_FFFF;
    let Some(end) = arr.checked_add(byte_len) else {
        return false;
    };
    if view < arr || view >= end {
        return false;
    }
    let rel = view - arr;
    if rel % stride != 0 {
        return false;
    }
    let idx = (rel / stride) & 0x00FF_FFFF;
    // SAFETY: `idx < cap`, so `flags_arr + idx * 4` is in-bounds of the title's pool flags array.
    let slot_flags = unsafe { ((flags_arr + idx * 4) as *const u32).read_unaligned() };
    ((!slot_flags) & live_mask) == 0
}

extern "system" fn view_cull_update_hook(view: usize, src: usize) {
    let orig_addr = ORIG_VIEW_CULL_UPDATE.load(Ordering::Acquire);
    // SAFETY: trampoline to verified `0x140770B10(View* rcx, const Src* rdx) -> void`.
    let original: extern "system" fn(usize, usize) = unsafe { std::mem::transmute(orig_addr) };
    original(view, src);

    let target = f32::from_bits(SEC_CULL_TARGET_BITS.load(Ordering::Relaxed));
    if target <= 1.001 {
        return;
    }
    let pool_addr = SEC_CULL_POOL_ADDR.load(Ordering::Relaxed);
    // SAFETY: verifies `view` is a live entry inside the title's visibility view pool.
    if !unsafe { is_live_pool_view(pool_addr, view) } {
        return;
    }
    let main_addr = SEC_CULL_MAIN_ADDR.load(Ordering::Relaxed);
    // SAFETY: `main_addr` is verified `.data` global `base + 0x99F_ECD8`.
    let main_cam = if main_addr >= 0x10000 {
        unsafe { (main_addr as *const usize).read_unaligned() }
    } else {
        0
    };
    let kind_off = SEC_CULL_KIND_OFF.load(Ordering::Relaxed);
    // SAFETY: `view` is a live `>= 0xC40`-byte view struct verified above.
    let kind = unsafe { ((view + kind_off) as *const u8).read_unaligned() };
    if (main_cam != 0 && view == main_cam) || kind == SEC_CULL_MAIN_KIND.load(Ordering::Relaxed) {
        SEC_CULL_MAIN_CALLS.fetch_add(1, Ordering::Relaxed);
        return;
    }

    let in_off = SEC_CULL_IN_OFF.load(Ordering::Relaxed);
    let out_off = SEC_CULL_OUT_OFF.load(Ordering::Relaxed);
    // SAFETY: `view` is live and `in_off (0x20)` / `out_off (0xC38)` are within `0xC50`.
    unsafe {
        let cur_v20 = ((view + in_off) as *const f32).read_unaligned();
        let Some(factor) = cull_factor(cur_v20, target) else {
            return;
        };
        let c38_ptr = (view + out_off) as *mut f32;
        let c38_before = c38_ptr.read_unaligned();
        if !c38_before.is_finite() || c38_before <= 0.0 {
            return;
        }
        let c38_after = c38_before * factor;
        if c38_after.is_finite() {
            c38_ptr.write_unaligned(c38_after);
            let n = SEC_CULL_SCALED_CALLS.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 64 && !SEC_CULL_LOGGED.swap(true, Ordering::AcqRel) {
                tracing::info!(
                    target_scale = target,
                    main_cam_untouched = SEC_CULL_MAIN_CALLS.load(Ordering::Relaxed),
                    secondary_views_scaled = n,
                    "secondary_cull: active on secondary/shadow views (Main Camera untouched)"
                );
            }
        }
    }
}

/// Installs the secondary/shadow sub-texel culling post-hook when enabled.
///
/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &Hooks) {
    let Some(target) = parse_scale(std::env::var("LARP_SECONDARY_CULL").ok().as_deref()) else {
        tracing::info!("secondary_cull: disabled via LARP_SECONDARY_CULL");
        return;
    };
    let Some(s) = hooks.secondary_cull else {
        return;
    };
    SEC_CULL_POOL_ADDR.store(base + s.view_pool, Ordering::Relaxed);
    SEC_CULL_MAIN_ADDR.store(base + s.main_camera, Ordering::Relaxed);
    SEC_CULL_KIND_OFF.store(s.kind_at, Ordering::Relaxed);
    SEC_CULL_MAIN_KIND.store(s.main_kind, Ordering::Relaxed);
    SEC_CULL_IN_OFF.store(s.threshold_in_at, Ordering::Relaxed);
    SEC_CULL_OUT_OFF.store(s.threshold_out_at, Ordering::Relaxed);
    SEC_CULL_TARGET_BITS.store(target.to_bits(), Ordering::Release);
    // SAFETY: prologue bytes verified by `super::before` against `b99f876b` 1.0.2.1.
    match unsafe { super::before(base, &s.update, view_cull_update_hook as *const () as usize, &ORIG_VIEW_CULL_UPDATE, "secondary_cull") } {
        Ok(()) => tracing::info!(target_scale = target, "secondary_cull: installed at +{:#x}", s.update.rva),
        Err(why) => tracing::warn!("{why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_secondary_cull_env() {
        assert_eq!(parse_scale(None), None);
        assert_eq!(parse_scale(Some("")), None);
        assert_eq!(parse_scale(Some("0")), None);
        assert_eq!(parse_scale(Some("off")), None);
        assert_eq!(parse_scale(Some("1.0")), None);
        assert_eq!(parse_scale(Some("on")), Some(SECONDARY_CULL_DEFAULT));
        assert_eq!(parse_scale(Some("2.0")), Some(2.0));
        assert_eq!(parse_scale(Some("99.0")), Some(SECONDARY_CULL_MAX));
    }

    #[test]
    fn cull_factor_reaches_target_without_compounding() {
        assert!((cull_factor(1.0, 1.65).unwrap() - 1.65).abs() < 1e-6);
        assert!((cull_factor(1.35, 1.65).unwrap() - (1.65 / 1.35)).abs() < 1e-6);
        assert_eq!(cull_factor(1.65, 1.65), None);
        assert_eq!(cull_factor(2.0, 1.65), None);
        assert_eq!(cull_factor(0.0, 1.65), None);
    }
}
