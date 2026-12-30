// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Adaptive distance-only streaming mip pressure (exact parity with `AMER v6.1.4` `cardmem::Pressure`).
//!
//! When VRAM stays below the process target (`budget - max(budget/32, 160 MiB)`, e.g. `4,991 MiB`
//! on a 6 GB RTX 4050 with `5,152 MiB` WDDM budget) and the streamed pool has zero refusals,
//! pressure stays at `level = 0` (0% visual change). Under VRAM pressure, ONLY far textures
//! (`bands 0..=1`, then `band 2`) thin by 1 mip while `band 3` (near camera / player / NPCs / road)
//! stays 100% mip-0 through level 3. Opt out via `LARP_STREAM_PRESSURE=0`.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// Maximum pressure level (`0` = full stock, `1` = far bands 0..=1 `-1` mip, `2` = far+mid bands 0..=2 `-1` mip).
/// Hard-capped at `2` so near camera textures (`band 3`: player, NPCs, clothes, road) stay 100% mip-0 FOREVER.
pub(crate) const MOST_PRESSURE: u32 = 2;
/// Highest level that VRAM over target alone can reach (equals `MOST_PRESSURE`; `band 3` never drops).
const CARD_OVER_MOST: u32 = 2;
const RAISE_FRAMES: u32 = 8;
/// Sustained refusal frames (~0.8s at 30 FPS) before escalating past `CARD_OVER_MOST`.
const RAISE_EMERGENCY_FRAMES: u32 = 24;
const LOWER_FRAMES: u32 = 450;
/// Fast recovery back to `CARD_OVER_MOST` once refusals stop.
const LOWER_EMERGENCY_FRAMES: u32 = 120;
const BOUNCE_FRAMES: u32 = 300;
const MOST_BOUNCES: u32 = 3;
/// Minimum safety margin below WDDM budget (`AMER v6.1.4` PR `#5690`: `5,152 - 161 = 4,991 MiB`).
const MARGIN_LEAST: u64 = 160 << 20;

/// Target local VRAM ceiling (`budget - max(budget / 32, 160 MiB)`).
#[inline]
pub(crate) fn vram_target(budget: u64) -> u64 {
    budget.saturating_sub((budget / 32).max(MARGIN_LEAST))
}

/// Mip levels dropped for distance `band` (`0` farthest .. `3` nearest) at pressure `level`.
///
/// | level | bands 0-1 (far) | band 2 (mid) | band 3 (near) |
/// |-------|-----------------|--------------|---------------|
/// | 0     | 0               | 0            | 0             |
/// | 1     | 1               | 0            | 0             |
/// | 2     | 1               | 1            | 0             |
#[inline]
pub(crate) fn adaptive_drop(level: u32, band: u32) -> u32 {
    if band >= 3 {
        return 0;
    }
    match level {
        0 => 0,
        1 => u32::from(band <= 1),
        _ => 1,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pressure {
    pub(crate) level: u32,
    hot: u32,
    calm: u32,
    bounces: u32,
    since_lower: u32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Sample {
    pub(crate) refused: u64,
    pub(crate) pool_milli: u64,
    pub(crate) card_over: bool,
}

impl Pressure {
    const NEW: Pressure = Pressure { level: 0, hot: 0, calm: 0, bounces: 0, since_lower: u32::MAX };

    /// Steps pressure by one frame; returns `Some(new_level)` iff the level changed.
    pub(crate) fn step(&mut self, s: Sample) -> Option<u32> {
        self.since_lower = self.since_lower.saturating_add(1);
        let card_pressed = s.card_over && self.level < CARD_OVER_MOST;
        let pressed = s.refused > 0 || card_pressed;
        if pressed {
            self.calm = 0;
            self.hot += 1;
            let needed = if self.level >= CARD_OVER_MOST { RAISE_EMERGENCY_FRAMES } else { RAISE_FRAMES };
            if self.hot >= needed && self.level < MOST_PRESSURE {
                self.hot = 0;
                if self.since_lower <= BOUNCE_FRAMES {
                    self.bounces = (self.bounces + 1).min(MOST_BOUNCES);
                }
                self.level += 1;
                return Some(self.level);
            }
            return None;
        }
        self.hot = 0;
        if self.level > CARD_OVER_MOST {
            self.calm += 1;
            if self.calm >= LOWER_EMERGENCY_FRAMES {
                self.calm = 0;
                self.level -= 1;
                self.since_lower = 0;
                return Some(self.level);
            }
            return None;
        }
        if s.pool_milli >= 900 || (s.card_over && self.level <= CARD_OVER_MOST) {
            self.calm = 0;
            return None;
        }
        self.calm += 1;
        if self.level > 0 && self.calm >= LOWER_FRAMES << self.bounces {
            self.calm = 0;
            self.level -= 1;
            self.since_lower = 0;
            if self.level == 0 {
                self.bounces = self.bounces.saturating_sub(1);
            }
            return Some(self.level);
        }
        None
    }
}

static LEVEL: AtomicU32 = AtomicU32::new(0);
static STATE: Mutex<(Pressure, u64)> = Mutex::new((Pressure::NEW, 0));
static BAND_CALLS: AtomicU64 = AtomicU64::new(0);

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_STREAM_PRESSURE")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// Lock-free hot-path query called by `engine::small::level` for every streamed texture band choice.
#[inline]
pub(crate) fn band_drop(band: u32) -> u32 {
    BAND_CALLS.fetch_add(1, Relaxed);
    adaptive_drop(LEVEL.load(Relaxed), band)
}

/// Current pressure level (`0..=4`).
#[inline]
pub(crate) fn level() -> u32 {
    LEVEL.load(Relaxed)
}

/// Steps adaptive streaming pressure once per presented frame (`render::card::look`).
pub(crate) fn tick(vram_used: u64, vram_budget: u64) {
    if !enabled() || vram_budget == 0 {
        return;
    }
    let Some((refused_total, pool_used, pool_budget)) = crate::system::streamed::pressure_sample() else {
        return;
    };
    let Ok(mut guard) = STATE.try_lock() else {
        return;
    };
    let (p, seen) = &mut *guard;
    let refused = refused_total.saturating_sub(*seen);
    *seen = refused_total;
    let target = vram_target(vram_budget);
    let card_over = vram_used > target;
    let pool_milli = if pool_budget == 0 { 0 } else { (u128::from(pool_used) * 1000 / u128::from(pool_budget)) as u64 };
    if let Some(next) = p.step(Sample { refused, pool_milli, card_over }) {
        LEVEL.store(next, Relaxed);
        tracing::info!(
            level = next,
            vram_mb = vram_used >> 20,
            target_mb = target >> 20,
            pool_mb = pool_used >> 20,
            pool_budget_mb = pool_budget >> 20,
            refused,
            card_over,
            "streaming pressure: far streamed textures thinned to level {next} of {MOST_PRESSURE} (0: full detail); near band-3 stays mip-0 through level 3"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn band_3_stays_mip0_at_every_level_and_level_0_is_zero() {
        for band in 0..=3 {
            assert_eq!(adaptive_drop(0, band), 0);
        }
        assert_eq!((adaptive_drop(1, 0), adaptive_drop(1, 1), adaptive_drop(1, 2), adaptive_drop(1, 3)), (1, 1, 0, 0));
        assert_eq!((adaptive_drop(2, 0), adaptive_drop(2, 1), adaptive_drop(2, 2), adaptive_drop(2, 3)), (1, 1, 1, 0));
        // Even out-of-range levels must NEVER drop near band 3.
        assert_eq!(adaptive_drop(3, 3), 0);
        assert_eq!(adaptive_drop(4, 3), 0);
        assert_eq!(adaptive_drop(99, 3), 0);
    }

    #[test]
    fn gate4_band3_near_textures_never_drop_under_any_pressure_or_refusal_storm() {
        let mut p = Pressure::NEW;
        // Simulate 2,000 frames of worst-case VRAM over target + 100,000 refusals/frame.
        for _ in 0..2_000 {
            p.step(Sample { refused: 100_000, pool_milli: 1_000, card_over: true });
            assert!(p.level <= MOST_PRESSURE, "pressure exceeded cap: {}", p.level);
            assert_eq!(adaptive_drop(p.level, 3), 0, "band 3 near textures MUST stay mip-0 forever");
        }
        assert_eq!(p.level, MOST_PRESSURE);
    }

    #[test]
    fn card_over_caps_at_level_2_and_recovers_when_calm() {
        let mut p = Pressure::NEW;
        let over = Sample { refused: 0, pool_milli: 700, card_over: true };
        for _ in 0..100 {
            p.step(over);
        }
        assert_eq!(p.level, CARD_OVER_MOST, "card_over alone must never blur near band-3");

        let calm = Sample { refused: 0, pool_milli: 700, card_over: false };
        for _ in 0..LOWER_FRAMES {
            p.step(calm);
        }
        assert_eq!(p.level, 1);
        for _ in 0..LOWER_FRAMES {
            p.step(calm);
        }
        assert_eq!(p.level, 0);
    }

    #[test]
    fn vram_target_matches_v614_pr5690_on_6gb() {
        // 5,152 MiB - 161 MiB = 4,991 MiB
        assert_eq!(vram_target(5_152 << 20), (5_152 << 20) - ((5_152 << 20) / 32));
        // Small card <= 4 GiB uses 160 MiB minimum margin.
        assert_eq!(vram_target(3_300 << 20), (3_300 - 160) << 20);
    }
}
