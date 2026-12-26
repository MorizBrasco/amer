// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
//! High-resolution waitable timer helper (`LARP_HIGH_RES_TIMER`, default on).
//!
//! Uses Windows 10 1803+ / Windows 11 `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`
//! thread-local timers to sleep accurately down to a tight 400 us spin tail
//! instead of burning 1.5 ms in a busy loop to absorb coarse OS sleep jitter.
//! Automatically falls back to standard `std::thread::sleep` + 1.5 ms spin on
//! older environments or when disabled.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE, SetWaitableTimerEx,
    WaitForSingleObject,
};

const TIMER_ALL_ACCESS: u32 = 0x001F_0003;
/// Tight spin tail when high-resolution waitable timers are active (`400 us`).
pub(crate) const HIGH_RES_SPIN_MARGIN: Duration = Duration::from_micros(400);
/// Fallback spin tail when using standard OS `sleep()` (`1.5 ms`).
pub(crate) const LEGACY_SPIN_MARGIN: Duration = Duration::from_micros(1500);

struct WaitTimer(HANDLE);

impl WaitTimer {
    fn new() -> Option<Self> {
        // SAFETY: anonymous high-resolution waitable timer owned by this thread.
        let handle = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        if handle.is_null() {
            None
        } else {
            Some(Self(handle))
        }
    }

    fn wait(&self, dur: Duration) -> bool {
        // Relative wait in negative 100-nanosecond intervals.
        let ticks = (dur.as_nanos() / 100).min(i64::MAX as u128) as i64;
        if ticks <= 0 {
            return true;
        }
        let due = -ticks;
        // SAFETY: valid waitable timer handle and due-time pointer.
        unsafe {
            if SetWaitableTimerEx(
                self.0,
                &due,
                0,
                None,
                std::ptr::null(),
                std::ptr::null(),
                0,
            ) == 0
            {
                return false;
            }
            WaitForSingleObject(self.0, INFINITE) == 0
        }
    }
}

impl Drop for WaitTimer {
    fn drop(&mut self) {
        // SAFETY: handle owned exclusively by this thread-local timer.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

thread_local! {
    static LOCAL_TIMER: RefCell<Option<Option<WaitTimer>>> = const { RefCell::new(None) };
}

fn parse_enabled(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => false,
        _ => true,
    }
}

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("LARP_HIGH_RES_TIMER").ok();
        parse_enabled(val.as_deref())
    })
}

/// Computes `(sleep_duration, should_spin)` for a target wait and spin margin.
pub(crate) fn split_wait(wait: Duration, margin: Duration) -> (Duration, bool) {
    if wait.is_zero() {
        (Duration::ZERO, false)
    } else if wait > margin {
        (wait - margin, true)
    } else {
        (Duration::ZERO, true)
    }
}

fn sleep_with_local_timer(dur: Duration) -> bool {
    LOCAL_TIMER.with(|cell| {
        let mut slot = cell.borrow_mut();
        let timer = slot.get_or_insert_with(WaitTimer::new);
        timer.as_ref().is_some_and(|t| t.wait(dur))
    })
}

/// Waits cleanly until `deadline` using a high-resolution waitable timer plus a
/// short spin tail, with automatic fallback to `std::thread::sleep`.
pub(crate) fn sleep_until(deadline: Instant) {
    let now = Instant::now();
    if deadline <= now {
        return;
    }
    let remaining = deadline - now;
    if enabled() {
        let (sleep_for, spin) = split_wait(remaining, HIGH_RES_SPIN_MARGIN);
        if !spin {
            return;
        }
        if !sleep_for.is_zero() && !sleep_with_local_timer(sleep_for) {
            let (fallback_sleep, _) = split_wait(remaining, LEGACY_SPIN_MARGIN);
            if !fallback_sleep.is_zero() {
                std::thread::sleep(fallback_sleep);
            }
        }
    } else {
        let (sleep_for, spin) = split_wait(remaining, LEGACY_SPIN_MARGIN);
        if !spin {
            return;
        }
        if !sleep_for.is_zero() {
            std::thread::sleep(sleep_for);
        }
    }
    while Instant::now() < deadline {
        std::hint::spin_loop();
    }
}

/// Waits precisely for `wait` duration (zero overhead when `wait.is_zero()`).
pub(crate) fn sleep_precise(wait: Duration) {
    if wait.is_zero() {
        return;
    }
    sleep_until(Instant::now() + wait);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_plan_tightens_spin_tail_with_high_res_timer() {
        assert_eq!(split_wait(Duration::ZERO, HIGH_RES_SPIN_MARGIN), (Duration::ZERO, false));
        assert_eq!(
            split_wait(Duration::from_micros(300), HIGH_RES_SPIN_MARGIN),
            (Duration::ZERO, true)
        );
        assert_eq!(
            split_wait(Duration::from_micros(8_333), HIGH_RES_SPIN_MARGIN),
            (Duration::from_micros(8_333 - 400), true)
        );
        assert_eq!(
            split_wait(Duration::from_micros(8_333), LEGACY_SPIN_MARGIN),
            (Duration::from_micros(8_333 - 1500), true)
        );
    }

    #[test]
    fn env_toggle_parsing() {
        assert!(parse_enabled(None));
        assert!(parse_enabled(Some("1")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("off")));
    }

    #[test]
    fn sleep_precise_zero_is_instant() {
        let start = Instant::now();
        sleep_precise(Duration::ZERO);
        assert!(start.elapsed() < Duration::from_millis(5));
    }
}
