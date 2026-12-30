// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
//! Adaptive Menu / Loading / Map 60 FPS cap (`LARP_MENU_FPS_CAP`, default `60`).
//!
//! Prevents uncapped 220+ FPS GPU power/thermal spikes on static menus, loading screens,
//! and world map without touching active 3D gameplay. Requires `ENTER_HYSTERESIS`
//! consecutive low-draw frames to engage and exits with 0-frame lag on the very first
//! 3D gameplay frame (`delta_draws >= MENU_DRAW_THRESHOLD`).

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const DEFAULT_MENU_FPS_CAP: u32 = 60;
const MIN_MENU_FPS_CAP: u32 = 15;
const MAX_MENU_FPS_CAP: u32 = 240;
/// Frames with fewer than 150 3D draws are UI/menu/map/loading screens
/// (active 3D gameplay submits 1,500–10,000+ draws).
const MENU_DRAW_THRESHOLD: u64 = 150;
/// Consecutive low-draw frames required before capping engages.
const ENTER_HYSTERESIS: u32 = 10;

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
                "menucap: adaptive menu/loading FPS cap enabled"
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
    fn observe(&mut self, total_draws: u64) -> bool {
        let delta = total_draws.saturating_sub(self.prev_draws);
        self.prev_draws = total_draws;
        if delta < MENU_DRAW_THRESHOLD {
            self.low_streak = self.low_streak.saturating_add(1);
            if self.low_streak >= ENTER_HYSTERESIS {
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

/// Called after `Screen::show()` releases its state lock.
/// Sleeps via `super::pace::sleep` ONLY when menu/loading state is active AND the frame
/// finished faster than the menu cap interval.
pub(super) fn after_present(total_draws: u64) {
    let Some(interval) = target_interval() else { return };
    let now = Instant::now();
    let wait = {
        let mutex = STATE.get_or_init(|| Mutex::new(MenuDetector::default()));
        let mut st = mutex.lock().unwrap_or_else(|e| e.into_inner());
        let prev = st.last_present;
        let cap_now = st.observe(total_draws);
        if cap_now
            && let Some(p) = prev
            && let Some(rem) = interval.checked_sub(now.saturating_duration_since(p))
            && !rem.is_zero()
        {
            st.last_present = Some(now + rem);
            Some(rem)
        } else {
            st.last_present = Some(now);
            None
        }
    };
    if let Some(wait) = wait {
        super::pace::sleep(wait);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_menu_cap_env() {
        assert_eq!(parse_cap(None), Some(Duration::from_nanos(1_000_000_000 / 60)));
        assert_eq!(parse_cap(Some("off")), None);
        assert_eq!(parse_cap(Some("0")), None);
        assert_eq!(parse_cap(Some("30")), Some(Duration::from_nanos(1_000_000_000 / 30)));
        assert_eq!(parse_cap(Some("999")), Some(Duration::from_nanos(1_000_000_000 / MAX_MENU_FPS_CAP as u64)));
    }

    #[test]
    fn hysteresis_engages_and_exits_with_zero_lag() {
        let mut d = MenuDetector::default();
        let mut total = 0u64;
        for _ in 0..(ENTER_HYSTERESIS - 1) {
            total += 10;
            assert!(!d.observe(total), "must not engage before hysteresis");
        }
        total += 10;
        assert!(d.observe(total), "engages on hysteresis frame");
        // Very first gameplay frame (delta >= 150) exits immediately.
        total += 2_000;
        assert!(!d.observe(total), "must exit on very first gameplay frame");
        assert_eq!(d.low_streak, 0);
    }
}
