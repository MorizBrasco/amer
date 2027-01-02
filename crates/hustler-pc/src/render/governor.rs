// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) MochaMishu / LarpSandwich Native & Tequila contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! WDDM D3DKMT VRAM residency governor.
//!
//! Samples real WDDM local-resident vs demoted bytes at most once every 50 ms at frame end,
//! calibrated across 4–6 GB, 8 GB, 12 GB, and 16 GB+ GPUs so tight 6 GB cards (e.g. 5,152 MiB
//! WDDM budget running cleanly at 4.7–4.95 GiB with 0 demoted) never false-trigger while
//! responding immediately once real WDDM demotion (>= 8 MiB / >= 32 MiB) or tight headroom begins.
//! Set `LARP_MEMORY_GOVERNOR=0` or `off` to disable.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::residency::{self, Local};

const MIB: u64 = 1 << 20;
const EVERY: Duration = Duration::from_millis(50);
const RETRY: Duration = Duration::from_secs(30);
const CALM: Duration = Duration::from_millis(750);
const FRESH: Duration = Duration::from_millis(500);
/// Minimum real WDDM/PDH demotion before narrowing the effective local VRAM ceiling.
/// Keeps healthy 4 GB / 6 GB / 8 GB+ GPUs (`demoted == 0`) 100% untouched.
const DEMOTE_ENGAGE: u64 = 32 * MIB;
/// Floor for the effective ceiling so startup/menu snapshots (e.g. `615..1,232 MiB` used with
/// transient OS demotion) never false-trigger emergency eviction.
const MIN_EFFECTIVE_ROOM: u64 = 1_536 * MIB;

#[derive(Clone, Copy, Debug)]
struct Profile {
    /// Target reserve below ceiling before entering `tight` pressure.
    reserve: u64,
    /// Extra headroom above `reserve` required for `CALM` before leaving `tight`.
    calm_extra: u64,
    /// Free headroom below which `urgent` engages (also triggers at `demoted >= 32 MiB`).
    urgent_enter: u64,
    /// Free headroom required to leave `urgent` (when `demoted < 32 MiB`).
    urgent_leave: u64,
}

/// Calibrated per dedicated VRAM tier so 4–6 GB cards do not false-trigger at 4.8–4.9 GiB
/// while 8–16+ GB cards still reserve burst headroom for rapid scene transitions.
fn profile_for(dedicated: u64) -> Profile {
    match dedicated >> 30 {
        0..=6 => Profile {
            reserve: 256 * MIB,
            calm_extra: 128 * MIB,
            urgent_enter: 128 * MIB,
            urgent_leave: 256 * MIB,
        },
        7..=9 => Profile {
            reserve: 512 * MIB,
            calm_extra: 192 * MIB,
            urgent_enter: 256 * MIB,
            urgent_leave: 512 * MIB,
        },
        10..=13 => Profile {
            reserve: 1024 * MIB,
            calm_extra: 256 * MIB,
            urgent_enter: 400 * MIB,
            urgent_leave: 750 * MIB,
        },
        _ => Profile {
            reserve: 960 * MIB,
            calm_extra: 256 * MIB,
            urgent_enter: 400 * MIB,
            urgent_leave: 750 * MIB,
        },
    }
}

fn enabled_from(setting: Option<&str>) -> bool {
    !matches!(
        setting.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

#[derive(Clone, Copy, Debug)]
struct Look {
    local: Local,
    ceiling: u64,
    profile: Profile,
    free: u64,
}

impl Look {
    fn of(dedicated: u64, [used, budget]: [u64; 2], local: Local) -> Option<Self> {
        if budget == 0 || local.all > dedicated {
            return None;
        }
        let others = local.all.checked_sub(local.resident())?;
        // Leave a 5% WDDM fragmentation allowance on physical adapter local memory.
        let fits = dedicated / 20 * 19;
        let ceiling = budget.min(fits.saturating_sub(others));
        let free = ceiling.saturating_sub(local.requested.max(used));
        Some(Self {
            local,
            ceiling,
            profile: profile_for(dedicated),
            free,
        })
    }

    fn target(self) -> u64 {
        self.ceiling.saturating_sub(self.profile.reserve)
    }
}

#[derive(Default)]
struct Rule {
    tight: bool,
    urgent: bool,
    calm: Option<Instant>,
}

impl Rule {
    fn step(&mut self, now: Instant, look: Look) {
        let p = look.profile;
        if look.free < p.reserve || look.local.demoted >= 8 * MIB {
            self.tight = true;
            self.calm = None;
        } else if look.free < p.reserve + p.calm_extra {
            self.calm = None;
        } else if self.tight && now.saturating_duration_since(*self.calm.get_or_insert(now)) >= CALM {
            self.tight = false;
            self.calm = None;
        }
        let least = if self.urgent { p.urgent_leave } else { p.urgent_enter };
        self.urgent = look.local.demoted >= 32 * MIB || look.free < least;
    }
}

#[derive(Default)]
struct Watch {
    next: Option<Instant>,
    last: Option<(Instant, Local)>,
    rule: Rule,
    look: Option<Look>,
}

impl Watch {
    fn start(setting: Option<&str>, supported: impl FnOnce() -> bool) -> Option<Mutex<Self>> {
        (enabled_from(setting) && supported()).then(Mutex::default)
    }

    fn update(
        &mut self,
        now: Instant,
        dedicated: u64,
        memory: Option<[u64; 2]>,
        read: impl FnOnce() -> Result<Option<Local>, i32>,
    ) {
        if memory.is_some_and(|[_, room]| room != 0) && self.next.is_none_or(|at| now >= at) {
            if self.last.is_some_and(|(at, _)| now.saturating_duration_since(at) > FRESH) {
                self.rule.calm = None;
            }
            self.next = Some(now + EVERY);
            self.last = match read() {
                Ok(local) => local.map(|s| (now, s)),
                Err(status) => {
                    static SAID: std::sync::Once = std::sync::Once::new();
                    SAID.call_once(|| {
                        tracing::info!(
                            "PC renderer: WDDM residency unavailable ({status:#x}), using DXGI pressure"
                        )
                    });
                    self.next = Some(now + RETRY);
                    None
                }
            };
        }
        self.look = memory
            .zip(self.last)
            .and_then(|(m, (_, local))| Look::of(dedicated, m, local));
        if let Some(look) = self.look {
            self.rule.step(now, look);
        } else {
            self.rule = Rule::default();
        }
    }
}

static WATCH: OnceLock<Option<Mutex<Watch>>> = OnceLock::new();
static TARGET: AtomicU64 = AtomicU64::new(u64::MAX);
static TIGHT: AtomicBool = AtomicBool::new(false);
static URGENT: AtomicBool = AtomicBool::new(false);
static DEMOTED: AtomicU64 = AtomicU64::new(0);

/// Polled once per frame at frame end (never from worker threads).
pub(super) fn frame(now: Instant, memory: Option<[u64; 2]>) {
    let Some(card) = super::card::get() else { return };
    let Some(watch) = WATCH.get_or_init(|| {
        Watch::start(
            std::env::var("LARP_MEMORY_GOVERNOR").ok().as_deref(),
            || {
                card.memory != 0
                    && !super::card::is_uma()
                    // SAFETY: plain query on live device; counters cover single-node adapters.
                    && unsafe { card.device.GetNodeCount() } == 1
            },
        )
    }) else {
        return;
    };
    let Ok(mut watch) = watch.try_lock() else {
        return;
    };
    watch.update(now, card.memory, memory, || residency::read(&card.device));
    TARGET.store(watch.look.map_or(u64::MAX, Look::target), Relaxed);
    TIGHT.store(watch.rule.tight, Relaxed);
    URGENT.store(watch.rule.urgent, Relaxed);
    DEMOTED.store(watch.look.map_or(0, |l| l.local.demoted), Relaxed);
}

#[allow(dead_code)]
pub(in crate::render) fn target() -> u64 {
    TARGET.load(Relaxed)
}

#[allow(dead_code)]
pub(in crate::render) fn tight() -> bool {
    TIGHT.load(Relaxed)
}

pub(super) fn urgent() -> bool {
    URGENT.load(Relaxed)
}

/// Real local VRAM bytes currently demoted to system RAM by Windows:
/// prefers WDDM 3.1 (`D3DKMTQueryStatistics`, 50 ms on Win11) and falls back to
/// PDH GPU Process Memory (`strayed::bytes`, works on Win10 `19045` where WDDM 3.1 is unavailable).
pub(crate) fn demoted_bytes() -> u64 {
    DEMOTED.load(Relaxed).max(super::strayed::bytes())
}

fn effective_memory_with([used, room]: [u64; 2], demoted: u64) -> [u64; 2] {
    if room == 0 || demoted < DEMOTE_ENGAGE {
        return [used, room];
    }
    let resident_room = used.saturating_sub(demoted).max(MIN_EFFECTIVE_ROOM);
    [used, room.min(resident_room)]
}

/// Adjusts DXGI `[used, room]` only when Windows is actively demoting `>= 32 MiB` of our local VRAM.
/// Returns `[used, room]` unchanged whenever `demoted < 32 MiB` (0% side effect on healthy cards).
pub(crate) fn effective_memory(memory: [u64; 2]) -> [u64; 2] {
    effective_memory_with(memory, demoted_bytes())
}

/// Appends fresh WDDM residency telemetry to the periodic frame memory log without extra syscalls.
pub(super) fn line() -> Option<String> {
    let (look, tight, urgent) = {
        let watch = WATCH.get()?.as_ref()?.try_lock().ok()?;
        if watch.last?.0.elapsed() > FRESH {
            return None;
        }
        (watch.look?, watch.rule.tight, watch.rule.urgent)
    };
    Some(format!(
        "WDDM {} MiB req, {} res, {} demoted, {} all, {} free (tight={}, urgent={})",
        look.local.requested >> 20,
        look.local.resident() >> 20,
        look.local.demoted >> 20,
        look.local.all >> 20,
        look.free >> 20,
        tight,
        urgent,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(requested: u64, demoted: u64, all: u64) -> Local {
        Local {
            requested: requested * MIB,
            demoted: demoted * MIB,
            all: all * MIB,
        }
    }

    #[test]
    fn rollback_skips_device_probes_and_unsupported_devices_stay_on_dxgi() {
        for setting in ["0", " OFF ", "false", "no"] {
            assert!(Watch::start(Some(setting), || panic!("device probed")).is_none());
        }
        assert!(Watch::start(None, || true).is_some());
        assert!(Watch::start(Some("1"), || false).is_none());
    }

    #[test]
    fn six_gb_calibration_does_not_false_trigger_under_normal_load_but_catches_demotion() {
        let now = Instant::now();
        let mut rule = Rule::default();
        // RTX 4050 6 GB: 5,920 MiB dedicated, 5,152 MiB WDDM budget, ~200 MiB other processes.
        let dedicated = 5920 * MIB;
        let budget = 5152 * MIB;
        // Normal steady gameplay at 4,850 MiB with 0 demoted -> free = 302 MiB (>= 256 MiB): NOT tight, NOT urgent!
        let steady = Look::of(dedicated, [4850 * MIB, budget], local(4850, 0, 5050)).unwrap();
        rule.step(now, steady);
        assert!(!rule.tight && !rule.urgent, "steady 6 GB load must not false-trigger: {steady:?}");

        // Tightening to 4,950 MiB (free = 202 MiB < 256 MiB) -> tight=true, urgent=false (free >= 128 MiB).
        let snug = Look::of(dedicated, [4950 * MIB, budget], local(4950, 0, 5150)).unwrap();
        rule.step(now + Duration::from_millis(50), snug);
        assert!(rule.tight && !rule.urgent);

        // Real WDDM demotion of 32 MiB immediately triggers urgent even if DXGI looks roomy.
        let demoted = Look::of(dedicated, [4700 * MIB, budget], local(4700, 32, 4868)).unwrap();
        rule.step(now + Duration::from_millis(100), demoted);
        assert!(rule.tight && rule.urgent);

        // Once demoted drops to 0 and free reaches 400 MiB (>= 256 + 128 = 384 MiB) for 750 ms, both clear.
        let roomy = Look::of(dedicated, [4750 * MIB, budget], local(4750, 0, 4950)).unwrap();
        rule.step(now + Duration::from_millis(150), roomy);
        assert!(rule.tight && !rule.urgent);
        rule.step(now + Duration::from_millis(900), roomy);
        assert!(!rule.tight && !rule.urgent);
    }

    #[test]
    fn competing_processes_and_demotions_count_once() {
        let look = |s: Local| Look::of(15_977 * MIB, [s.requested, 14_662 * MIB], s).unwrap();
        let full = look(local(14_589, 311, 15_178));
        let resident = look(local(14_589, 0, 15_489));
        assert_eq!(full.ceiling, resident.ceiling);
        assert_eq!((full.ceiling / MIB, full.free), (14_278, 0));
    }

    #[test]
    fn effective_memory_preserves_healthy_cards_and_catches_win10_and_win11_demotion() {
        // Healthy 6 GB & 4 GB (`demoted == 0` or `< 32 MiB`): exact bit-for-bit passthrough.
        assert_eq!(effective_memory_with([4920 * MIB, 5152 * MIB], 0), [4920 * MIB, 5152 * MIB]);
        assert_eq!(effective_memory_with([3300 * MIB, 3367 * MIB], 0), [3300 * MIB, 3367 * MIB]);
        assert_eq!(effective_memory_with([4920 * MIB, 5152 * MIB], 31 * MIB), [4920 * MIB, 5152 * MIB]);

        // Menu / startup snapshot with transient demotion (`615 MiB` used, `190 MiB` demoted):
        // MIN_EFFECTIVE_ROOM (1,536 MiB) stays above `615 MiB`, so no false emergency pressure at menu.
        assert_eq!(effective_memory_with([615 * MIB, 5187 * MIB], 190 * MIB), [615 * MIB, 1536 * MIB]);
        assert_eq!(effective_memory_with([1232 * MIB, 7238 * MIB], 605 * MIB), [1232 * MIB, 1536 * MIB]);

        // Win11 RTX 2060 6 GB (`174419.log`): `4586 / 5187 MiB` DXGI, `1294 MiB` demoted -> eff room `3292 MiB` (< 4586!).
        assert_eq!(effective_memory_with([4586 * MIB, 5187 * MIB], 1294 * MIB), [4586 * MIB, 3292 * MIB]);

        // Win10 RTX 2060 SUPER 8 GB (`100226.log`): `6209 / 7238 MiB` DXGI, `634 MiB` strayed -> eff room `5575 MiB` (< 6209!).
        assert_eq!(effective_memory_with([6209 * MIB, 7238 * MIB], 634 * MIB), [6209 * MIB, 5575 * MIB]);

        // Never inflates effective room above DXGI budget even if `used - demoted > room`.
        assert_eq!(effective_memory_with([6000 * MIB, 5152 * MIB], 100 * MIB), [6000 * MIB, 5152 * MIB]);
    }
}
