// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
//! Optional Adaptive FPS Boost (`LARP_DYNAMIC_GUARD`, default `off`).
//!
//! When enabled (`LARP_DYNAMIC_GUARD=1`), protects any GPU (4 GB, 6 GB, 8 GB+)
//! from heavy FPS dips in dense world areas by gently stepping down crowd
//! density, traffic density, and object detail distance when smoothed gameplay
//! frame time stays above the target floor (`LARP_GUARD_FLOOR_FPS`, default
//! `24`), then automatically restoring full visuals once frame rate recovers.
//!
//! - **Default (`off`)**: OFF on all GPUs (`0%` visual change, `0` writes).
//! - **Enabled (`1` / `on`)**: Active on all GPUs (4 GB, 6 GB, 8 GB+).
//! - **Legacy `auto`**: Activates only on <= 4 GiB GPUs if explicitly set.
//! - Composes multiplicatively with the user's F10 crowd/traffic/LOD settings
//!   and freezes cleanly during menus, maps, and loading screens.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const DEFAULT_FLOOR_FPS: u32 = 24;
const MIN_FLOOR_FPS: u32 = 15;
const MAX_FLOOR_FPS: u32 = 60;
/// Cooldown before tightening one tier under sustained heavy load.
const TIGHTEN_COOLDOWN: Duration = Duration::from_secs(3);
/// Longer cooldown before relaxing one tier to avoid visual pop-in oscillation.
const RELAX_COOLDOWN: Duration = Duration::from_secs(6);
/// Minimum safe world LOD scale (title divides by LOD scale; never write 0.0).
pub(crate) const MIN_SAFE_LOD_SCALE: f32 = 0.25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuardPolicy {
    Auto,
    Off,
    Force,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TierProfile {
    crowd: f32,
    traffic: f32,
    lod: f32,
}

const TIERS: [TierProfile; 4] = [
    TierProfile { crowd: 1.00, traffic: 1.00, lod: 1.00 }, // Tier 0: full visual
    TierProfile { crowd: 0.75, traffic: 0.80, lod: 0.85 }, // Tier 1: light trim
    TierProfile { crowd: 0.50, traffic: 0.60, lod: 0.70 }, // Tier 2: medium trim
    TierProfile { crowd: 0.30, traffic: 0.40, lod: 0.55 }, // Tier 3: heavy rescue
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
        GuardPolicy::Auto => {
            dedicated_bytes > 0 && dedicated_bytes < larp_gpu::cardmem::CARD_4GB_UNDER
        }
    }
}

fn policy() -> GuardPolicy {
    static POLICY: OnceLock<GuardPolicy> = OnceLock::new();
    *POLICY.get_or_init(|| {
        let val = std::env::var("LARP_DYNAMIC_GUARD").ok();
        parse_policy(val.as_deref())
    })
}

fn floor_ms() -> f64 {
    static FLOOR_MS: OnceLock<f64> = OnceLock::new();
    *FLOOR_MS.get_or_init(|| {
        let val = std::env::var("LARP_GUARD_FLOOR_FPS").ok();
        let fps = parse_floor_fps(val.as_deref());
        1000.0 / f64::from(fps)
    })
}

struct GuardController {
    tier: usize,
    last_change: Option<Instant>,
}

impl GuardController {
    const fn new() -> Self {
        Self {
            tier: 0,
            last_change: None,
        }
    }

    /// Evaluates one gameplay sample; returns `Some(new_tier)` only when the
    /// tier actually changes.
    fn update(&mut self, ema_ms: f64, floor_ms: f64, in_gameplay: bool, now: Instant) -> Option<usize> {
        if !in_gameplay || ema_ms <= 0.0 || floor_ms <= 0.0 {
            return None;
        }
        let high_threshold = floor_ms * 1.10;
        let low_threshold = floor_ms * 0.90;
        let elapsed = self
            .last_change
            .map_or(Duration::MAX, |t| now.saturating_duration_since(t));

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
static PENDING_LOD_RESTORE: AtomicBool = AtomicBool::new(false);

/// Result of one per-frame scene-guard evaluation for `settings::lod_scale_once`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FrameLodAction {
    /// Multiplicative LOD scale (`1.0` when inactive or at Tier 0).
    pub(crate) lod_mult: f32,
    /// True once when transitioning from Tier > 0 back to Tier 0 so the title's
    /// default `1.0` LOD scale is restored cleanly when the user has no F10 override.
    pub(crate) restore_default: bool,
}

/// Evaluates the 4 GB-only Dynamic Scene Guard once per frame.
/// On 6 GB and 8 GB+ GPUs in `Auto` mode, exits immediately with zero writes.
pub(crate) fn tick_frame() -> FrameLodAction {
    let pol = policy();
    let dedicated = larp_gpu::cardmem::dedicated_memory_bytes();
    if !should_activate(pol, dedicated) {
        return FrameLodAction {
            lod_mult: 1.0,
            restore_default: false,
        };
    }
    if !LOGGED_ACTIVATION.swap(true, Ordering::Relaxed) {
        tracing::info!(
            policy = ?pol,
            dedicated_mb = dedicated >> 20,
            floor_fps = (1000.0 / floor_ms()).round() as u32,
            "sceneguard: dynamic 4 GB scene guard active"
        );
    }
    let ema = larp_gpu::menucap::gameplay_ema_ms();
    let in_play = larp_gpu::menucap::in_gameplay();
    let mutex = CONTROLLER.get_or_init(|| Mutex::new(GuardController::new()));
    let mut ctrl = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let prev_tier = ctrl.tier;
    if let Some(new_tier) = ctrl.update(ema, floor_ms(), in_play, Instant::now()) {
        let p = ctrl.profile();
        crate::population::set_guard_multipliers(p.crowd, p.traffic);
        if prev_tier > 0 && new_tier == 0 {
            PENDING_LOD_RESTORE.store(true, Ordering::Relaxed);
        }
        tracing::info!(
            tier = new_tier,
            ema_ms = format_args!("{ema:.1}"),
            crowd = p.crowd,
            traffic = p.traffic,
            lod = p.lod,
            "sceneguard: adjusted scene tier"
        );
    }
    let profile = ctrl.profile();
    drop(ctrl);
    let restore = if profile.lod >= 1.0 {
        PENDING_LOD_RESTORE.swap(false, Ordering::Relaxed)
    } else {
        false
    };
    FrameLodAction {
        lod_mult: profile.lod,
        restore_default: restore,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_policy_activates_only_on_4gb_gpus() {
        let gb4 = 4u64 << 30;
        let gb6 = 6u64 << 30;
        let gb8 = 8u64 << 30;
        assert!(!should_activate(GuardPolicy::Auto, 0));
        assert!(should_activate(GuardPolicy::Auto, gb4));
        assert!(!should_activate(GuardPolicy::Auto, gb6));
        assert!(!should_activate(GuardPolicy::Auto, gb8));
        assert!(!should_activate(GuardPolicy::Off, gb4));
        assert!(should_activate(GuardPolicy::Force, gb6));
    }

    #[test]
    fn controller_respects_hysteresis_cooldown_and_gameplay_freeze() {
        let mut c = GuardController::new();
        let t0 = Instant::now();
        let floor = 1000.0 / 24.0; // 41.67 ms

        // Frozen when not in gameplay (menu/loading).
        assert_eq!(c.update(60.0, floor, false, t0), None);
        assert_eq!(c.tier, 0);

        // Sustained heavy load steps up immediately on first violation.
        assert_eq!(c.update(50.0, floor, true, t0), Some(1));
        // Within 3s cooldown: must NOT jump straight to tier 2.
        assert_eq!(c.update(55.0, floor, true, t0 + Duration::from_secs(2)), None);
        // After 3s cooldown: steps to tier 2.
        assert_eq!(c.update(55.0, floor, true, t0 + Duration::from_secs(3)), Some(2));

        // Inside deadband (floor * 0.90..=1.10): holds steady.
        assert_eq!(c.update(41.0, floor, true, t0 + Duration::from_secs(12)), None);
        assert_eq!(c.tier, 2);

        // Good FPS (< floor * 0.90) requires 6s relax cooldown.
        assert_eq!(c.update(30.0, floor, true, t0 + Duration::from_secs(8)), None);
        assert_eq!(c.update(30.0, floor, true, t0 + Duration::from_secs(9)), Some(1));
        assert_eq!(c.update(30.0, floor, true, t0 + Duration::from_secs(15)), Some(0));
        assert_eq!(c.profile().lod, 1.0);
        for tier in TIERS {
            assert!(tier.lod >= MIN_SAFE_LOD_SCALE);
        }
    }

    #[test]
    fn env_parsers_handle_defaults_and_bounds() {
        assert_eq!(parse_policy(None), GuardPolicy::Off);
        assert_eq!(parse_policy(Some("off")), GuardPolicy::Off);
        assert_eq!(parse_policy(Some("auto")), GuardPolicy::Auto);
        assert_eq!(parse_policy(Some("1")), GuardPolicy::Force);
        assert_eq!(parse_policy(Some("on")), GuardPolicy::Force);
        assert_eq!(parse_floor_fps(None), 24);
        assert_eq!(parse_floor_fps(Some("30")), 30);
        assert_eq!(parse_floor_fps(Some("5")), 15);
        assert_eq!(parse_floor_fps(Some("120")), 60);
    }
}
