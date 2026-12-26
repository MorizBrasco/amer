// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
//! Adaptive World Map / Menu 60 FPS cap (`LARP_MENU_FPS_CAP`, default `60`).
//!
//! Prevents uncapped GPU power/thermal spikes on static pause menus, world
//! maps, and loading screens without touching active 3D gameplay. Requires
//! `ENTER_HYSTERESIS` consecutive low-draw frames to engage and releases on the
//! very first gameplay frame (`0`-frame exit lag).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const DEFAULT_MENU_FPS_CAP: u32 = 60;
const MIN_MENU_FPS_CAP: u32 = 15;
const MAX_MENU_FPS_CAP: u32 = 240;
/// Frames with fewer than 150 3D draws are UI/menu/map/loading screens
/// (active 3D world frames typically submit 1,000–4,000+ draws).
const MENU_DRAW_THRESHOLD: u64 = 150;
/// Consecutive low-draw frames required before capping engages.
const ENTER_HYSTERESIS: u32 = 10;
/// Valid active-gameplay frame interval bounds for EMA smoothing (`4 ms..=250 ms`),
/// ignoring alt-tab stalls and loading pauses.
const MIN_EMA_US: u64 = 4_000;
const MAX_EMA_US: u64 = 250_000;

static GAMEPLAY_EMA_US: AtomicU64 = AtomicU64::new(0);
static IN_GAMEPLAY: AtomicBool = AtomicBool::new(false);

/// Smoothed active 3D gameplay frame time in milliseconds (`0.0` before gameplay).
pub fn gameplay_ema_ms() -> f64 {
    GAMEPLAY_EMA_US.load(Ordering::Relaxed) as f64 / 1000.0
}

/// Whether the title is currently rendering active 3D gameplay (not menu/map/loading).
pub fn in_gameplay() -> bool {
    IN_GAMEPLAY.load(Ordering::Relaxed)
}

fn parse_cap(value: Option<&str>) -> Option<Duration> {
    let fps = match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("auto") => DEFAULT_MENU_FPS_CAP,
        Some("0" | "off" | "false" | "no") => return None,
        Some(raw) => match raw.parse::<u32>() {
            Ok(0) => return None,
            Ok(n) => n.clamp(MIN_MENU_FPS_CAP, MAX_MENU_FPS_CAP),
            Err(_) => DEFAULT_MENU_FPS_CAP,
        },
    };
    Some(Duration::from_nanos(1_000_000_000 / u64::from(fps)))
}

fn target_interval() -> Option<Duration> {
    static INTERVAL: OnceLock<Option<Duration>> = OnceLock::new();
    *INTERVAL.get_or_init(|| {
        let val = std::env::var("LARP_MENU_FPS_CAP").ok();
        let interval = parse_cap(val.as_deref());
        if let Some(iv) = interval {
            tracing::info!(
                cap_fps = (1_000_000_000u64 / iv.as_nanos().max(1) as u64),
                "menucap: adaptive menu/map FPS cap enabled"
            );
        }
        interval
    })
}

#[derive(Default)]
struct MenuDetector {
    prev_draws: u64,
    low_streak: u32,
    active: bool,
    last_present: Option<Instant>,
}

impl MenuDetector {
    /// Updates detector state with the latest cumulative `total_draws` and
    /// pipeline `holding_input` flag; returns `true` if this frame should be
    /// capped to the menu interval.
    fn observe(&mut self, total_draws: u64, holding_input: bool) -> bool {
        let delta = total_draws.saturating_sub(self.prev_draws);
        self.prev_draws = total_draws;
        if holding_input || delta < MENU_DRAW_THRESHOLD {
            self.low_streak = self.low_streak.saturating_add(1);
            if holding_input || self.low_streak >= ENTER_HYSTERESIS {
                self.active = true;
            }
        } else {
            // Immediate 0-frame exit on the first real 3D gameplay frame.
            self.low_streak = 0;
            self.active = false;
        }
        self.active
    }
}

static STATE: OnceLock<Mutex<MenuDetector>> = OnceLock::new();

/// Called after a title `Present` (with no presenter mutex held).
/// Updates active-gameplay EMA telemetry and sleeps using `crate::hiwait` only
/// when a static menu/map/loading state is active AND the frame completed faster
/// than the menu cap interval.
pub(crate) fn after_present() {
    let interval = target_interval();
    let total_draws = crate::draw::drawn();
    let holding = crate::pipeline::holding_input();
    let now = Instant::now();
    let deadline = {
        let mutex = STATE.get_or_init(|| Mutex::new(MenuDetector::default()));
        let mut st = mutex.lock().unwrap_or_else(|e| e.into_inner());
        let prev = st.last_present;
        let cap_now = st.observe(total_draws, holding);
        let active_3d = !cap_now && !holding;
        IN_GAMEPLAY.store(active_3d, Ordering::Relaxed);
        if active_3d && let Some(p) = prev {
            let dt_us = now.saturating_duration_since(p).as_micros() as u64;
            if (MIN_EMA_US..=MAX_EMA_US).contains(&dt_us) {
                let cur = GAMEPLAY_EMA_US.load(Ordering::Relaxed);
                let next_ema = if cur == 0 {
                    dt_us
                } else {
                    // EMA with alpha = 1/16 (0.0625): smooth without lagging real scene shifts.
                    (cur * 15 + dt_us) / 16
                };
                GAMEPLAY_EMA_US.store(next_ema, Ordering::Relaxed);
            }
        }
        let next = if cap_now
            && let Some(iv) = interval
        {
            prev.and_then(|p| {
                let target = p + iv;
                (target > now).then_some(target)
            })
        } else {
            None
        };
        st.last_present = Some(next.unwrap_or(now));
        next
    };
    if let Some(at) = deadline {
        crate::hiwait::sleep_until(at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_detector_requires_hysteresis_and_exits_immediately() {
        let mut d = MenuDetector::default();
        // 9 low-draw frames do not trigger yet.
        let mut draws = 0u64;
        for _ in 0..9 {
            draws += 50;
            assert!(!d.observe(draws, false));
        }
        // 10th consecutive low-draw frame engages menu cap.
        draws += 50;
        assert!(d.observe(draws, false));
        // 1 gameplay frame (>= 150 draws) disengages immediately (0-frame lag).
        draws += 1200;
        assert!(!d.observe(draws, false));
        // Holding input (pipeline compile) engages immediately.
        draws += 10;
        assert!(d.observe(draws, true));
    }

    #[test]
    fn menu_cap_env_parsing() {
        assert_eq!(parse_cap(None), Some(Duration::from_nanos(1_000_000_000 / 60)));
        assert_eq!(parse_cap(Some("30")), Some(Duration::from_nanos(1_000_000_000 / 30)));
        assert_eq!(parse_cap(Some("0")), None);
        assert_eq!(parse_cap(Some("off")), None);
        // Clamps extreme values safely.
        assert_eq!(parse_cap(Some("5")), Some(Duration::from_nanos(1_000_000_000 / 15)));
        assert_eq!(parse_cap(Some("999")), Some(Duration::from_nanos(1_000_000_000 / 240)));
    }
}
