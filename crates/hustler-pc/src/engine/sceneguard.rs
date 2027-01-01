// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
//! Optional Adaptive FPS Boost (`LARP_DYNAMIC_GUARD`, default `off`),
//! ported 1:1 from AMER Classic (`larp-hle/src/sceneguard.rs`).
//!
//! When enabled (`LARP_DYNAMIC_GUARD=1`), gently scales crowd density, traffic
//! density, and world LOD distance during heavy dips below `LARP_GUARD_FLOOR_FPS`
//! (default `24` FPS), then restores full visuals once performance recovers.
//! Freezes cleanly during menus, maps, and loading screens.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const DEFAULT_FLOOR_FPS: u32 = 24;
const MIN_FLOOR_FPS: u32 = 15;
const MAX_FLOOR_FPS: u32 = 60;
const CARD_4GB_UNDER: u64 = 5u64 << 30;
const TIGHTEN_COOLDOWN: Duration = Duration::from_secs(3);
const RELAX_COOLDOWN: Duration = Duration::from_secs(6);

/// Minimum safe world LOD scale (never allow 0.0).
pub(crate) const MIN_SAFE_LOD_SCALE: f64 = 0.25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuardPolicy {
    Off,
    Auto,
    Force,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TierProfile {
    crowd: f32,
    traffic: f32,
    lod: f32,
}

const TIERS: [TierProfile; 4] = [
    TierProfile { crowd: 1.00, traffic: 1.00, lod: 1.00 },
    TierProfile { crowd: 0.75, traffic: 0.80, lod: 0.85 },
    TierProfile { crowd: 0.50, traffic: 0.60, lod: 0.70 },
    TierProfile { crowd: 0.30, traffic: 0.40, lod: 0.55 },
];

fn parse_policy(value: Option<&str>) -> GuardPolicy {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes" | "force") => GuardPolicy::Force,
        Some("auto") => GuardPolicy::Auto,
        _ => GuardPolicy::Off,
    }
}

fn parse_floor_fps(value: Option<&str>) -> u32 {
    match value.and_then(|v| v.trim().parse::<u32>().ok()) {
        Some(n) if n > 0 => n.clamp(MIN_FLOOR_FPS, MAX_FLOOR_FPS),
        _ => DEFAULT_FLOOR_FPS,
    }
}

fn should_activate(policy: GuardPolicy, dedicated_bytes: u64) -> bool {
    match policy {
        GuardPolicy::Off => false,
        GuardPolicy::Force => true,
        GuardPolicy::Auto => dedicated_bytes > 0 && dedicated_bytes < CARD_4GB_UNDER,
    }
}

fn policy() -> GuardPolicy {
    static POLICY: OnceLock<GuardPolicy> = OnceLock::new();
    *POLICY.get_or_init(|| parse_policy(std::env::var("LARP_DYNAMIC_GUARD").ok().as_deref()))
}

fn floor_ms() -> f64 {
    static FLOOR_MS: OnceLock<f64> = OnceLock::new();
    *FLOOR_MS.get_or_init(|| 1000.0 / f64::from(parse_floor_fps(std::env::var("LARP_GUARD_FLOOR_FPS").ok().as_deref())))
}

/// Never set a tighter frame-time floor than the player's own `frame_rate` cap
/// (e.g. `frame_rate = 20` -> 50 ms must not trigger false LOD drops below 24 FPS).
fn effective_floor_ms(base_floor_ms: f64, user_fps_cap: Option<u32>) -> f64 {
    match user_fps_cap.filter(|&cap| cap > 0) {
        Some(cap) => base_floor_ms.max(1000.0 / f64::from(cap)),
        None => base_floor_ms,
    }
}

struct GuardController {
    tier: usize,
    last_change: Option<Instant>,
}

impl GuardController {
    const fn new() -> Self {
        Self { tier: 0, last_change: None }
    }

    fn update(&mut self, ema_ms: f64, floor_ms: f64, in_gameplay: bool, now: Instant) -> Option<usize> {
        if !in_gameplay || ema_ms <= 0.0 || floor_ms <= 0.0 {
            return None;
        }
        let high_threshold = floor_ms * 1.10;
        let low_threshold = floor_ms * 0.90;
        let elapsed = self.last_change.map_or(Duration::MAX, |t| now.saturating_duration_since(t));

        if ema_ms > high_threshold && self.tier + 1 < TIERS.len() && elapsed >= TIGHTEN_COOLDOWN {
            self.tier += 1;
            self.last_change = Some(now);
            return Some(self.tier);
        }
        if ema_ms < low_threshold && self.tier > 0 && elapsed >= RELAX_COOLDOWN {
            self.tier -= 1;
            self.last_change = Some(now);
            return Some(self.tier);
        }
        None
    }

    fn profile(&self) -> TierProfile {
        TIERS[self.tier]
    }
}

static CONTROLLER: OnceLock<Mutex<GuardController>> = OnceLock::new();
static LOGGED_ACTIVATION: AtomicBool = AtomicBool::new(false);
static LOD_MULT_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

/// Current multiplicative world LOD factor (`1.0` when inactive or at Tier 0).
pub(crate) fn lod_multiplier() -> f64 {
    f64::from(f32::from_bits(LOD_MULT_BITS.load(Ordering::Acquire)))
}

/// Evaluates one frame; returns `true` only when the active scene guard tier changed
/// (so `settings::asked` can push the updated `lod_scale`). Fast-exits in 1 check when off.
pub(crate) fn tick_frame() -> bool {
    let pol = policy();
    if pol == GuardPolicy::Off {
        return false;
    }
    let dedicated = crate::render::card::dedicated_memory();
    if !should_activate(pol, dedicated) {
        return false;
    }
    if !LOGGED_ACTIVATION.swap(true, Ordering::Relaxed) {
        tracing::info!(
            policy = ?pol,
            dedicated_mb = dedicated >> 20,
            floor_fps = (1000.0 / floor_ms()).round() as u32,
            "sceneguard: dynamic FPS boost guard active (LARP_DYNAMIC_GUARD)"
        );
    }
    let ema = crate::render::frames::frame_ms();
    let in_play = crate::render::frames::in_gameplay();
    let floor = effective_floor_ms(floor_ms(), crate::render::frames::most());
    let mutex = CONTROLLER.get_or_init(|| Mutex::new(GuardController::new()));
    let mut ctrl = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let Some(new_tier) = ctrl.update(ema, floor, in_play, Instant::now()) else {
        return false;
    };
    let p = ctrl.profile();
    drop(ctrl);
    LOD_MULT_BITS.store(p.lod.to_bits(), Ordering::Release);
    super::crowds::set_guard_multipliers(p.crowd, p.traffic);
    tracing::info!(
        tier = new_tier,
        ema_ms = format_args!("{ema:.1}"),
        crowd = p.crowd,
        traffic = p.traffic,
        lod = p.lod,
        "sceneguard: adjusted scene tier"
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_and_vram_gating() {
        assert_eq!(parse_policy(None), GuardPolicy::Off);
        assert_eq!(parse_policy(Some("0")), GuardPolicy::Off);
        assert_eq!(parse_policy(Some("1")), GuardPolicy::Force);
        assert_eq!(parse_policy(Some("auto")), GuardPolicy::Auto);
        assert!(!should_activate(GuardPolicy::Off, 4 << 30));
        assert!(should_activate(GuardPolicy::Force, 6 << 30));
        assert!(should_activate(GuardPolicy::Auto, 4 << 30));
        assert!(!should_activate(GuardPolicy::Auto, 6 << 30));
    }

    #[test]
    fn controller_hysteresis_and_cooldowns() {
        let mut c = GuardController::new();
        let t0 = Instant::now();
        let floor = 1000.0 / 24.0;
        assert_eq!(c.update(60.0, floor, false, t0), None);
        assert_eq!(c.update(50.0, floor, true, t0), Some(1));
        assert_eq!(c.update(55.0, floor, true, t0 + Duration::from_secs(2)), None);
        assert_eq!(c.update(55.0, floor, true, t0 + Duration::from_secs(3)), Some(2));
        assert_eq!(c.update(41.0, floor, true, t0 + Duration::from_secs(12)), None);
        assert_eq!(c.update(30.0, floor, true, t0 + Duration::from_secs(8)), None);
        assert_eq!(c.update(30.0, floor, true, t0 + Duration::from_secs(9)), Some(1));
        assert_eq!(c.update(30.0, floor, true, t0 + Duration::from_secs(15)), Some(0));
        assert!((f64::from(c.profile().lod) - 1.0).abs() < 1e-6);
        for t in TIERS {
            assert!(f64::from(t.lod) >= MIN_SAFE_LOD_SCALE);
        }
    }

    #[test]
    fn effective_floor_respects_lower_user_fps_cap() {
        let base = 1000.0 / 24.0;
        assert!((effective_floor_ms(base, None) - base).abs() < 1e-6);
        assert!((effective_floor_ms(base, Some(0)) - base).abs() < 1e-6);
        assert!((effective_floor_ms(base, Some(60)) - base).abs() < 1e-6);
        assert!((effective_floor_ms(base, Some(20)) - 50.0).abs() < 1e-6);
        let mut c = GuardController::new();
        let t0 = Instant::now();
        // Steady 20 FPS cap (50 ms) must not tighten when user capped at 20 FPS.
        assert_eq!(c.update(50.0, effective_floor_ms(base, Some(20)), true, t0), None);
        // Real drop below 18 FPS (>55 ms) still tightens.
        assert_eq!(c.update(60.0, effective_floor_ms(base, Some(20)), true, t0), Some(1));
    }
}
