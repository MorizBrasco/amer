// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Darner / Suspect Native contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Residency-priority hint for committed textures that the engine no longer writes.
//!
//! When VRAM is full, WDDM evicts lower-priority allocations first; by default render targets
//! carry higher priority than streamed file textures, so long-unused committed targets (maps,
//! photos, scopes, duplicate startup frame sets) stay in VRAM while active world textures get
//! evicted. Demoting provably stale committed targets to `D3D12_RESIDENCY_PRIORITY_MINIMUM`
//! (without ever calling `Evict()` or replacing handles, and never touching `SharedPool` heaps)
//! lets WDDM keep world textures resident with zero risk of `0x887A0006` or view invalidation.
//! When a demoted texture is touched again, its priority is restored to `HIGH`.
//! Set `LARP_STALE_PRIORITY=0` or `off` to disable.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// Frames with no write before an overwritten address range counts as stale (~2 min at 30 FPS).
pub(super) const OLD: u32 = 3600;
/// Frames with no write before a duplicate frame-sized target counts as stale (~40 s at 30 FPS).
pub(super) const OLD_PICTURE: u32 = 1200;
/// Scan cadence in frames.
const EVERY: u32 = 600;
/// Recently active window used to identify the active frame-sized target cluster.
const LATELY: u32 = 600;
const PICTURES: usize = 8;
const WIDE: u64 = 640;

static NOW: AtomicU32 = AtomicU32::new(0);

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("LARP_STALE_PRIORITY")
                .ok()
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("0" | "off" | "false" | "no")
        )
    })
}

/// Advances the frame counter and returns `Some(now)` on scan ticks (`EVERY` frames).
pub(super) fn frame() -> Option<u32> {
    let now = NOW.fetch_add(1, Relaxed) + 1;
    (enabled() && now.is_multiple_of(EVERY)).then_some(now)
}

fn rounded(size: [u64; 2]) -> [u64; 2] {
    size.map(|n| n.next_multiple_of(32))
}

/// Lock-free last-used frame and minimum-priority flag stored per `Tex`.
pub(super) struct Used {
    last: AtomicU32,
    least: AtomicBool,
}

impl Used {
    pub(super) fn now() -> Self {
        Self {
            last: AtomicU32::new(NOW.load(Relaxed)),
            least: AtomicBool::new(false),
        }
    }

    /// Marks the texture active in the current frame. Returns `true` if it had been demoted to
    /// `MINIMUM` and now needs `HIGH` residency priority restored.
    #[inline]
    pub(super) fn again(&self) -> bool {
        let now = NOW.load(Relaxed);
        if self.last.load(Relaxed) != now {
            self.last.store(now, Relaxed);
        }
        self.least.load(Relaxed) && self.least.swap(false, Relaxed)
    }

    pub(super) fn last(&self) -> u32 {
        self.last.load(Relaxed)
    }

    pub(super) fn is_least(&self) -> bool {
        self.least.load(Relaxed)
    }

    /// Marks the texture as demoted to `MINIMUM`. Returns `true` on the first transition.
    pub(super) fn goes_first(&self) -> bool {
        !self.least.swap(true, Relaxed)
    }
}

pub(super) fn is_old(last: u32, now: u32) -> bool {
    now.saturating_sub(last) >= OLD
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Lies {
    pub(super) at: u64,
    pub(super) bytes: u64,
    pub(super) size: [u64; 2],
    pub(super) last: u32,
}

/// Identifies committed targets that are provably no longer part of active rendering:
/// - Unused for `OLD` frames AND another texture was written later in the same guest address range.
/// - Unused for `OLD_PICTURE` frames AND matches the active frame-sized render-target cluster.
pub(super) fn over_with(all: &[Lies], now: u32) -> Vec<bool> {
    let mut sizes: Vec<([u64; 2], usize)> = Vec::new();
    for l in all
        .iter()
        .filter(|l| l.size[0] >= WIDE && l.size[0] != l.size[1] && now.saturating_sub(l.last) < LATELY)
    {
        match sizes.iter_mut().find(|(size, _)| *size == rounded(l.size)) {
            Some((_, n)) => *n += 1,
            None => sizes.push((rounded(l.size), 1)),
        }
    }
    let picture = |l: &Lies| {
        l.size[0] != l.size[1] && sizes.iter().any(|&(size, n)| size == rounded(l.size) && n >= PICTURES)
    };
    let over = |l: &Lies| {
        l.at != 0
            && all.iter().any(|o| {
                o.last > l.last
                    && o.at != 0
                    && o.at < l.at.saturating_add(l.bytes)
                    && l.at < o.at.saturating_add(o.bytes)
            })
    };
    all.iter()
        .map(|l| (now.saturating_sub(l.last) >= OLD_PICTURE && picture(l)) || (is_old(l.last, now) && over(l)))
        .collect()
}

/// Sets WDDM residency priority (`MINIMUM` when `least`, `HIGH` when restored) on committed resources.
pub(super) fn count(these: &[&ID3D12Resource], least: bool) {
    let Some(one) = these.first() else { return };
    let how = vec![
        if least {
            D3D12_RESIDENCY_PRIORITY_MINIMUM
        } else {
            D3D12_RESIDENCY_PRIORITY_HIGH
        };
        these.len()
    ];
    let all: Vec<Option<ID3D12Pageable>> = these.iter().map(|r| r.cast().ok()).collect();
    let mut device: Option<ID3D12Device1> = None;
    // SAFETY: live committed resources; both slices stay valid across the synchronous call.
    unsafe {
        if one.GetDevice(&mut device).is_ok()
            && let Some(device) = device
        {
            let _ = device.SetResidencyPriority(all.len() as u32, all.as_ptr(), how.as_ptr());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW_IS: u32 = 10 * OLD;

    fn lies(at: u64, size: [u64; 2], ago: u32) -> Lies {
        Lies {
            at,
            bytes: size[0] * size[1] * 4,
            size,
            last: NOW_IS - ago,
        }
    }

    #[test]
    fn what_another_was_written_over_is_over_with() {
        let map = [1024, 1024];
        let all = [
            lies(0x1000, map, OLD),
            lies(0x1000, map, 10),
            lies(0x5000_0000, map, OLD),
            lies(0x2000_0000, [1920, 1080], OLD_PICTURE),
            lies(0x2100_0000, [1920, 1080], 1),
            lies(0x2200_0000, [1920, 1080], 1),
            lies(0x2300_0000, [1920, 1080], 1),
            lies(0x2400_0000, [1920, 1080], 1),
            lies(0x2500_0000, [1920, 1080], 1),
            lies(0x2600_0000, [1920, 1080], 1),
            lies(0x2700_0000, [1920, 1080], 1),
            lies(0x2800_0000, [1920, 1080], 1),
        ];
        let got = over_with(&all, NOW_IS);
        assert!(got[0], "old overwritten target must be marked stale");
        assert!(!got[1], "recently written target must stay active");
        assert!(!got[2], "old non-overwritten square shadow/world map must stay active");
        assert!(got[3], "old duplicate frame-sized target must be marked stale");
        assert!(got[4..].iter().all(|&b| !b), "active frame targets must stay active");
    }

    #[test]
    fn used_flag_transitions_cleanly_once() {
        let used = Used::now();
        assert!(!used.again() && !used.is_least());
        assert!(used.goes_first() && !used.goes_first() && used.is_least());
        assert!(used.again() && !used.again() && !used.is_least());
    }
}
