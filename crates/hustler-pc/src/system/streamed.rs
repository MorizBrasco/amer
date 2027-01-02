// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The pool of what is streamed ("Memory" in docs/PC_SYSTEM.md).
//!
//! The engine asks for the memory of a resource as a list: chunks for the processor, then chunks for the card, all of them or none. The console's
//! program puts every chunk together from pages of 64 KiB, at one address for each processor. Here the pool is one range of addresses, the same
//! for both, with memory where something lies in it.
//!
//! A chunk of up to 61,441 bytes takes slots of 4 KiB in a page it shares with others of its kind. A larger one takes whole pages, from an address
//! that is a multiple of the next power of two: that makes it easy to find room and to join what comes back, and wastes nothing but addresses.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use super::memory::{self, PAGE};

const SLOT: usize = 4 << 10;
const SLOTS: u32 = (PAGE / SLOT) as u32;
/// From this size on a chunk has pages of its own.
const LARGE: u64 = 61_442;
/// The sizes of blocks: 1, 2, 4 … 2^20 pages.
const ORDERS: usize = 21;
/// How much of what came back keeps its memory for those who come next: Windows takes its time to give some and to take it.
const KEPT: usize = 256 << 20;
const KEPT_16GB: usize = 128 << 20;
/// `#3895` floor: never scale tiny essential streaming categories (`<= 16 MiB`, e.g. map/phone/UI) below their native budget.
const KEEP_CATEGORY_AT_OR_UNDER: u64 = 16 << 20;
/// Auto streamed pool hard-budget policy (`<= 6,800 MiB` GPUs).
/// - 4 GB (`< 5 GiB`, typical WDDM budget `~3,367 MiB`): closed-loop VRAM-aware hard budget
///   starting at `2,304 MiB`, growing up to `2,560 MiB` ONLY while VRAM has headroom (`demoted == 0`),
///   and actively shrinking down to `1,920 MiB` whenever VRAM crosses `vram_target` or Windows demotes
///   `>= 32 MiB` — preventing both the `2,816 MiB` WDDM overflow ratchet and the `<= 1,600 MiB` starvation cliff.
/// - 6 GB (`5..=6.8 GiB`, e.g. RTX 4050 `5,152 MiB` WDDM): opt-in ONLY (`LARP_AUTO_STREAM_BUDGET=1`)
///   at `2,880 MiB`; default stays native `3,977 MiB` with `0` refusals.
const AUTO_FLOOR_6GB: u64 = 2_880 << 20;
const AUTO_MIN_4GB: u64 = 1_920 << 20;
const AUTO_START_4GB: u64 = 2_304 << 20;
const AUTO_MAX_4GB: u64 = 2_560 << 20;
const CARD_4GB_UNDER: u64 = 5 << 30;
/// Minimum safe hard budget when the user supplies `LARP_STREAM_BUDGET_MB` (prevents `+0x2279daa` starvation).
const MIN_HARD_BUDGET: u64 = 1_792 << 20;
/// Consecutive over-target / WDDM-demoted frames (~1 s at 30 FPS) before shrinking hard budget by `-32 MiB`.
const OVER_SHRINK_FRAMES: u32 = 30;
/// Consecutive roomy frames (~6 s at 30 FPS) before gently recovering a shrank hard budget back toward `start_budget`.
const ROOMY_RECOVER_FRAMES: u64 = 180;
/// Minimum WDDM/PDH demotion threshold (`32 MiB`, matching `render::governor`) that immediately blocks growth and triggers shrink.
const DEMOTE_SHRINK_BYTES: u64 = 32 << 20;
const ELASTIC_STEP: u64 = 32 << 20;
const ELASTIC_CALM: u64 = 1_800;
const ELASTIC_SHRINK_EVERY: u64 = 15;
/// Elastic soft `SHARES` controller (keeps hard `BUDGET` at native 3,977 MiB = 0 refusals,
/// while voluntarily lowering RAGE9's category streaming target down to `1,536 MiB` on 6 GB or `1,152 MiB` on 4 GB).
const SOFT_SHARES_FLOOR_6GB: u64 = 1_536 << 20;
const SOFT_SHARES_BASE_4GB: u64 = 1_536 << 20;
const SOFT_SHARES_FLOOR_4GB: u64 = 1_152 << 20;
const SOFT_SHARES_STEP: u64 = 64 << 20;
const SOFT_SHARES_DOWN_FRAMES: u32 = 15;
const SOFT_SHARES_UP_FRAMES: u32 = 90;
const SOFT_SHARES_HYSTERESIS: u64 = 192 << 20;

/// Monotonic refusal counter across the whole session (not reset by `line()`), used by `pressure` and `elastic`.
static TOTAL_OVER_BUDGET: AtomicU64 = AtomicU64::new(0);
/// Lock-free pointers to RAGE9's `(used, budget)` globals for `engine::pressure::tick`.
static PRESSURE_REFS: OnceLock<(&'static AtomicU64, &'static AtomicU64)> = OnceLock::new();

struct Elastic {
    title_budget: u64,
    min_budget: u64,
    max_budget: u64,
    title_shares: [u64; 10],
    share_ptrs: [&'static AtomicU64; 10],
    used_ptr: &'static AtomicU64,
    budget_ptr: &'static AtomicU64,
    base_target: u64,
    base_budget: u64,
    cur_budget: u64,
    last_refusals: u64,
    calm_frames: u64,
    shrink_cool: u64,
    over_frames: u32,
    shares_managed_separately: bool,
}

static ELASTIC: OnceLock<Mutex<Elastic>> = OnceLock::new();

struct SoftShares {
    title_budget: u64,
    title_shares: [u64; 10],
    share_ptrs: [&'static AtomicU64; 10],
    used_ptr: &'static AtomicU64,
    base_target: u64,
    floor_target: u64,
    cur_target: u64,
    hot_frames: u32,
    calm_frames: u32,
}

static SOFT_SHARES: OnceLock<Mutex<SoftShares>> = OnceLock::new();

fn elastic_shares_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_ELASTIC_SHARES")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// Pure step for adaptive soft `SHARES` (never touches hard `BUDGET` so refusal count stays 0).
fn soft_shares_step(
    cur: u64,
    base: u64,
    floor: u64,
    vram_used: u64,
    vram_target: u64,
    hot: u32,
    calm: u32,
) -> (u64, u32, u32) {
    if vram_used > vram_target {
        let hot = hot.saturating_add(1);
        if hot >= SOFT_SHARES_DOWN_FRAMES && cur > floor {
            return (cur.saturating_sub(SOFT_SHARES_STEP).max(floor), 0, 0);
        }
        return (cur, hot, 0);
    }
    let recover_line = vram_target.saturating_sub(SOFT_SHARES_HYSTERESIS);
    if vram_used <= recover_line {
        let calm = calm.saturating_add(1);
        if calm >= SOFT_SHARES_UP_FRAMES && cur < base {
            return (cur.saturating_add(SOFT_SHARES_STEP).min(base), 0, 0);
        }
        return (cur, 0, calm);
    }
    (cur, 0, 0)
}

fn parse_auto_budget_override(raw: Option<&str>) -> Option<bool> {
    let s = raw?.trim().to_ascii_lowercase();
    match s.as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn auto_budget_override() -> Option<bool> {
    static OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
    // Tri-state override for hard `place::BUDGET` clamping (`LARP_AUTO_STREAM_BUDGET`):
    // - Unset / `auto`: ON automatically for 4 GB (`< 5 GiB`) at `2,560..2,816 MiB`; OFF for 6 GB+ (native 3,977 MiB).
    // - `1`/`on`: force ON for tight (`<= 6,800 MiB`) GPUs (`2,560` on 4 GB, `2,880` on 6 GB).
    // - `0`/`off`: disable hard clamping on all GPUs (keeps native 3,977 MiB hard budget).
    *OVERRIDE.get_or_init(|| parse_auto_budget_override(std::env::var("LARP_AUTO_STREAM_BUDGET").ok().as_deref()))
}

fn soft_shares_floor(dedicated: u64) -> u64 {
    if dedicated > 0 && dedicated < CARD_4GB_UNDER { SOFT_SHARES_FLOOR_4GB } else { SOFT_SHARES_FLOOR_6GB }
}

/// Resolved streamed pool policy returned by [`resolve_budget_policy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BudgetPolicy {
    soft_target: Option<u64>,
    min_budget: u64,
    hard_budget: u64,
    max_budget: u64,
    elastic_on: bool,
}

/// Resolves soft category `SHARES` and hard `place::BUDGET` cleanly:
/// - Soft `SHARES` are NEVER inflated above `asked_target` (or `1,536 MiB` on `< 5 GiB`).
/// - Explicit `LARP_STREAM_BUDGET_MB` (`explicit_budget`) is honored verbatim (page-aligned,
///   clamped to `[MIN_HARD_BUDGET, title_budget]`) unless `LARP_AUTO_STREAM_BUDGET=0`:
///   on 4 GB (`< 5 GiB`), an explicit budget stays strictly fixed at the user's chosen cap with
///   zero hidden `+256 MiB` headroom.
/// - On 4 GB (`< 5 GiB`) cards with default `auto_override = None`, enables the closed-loop
///   VRAM-aware budget (`1,920 .. 2,304 .. 2,560 MiB`) that grows up to `2,560 MiB` only with
///   headroom and shrinks down to `1,920 MiB` under VRAM pressure/demotion.
/// - On 6 GB (`5..=6.8 GiB`) and 8 GB+ cards, default keeps hard `BUDGET` at native `3,977 MiB` (`0` refusals).
fn resolve_budget_policy(
    title_budget: u64,
    asked_target: Option<u64>,
    explicit_budget: Option<u64>,
    dedicated: u64,
    auto_override: Option<bool>,
) -> BudgetPolicy {
    let is_4gb = dedicated > 0 && dedicated < CARD_4GB_UNDER;
    let is_tight = dedicated > 0 && dedicated <= 6_800 << 20;
    let soft_target = asked_target
        .filter(|&t| t > 0 && t < title_budget)
        .map(|t| if is_4gb { t.clamp(SOFT_SHARES_FLOOR_4GB, SOFT_SHARES_BASE_4GB) } else { t.max(SOFT_SHARES_FLOOR_4GB) });

    // 1. Honor explicit `LARP_STREAM_BUDGET_MB` unless hard clamping was explicitly disabled.
    // On 4 GB (`< 5 GiB`), an explicit value `>= title_budget` (e.g. legacy `4096 MiB` config)
    // falls through to automatic 4 GB protection instead of silently unlocking 3,977 MiB.
    // Users who truly want 3,977 MiB on 4 GB can still opt out explicitly with `LARP_AUTO_STREAM_BUDGET=0`.
    if auto_override != Some(false)
        && let Some(raw_explicit) = explicit_budget.filter(|&b| b > 0)
    {
        if raw_explicit < title_budget {
            let aligned = raw_explicit & !(PAGE as u64 - 1);
            let hard = aligned.clamp(MIN_HARD_BUDGET.min(title_budget), title_budget);
            let effective_soft = soft_target.map_or(hard, |t| t.min(hard));
            if is_4gb {
                // Honor the player's explicit 4 GB cap 1:1 with zero hidden `+256 MiB` drift.
                return BudgetPolicy { soft_target: Some(effective_soft), min_budget: hard, hard_budget: hard, max_budget: hard, elastic_on: false };
            }
            return BudgetPolicy { soft_target: Some(effective_soft), min_budget: hard, hard_budget: hard, max_budget: title_budget, elastic_on: true };
        }
        if !is_4gb {
            return BudgetPolicy { soft_target, min_budget: title_budget, hard_budget: title_budget, max_budget: title_budget, elastic_on: false };
        }
    }

    // 2. Automatic hard budget: closed-loop ON by default for 4 GB (`< 5 GiB`), opt-in ONLY for 6 GB (`5..=6.8 GiB`).
    let enable_auto = match auto_override {
        Some(flag) => is_tight && flag,
        None => is_4gb,
    };
    if is_4gb && enable_auto && title_budget > AUTO_MIN_4GB {
        let min_b = AUTO_MIN_4GB.min(title_budget);
        let start_b = AUTO_START_4GB.min(title_budget).max(min_b);
        let max_b = AUTO_MAX_4GB.min(title_budget).max(start_b);
        let effective_soft = soft_target.map_or(SOFT_SHARES_BASE_4GB.min(start_b), |t| t.min(start_b));
        BudgetPolicy { soft_target: Some(effective_soft), min_budget: min_b, hard_budget: start_b, max_budget: max_b, elastic_on: true }
    } else if !is_4gb && enable_auto && title_budget > AUTO_FLOOR_6GB {
        let effective_soft = soft_target.map_or(AUTO_FLOOR_6GB, |t| t.min(AUTO_FLOOR_6GB));
        BudgetPolicy { soft_target: Some(effective_soft), min_budget: AUTO_FLOOR_6GB, hard_budget: AUTO_FLOOR_6GB, max_budget: title_budget, elastic_on: true }
    } else {
        BudgetPolicy { soft_target, min_budget: title_budget, hard_budget: title_budget, max_budget: title_budget, elastic_on: false }
    }
}

/// Lock-free snapshot `(total_refusals, pool_used, pool_budget)` for `engine::pressure::tick`.
#[inline]
pub(crate) fn pressure_sample() -> Option<(u64, u64, u64)> {
    let &(used_ptr, budget_ptr) = PRESSURE_REFS.get()?;
    Some((TOTAL_OVER_BUDGET.load(Relaxed), used_ptr.load(Relaxed), budget_ptr.load(Relaxed)))
}

/// Closed-loop VRAM-aware hard budget controller:
/// - **Safe grow (`+32 MiB`, up to `max_budget`):** ONLY while VRAM is below `vram_target` with
///   zero active WDDM/PDH demotion (`demoted < 32 MiB`) and there are refusals. Never pushes the
///   budget upward while VRAM is already over target or demoted.
/// - **Closed-loop shrink (`-32 MiB`, down to `min_budget`):** When VRAM exceeds `vram_target` or
///   Windows is demoting `>= 32 MiB` for `OVER_SHRINK_FRAMES` (~1 s), steps `budget` downward
///   WITHOUT clamping to current `used` — breaking the one-way ratchet so RAGE9 actively evicts
///   distant streamed chunks until VRAM drops back under budget.
/// - **Gentle recovery (`+32 MiB`, back up to `start_budget`):** Once VRAM recovers with `>= 192 MiB`
///   headroom below `vram_target` and zero demotion for `ROOMY_RECOVER_FRAMES`, climbs back to `start_budget`.
/// - **Calm shrink (`-32 MiB`, back down to `start_budget`):** When above `start_budget` with
///   `refused == 0` and `calm >= ELASTIC_CALM`, reclaims slack above `used` gently without triggering refusals.
/// Returns `(next_budget, next_over_frames, immediate_shrink)`.
#[allow(clippy::too_many_arguments)]
fn elastic_next_closed_loop(
    budget: u64,
    min_budget: u64,
    start_budget: u64,
    max_budget: u64,
    used: u64,
    refused: u64,
    calm: u64,
    vram_used: u64,
    vram_target: u64,
    demoted: u64,
    over_frames: u32,
) -> (u64, u32, bool) {
    let vram_over = demoted >= DEMOTE_SHRINK_BYTES || (vram_target > 0 && vram_used > vram_target);
    if vram_over {
        // Reclaim unused headroom immediately when `refused == 0` above `start_budget` (preserves 6 GB opt-in behavior).
        if budget > start_budget && refused == 0 {
            let floor = start_budget.max(used.div_ceil(ELASTIC_STEP) * ELASTIC_STEP);
            let gentle = budget.saturating_sub(ELASTIC_STEP).max(floor).min(budget);
            if gentle < budget {
                return (gentle, 0, false);
            }
        }
        // Closed-loop 4 GB mode (`min_budget < start_budget`): break the one-way `used` ratchet after
        // `OVER_SHRINK_FRAMES` (~1 s) of sustained over-target or WDDM demotion so RAGE9 evicts stale chunks.
        if min_budget < start_budget && budget > min_budget {
            let over = over_frames.saturating_add(1);
            if over >= OVER_SHRINK_FRAMES {
                return (budget.saturating_sub(ELASTIC_STEP).max(min_budget), 0, true);
            }
            return (budget, over, false);
        }
        return (budget, 0, false);
    }
    if refused > 0 && vram_used.saturating_add(ELASTIC_STEP) <= vram_target && budget < max_budget {
        return ((budget + ELASTIC_STEP).min(max_budget), 0, false);
    }
    if budget < start_budget
        && calm >= ROOMY_RECOVER_FRAMES
        && vram_used.saturating_add(SOFT_SHARES_HYSTERESIS) <= vram_target
    {
        return ((budget + ELASTIC_STEP).min(start_budget), 0, false);
    }
    if budget > start_budget && refused == 0 && calm >= ELASTIC_CALM {
        let floor = start_budget.max(used.div_ceil(ELASTIC_STEP) * ELASTIC_STEP);
        return (budget.saturating_sub(ELASTIC_STEP).max(floor).min(budget), 0, false);
    }
    (budget, 0, false)
}

#[cfg(test)]
fn elastic_next(
    budget: u64,
    base: u64,
    most: u64,
    used: u64,
    refused: u64,
    calm: u64,
    vram_used: u64,
    vram_target: u64,
) -> u64 {
    elastic_next_closed_loop(budget, base, base, most, used, refused, calm, vram_used, vram_target, 0, 0).0
}

/// Per-frame elastic streamed budget / soft-shares step (called from `render::card::look()` right after `engine::pressure::tick`).
pub(crate) fn tick_with(vram_used: u64, vram_budget: u64, demoted: u64) {
    let target = crate::engine::pressure::vram_target(vram_budget);
    if let Some(cell) = SOFT_SHARES.get()
        && let Ok(mut s) = cell.try_lock()
    {
        let (next, hot, calm) =
            soft_shares_step(s.cur_target, s.base_target, s.floor_target, vram_used, target, s.hot_frames, s.calm_frames);
        s.hot_frames = hot;
        s.calm_frames = calm;
        if next != s.cur_target {
            s.cur_target = next;
            for i in 0..10 {
                s.share_ptrs[i].store(lowered(s.title_shares[i], next, s.title_budget), Relaxed);
            }
            tracing::info!(
                "streamed memory (elastic soft shares): target {} MiB (base {}..{} MiB, pool_used {} MiB, vram {}/{} MiB, vram_target {} MiB)",
                next >> 20,
                s.floor_target >> 20,
                s.base_target >> 20,
                s.used_ptr.load(Relaxed) >> 20,
                vram_used >> 20,
                vram_budget >> 20,
                target >> 20,
            );
        }
    }
    let Some(cell) = ELASTIC.get() else { return };
    let Ok(mut e) = cell.try_lock() else { return };
    let total_ref = TOTAL_OVER_BUDGET.load(Relaxed);
    let ref_delta = total_ref.saturating_sub(e.last_refusals);
    e.last_refusals = total_ref;
    if ref_delta > 0 {
        e.calm_frames = 0;
    } else {
        e.calm_frames = e.calm_frames.saturating_add(1);
    }
    let used = e.used_ptr.load(Relaxed);
    let (next, next_over, immediate_shrink) = elastic_next_closed_loop(
        e.cur_budget,
        e.min_budget,
        e.base_budget,
        e.max_budget,
        used,
        ref_delta,
        e.calm_frames,
        vram_used,
        target,
        demoted,
        e.over_frames,
    );
    e.over_frames = next_over;
    if next == e.cur_budget {
        return;
    }
    if next < e.cur_budget && !immediate_shrink {
        e.shrink_cool = e.shrink_cool.saturating_add(1);
        if e.shrink_cool < ELASTIC_SHRINK_EVERY {
            return;
        }
        e.shrink_cool = 0;
    } else {
        e.shrink_cool = 0;
    }
    if next > e.cur_budget && next <= e.base_budget {
        e.calm_frames = 0;
    }
    e.cur_budget = next;
    e.budget_ptr.store(next, Relaxed);
    if !e.shares_managed_separately {
        let shares_target = e.base_target.min(next);
        for i in 0..10 {
            e.share_ptrs[i].store(lowered(e.title_shares[i], shares_target, e.title_budget), Relaxed);
        }
    }
    tracing::info!(
        "streamed memory (elastic): budget {} MiB (range {}..{}..{} MiB, pool_used {} MiB, ref_delta={}, vram {}/{} MiB, target {} MiB, demoted {} MiB, pressure={})",
        next >> 20,
        e.min_budget >> 20,
        e.base_budget >> 20,
        e.max_budget >> 20,
        used >> 20,
        ref_delta,
        vram_used >> 20,
        vram_budget >> 20,
        target >> 20,
        demoted >> 20,
        crate::engine::pressure::level(),
    );
}

/// Lock-free bounds `[start, end)` of the streamed pool VA range, written once in [`begin`].
static RANGE_BOUNDS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// Lock-free O(1) check whether `address` lies inside the streamed pool range (used by `render::space` to segregate streamed vs static heaps).
#[inline]
pub(crate) fn contains(address: u64) -> bool {
    let start = RANGE_BOUNDS[0].load(Relaxed);
    let end = RANGE_BOUNDS[1].load(Relaxed);
    start != 0 && address >= start && address < end
}

/// Whether the streamed pool has initialized its address range.
#[inline]
pub(crate) fn is_active() -> bool {
    RANGE_BOUNDS[0].load(Relaxed) != 0
}

fn kept_limit() -> usize {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain OS query with dwLength initialized.
    let phys = unsafe {
        let mut all: MEMORYSTATUSEX = std::mem::zeroed();
        all.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut all) == 0 { 0 } else { all.ullTotalPhys }
    };
    if phys > 0 && phys <= (17 << 30) { KEPT_16GB } else { KEPT }
}
/// How often in a row a list may be refused before the thread that asks waits for something to come back, and how long it does. (It asks again at
/// once, and those who would give something back have to get their turn.)
const PATIENCE: u32 = 16;
const MOMENT: Duration = Duration::from_millis(1);

// ---- The engine's list ---------------------------------------------------------------------------------------------------------------------

/// How many chunks there are for the processor and for the card (a byte each), how many slots of the processor's last one stay when the list is
/// given back (two bytes), from byte 8 on the address of the first, and from byte 16 on for each chunk three words: what it came from, where it is
/// and how many bytes it has.
#[derive(Clone, Copy)]
struct List(*mut u8);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Side {
    Processor,
    Card,
}

impl List {
    /// # Safety
    /// `at` is a whole list of the engine's, and nobody else has it while this lives.
    unsafe fn new(at: *mut u8) -> List {
        List(at)
    }

    fn read<T: Copy>(self, at: usize) -> T {
        // SAFETY: inside the list ([`Self::new`]).
        unsafe { self.0.add(at).cast::<T>().read_unaligned() }
    }

    fn write(self, at: usize, value: u64) {
        // SAFETY: inside the list ([`Self::new`]).
        unsafe { self.0.add(at).cast::<u64>().write_unaligned(value) }
    }

    fn of_processor(self) -> usize {
        usize::from(self.read::<u8>(0))
    }

    fn count(self) -> usize {
        self.of_processor() + usize::from(self.read::<u8>(1))
    }

    fn side(self, chunk: usize) -> Side {
        if chunk < self.of_processor() { Side::Processor } else { Side::Card }
    }

    /// How many slots of a chunk stay when the list goes back.
    fn stays(self, chunk: usize) -> u32 {
        if chunk + 1 == self.of_processor() { u32::from(self.read::<u16>(2)) } else { 0 }
    }

    fn address(self, chunk: usize) -> usize {
        self.read::<u64>(24 + 24 * chunk) as usize
    }

    fn bytes(self, chunk: usize) -> u64 {
        self.read(32 + 24 * chunk)
    }

    fn put(self, chunk: usize, address: usize) {
        self.write(24 + 24 * chunk, address as u64);
    }

    /// (With no chunk at all the engine takes what stands where the first would have its address.)
    fn put_first(self) {
        self.write(8, self.read(24));
    }
}

/// How many slots a chunk takes. (One of no bytes takes one, so that its address is its own.)
fn slots_of(bytes: u64) -> u32 {
    bytes.div_ceil(SLOT as u64).clamp(1, u64::from(u32::MAX)) as u32
}

/// How many pages one takes that has them for itself.
fn pages_of(bytes: u64) -> u32 {
    slots_of(bytes).div_ceil(SLOTS)
}

// ---- Room ----------------------------------------------------------------------------------------------------------------------------------

/// The pages nobody has, in blocks of powers of two that begin at multiples of their size.
struct Free([BTreeSet<u32>; ORDERS]);

impl Free {
    fn new(pages: u32) -> Free {
        let mut free = Free(std::array::from_fn(|_| BTreeSet::new()));
        let mut at = 0;
        while at < pages {
            let fits = |order: &usize| at.is_multiple_of(1 << order) && pages - at >= 1 << order;
            let order = (0..ORDERS).rev().find(fits).unwrap_or(0);
            free.0[order].insert(at);
            at += 1 << order;
        }
        free
    }

    fn order_for(pages: u32) -> usize {
        pages.checked_next_power_of_two().map_or(ORDERS, |n| n.trailing_zeros() as usize)
    }

    /// The lowest block of 2^`order` pages: what is in use stays together that way.
    fn take(&mut self, order: usize) -> Option<u32> {
        let (at, mut have) = (order..ORDERS).filter_map(|k| Some((*self.0[k].first()?, k))).min()?;
        self.0[have].remove(&at);
        while have > order {
            have -= 1;
            self.0[have].insert(at + (1 << have));
        }
        Some(at)
    }

    fn give(&mut self, mut at: u32, mut order: usize) {
        while order + 1 < ORDERS && self.0[order].remove(&(at ^ 1 << order)) {
            at &= !(1 << order);
            order += 1;
        }
        self.0[order].insert(at);
    }
}

/// The pages that came back and still have their memory.
struct Kept {
    is: Box<[u64]>,
    pages: u32,
    /// As they came. (What is no longer kept stays in here until its turn comes.)
    order: VecDeque<(u32, u32)>,
    most: u32,
}

impl Kept {
    fn new(pages: u32, most: u32) -> Kept {
        Kept { is: vec![0; (pages as usize).div_ceil(64)].into(), pages: 0, order: VecDeque::new(), most }
    }

    fn has(&self, page: u32) -> bool {
        self.is[(page / 64) as usize] & 1 << (page % 64) != 0
    }

    /// `pages` from `page` on are in use again. Whether all of them have memory.
    fn take(&mut self, page: u32, pages: u32) -> bool {
        let mut had = 0;
        for p in page..page + pages {
            if self.has(p) {
                self.is[(p / 64) as usize] &= !(1 << (p % 64));
                had += 1;
            }
        }
        self.pages -= had;
        had == pages
    }

    /// They came back. `gone` gets those that have waited the longest, once there are too many: what is no longer kept has no memory.
    fn give(&mut self, page: u32, pages: u32, mut gone: impl FnMut(u32, u32)) {
        for p in page..page + pages {
            self.is[(p / 64) as usize] |= 1 << (p % 64);
        }
        self.pages += pages;
        self.order.push_back((page, pages));
        while self.pages > self.most {
            let Some((from, n)) = self.order.pop_front() else { return };
            let mut run = 0;
            for p in from..from + n {
                if self.has(p) {
                    self.is[(p / 64) as usize] &= !(1 << (p % 64));
                    self.pages -= 1;
                    run += 1;
                } else if run != 0 {
                    gone(p - run, run);
                    run = 0;
                }
            }
            if run != 0 {
                gone(from + n - run, run);
            }
        }
    }
}

/// The longest run of free slots in a page.
fn longest_run(used: u16) -> u32 {
    let (mut free, mut run) = (!used, 0);
    while free != 0 {
        free &= free << 1;
        run += 1;
    }
    run
}

fn mask(slot: u32, n: u32) -> u16 {
    (((1u32 << n) - 1) << slot) as u16
}

/// The first run of `n` free slots.
fn first_run(used: u16, n: u32) -> Option<u32> {
    (0..=SLOTS - n).find(|&slot| used & mask(slot, n) == 0)
}

// ---- The pool ------------------------------------------------------------------------------------------------------------------------------

/// What the engine keeps about the pool, and reads in many places: the bytes in use and the most there have been, how many there may be, and
/// whether something was refused because of that.
struct Figures {
    used: &'static AtomicU64,
    most: &'static AtomicU64,
    budget: &'static AtomicU64,
    starved: &'static AtomicU8,
}

/// Pages one chunk has for itself: a block, and how many slots of it, from the first on.
#[derive(Clone, Copy, Debug)]
struct Block {
    order: usize,
    slots: u32,
    side: Side,
}

impl Block {
    /// The pages with memory.
    fn pages(&self) -> u32 {
        self.slots.div_ceil(SLOTS)
    }
    /// The slots of the chunk in one of its pages.
    fn slots_in(&self, page: u32) -> u16 {
        mask(0, self.slots.saturating_sub(page.saturating_mul(SLOTS)).min(SLOTS))
    }
}

/// A page in slots.
#[derive(Clone, Copy, Debug)]
struct Shared {
    side: Side,
    used: u16,
}

struct Pool {
    at: usize,
    pages: u32,
    free: Free,
    kept: Kept,
    blocks: BTreeMap<u32, Block>,
    shared: BTreeMap<u32, Shared>,
    /// For each side and length of the longest free run: the shared pages that have it.
    room: [[BTreeSet<u32>; SLOTS as usize + 1]; 2],
    /// Blocks that came back while something is still being read into them.
    landing: Vec<(u32, usize, u32)>,
    figures: Figures,
    /// Whether something is being read into these bytes.
    awaited: fn(usize, usize) -> bool,
    refused_in_a_row: u32,
    counts: Counts,
}

#[derive(Default)]
struct Counts {
    out: u64,
    back: u64,
    over_budget: u64,
    no_room: u64,
    landed_late: u64,
}

impl Pool {
    fn new(at: usize, bytes: usize, figures: Figures, awaited: fn(usize, usize) -> bool) -> Pool {
        let pages = (bytes / PAGE) as u32;
        Pool {
            at,
            pages,
            free: Free::new(pages),
            kept: Kept::new(pages, (kept_limit() / PAGE) as u32),
            blocks: BTreeMap::new(),
            shared: BTreeMap::new(),
            room: std::array::from_fn(|_| std::array::from_fn(|_| BTreeSet::new())),
            landing: Vec::new(),
            figures,
            awaited,
            refused_in_a_row: 0,
            counts: Counts::default(),
        }
    }

    fn address(&self, page: u32) -> usize {
        self.at + page as usize * PAGE
    }

    fn page(&self, address: usize) -> Option<u32> {
        let page = address.checked_sub(self.at)? / PAGE;
        (page < self.pages as usize).then_some(page as u32)
    }

    /// Whether `bytes` more may be in use.
    fn allowed(&mut self, bytes: u64) -> bool {
        let yes = self.figures.used.load(Relaxed).saturating_add(bytes) <= self.figures.budget.load(Relaxed);
        if !yes {
            self.figures.starved.store(1, Relaxed);
            self.counts.over_budget += 1;
            TOTAL_OVER_BUDGET.fetch_add(1, Relaxed);
        }
        yes
    }

    fn charge(&self, pages: u32) {
        let used = self.figures.used.fetch_add(u64::from(pages) * PAGE as u64, Relaxed);
        self.figures.most.fetch_max(used + u64::from(pages) * PAGE as u64, Relaxed);
    }

    fn discharge(&self, pages: u32) {
        self.figures.used.fetch_sub(u64::from(pages) * PAGE as u64, Relaxed);
    }

    /// 2^`order` pages, `pages` of them with memory.
    fn take(&mut self, order: usize, pages: u32) -> Option<u32> {
        self.land();
        let page = if order < ORDERS { self.free.take(order) } else { None };
        let Some(page) = page else {
            self.counts.no_room += 1;
            return None;
        };
        if !self.kept.take(page, pages) && !memory::commit(self.address(page), pages as usize * PAGE) {
            self.free.give(page, order);
            self.counts.no_room += 1;
            return None;
        }
        self.charge(pages);
        Some(page)
    }

    /// Pages that nobody has any more.
    fn give(&mut self, page: u32, order: usize, pages: u32) {
        self.discharge(pages);
        if (self.awaited)(self.address(page), pages as usize * PAGE) {
            self.counts.landed_late += 1;
            self.landing.push((page, order, pages));
        } else {
            self.rest(page, order, pages);
        }
    }

    fn rest(&mut self, page: u32, order: usize, pages: u32) {
        let at = self.at;
        self.kept.give(page, pages, |page, pages| memory::empty(at + page as usize * PAGE, pages as usize * PAGE));
        self.free.give(page, order);
    }

    /// Those into which nothing is read any more.
    fn land(&mut self) {
        let mut i = 0;
        while i < self.landing.len() {
            let (page, order, pages) = self.landing[i];
            if (self.awaited)(self.address(page), pages as usize * PAGE) {
                i += 1;
            } else {
                self.landing.swap_remove(i);
                self.rest(page, order, pages);
            }
        }
    }

    fn block(&mut self, bytes: u64, side: Side) -> Option<usize> {
        let pages = pages_of(bytes);
        let order = Free::order_for(pages);
        let page = self.take(order, pages)?;
        self.blocks.insert(page, Block { order, slots: slots_of(bytes), side });
        Some(self.address(page))
    }

    /// Writes down which slots of a shared page are in use; none: the page goes back.
    fn share(&mut self, page: u32, side: Side, used: u16) {
        let room = &mut self.room[side as usize];
        if let Some(before) = self.shared.get(&page) {
            room[longest_run(before.used) as usize].remove(&page);
        }
        if used == 0 {
            self.shared.remove(&page);
            self.give(page, 0, 1);
        } else {
            room[longest_run(used) as usize].insert(page);
            self.shared.insert(page, Shared { side, used });
        }
    }

    /// (`promised` bytes of the budget are for chunks still to come.)
    fn slots(&mut self, n: u32, side: Side, promised: u64) -> Option<usize> {
        // The lowest page with room for them.
        let page = (n..=SLOTS).filter_map(|run| self.room[side as usize][run as usize].first().copied()).min();
        let (page, used) = match page {
            Some(page) => (page, self.shared[&page].used),
            None if !self.allowed(PAGE as u64 + promised) => return None,
            None => (self.take(0, 1)?, 0),
        };
        let slot = first_run(used, n)?;
        self.share(page, side, used | mask(slot, n));
        Some(self.address(page) + slot as usize * SLOT)
    }

    /// The chunks of a list, or none of them.
    fn hand_out(&mut self, list: List) -> bool {
        let chunks = 0..list.count();
        let large = chunks.clone().map(|i| list.bytes(i)).filter(|&bytes| bytes >= LARGE);
        let mut promised = large.fold(0u64, |sum, bytes| sum.saturating_add(u64::from(pages_of(bytes)) * PAGE as u64));
        if !self.allowed(promised) {
            return false;
        }
        for i in chunks {
            let (bytes, side) = (list.bytes(i), list.side(i));
            let at = if bytes < LARGE {
                self.slots(slots_of(bytes), side, promised)
            } else {
                promised -= u64::from(pages_of(bytes)) * PAGE as u64;
                self.block(bytes, side)
            };
            let Some(at) = at else {
                (0..i).rev().for_each(|i| self.back(list.address(i), slots_of(list.bytes(i))));
                return false;
            };
            list.put(i, at);
        }
        list.put_first();
        self.counts.out += 1;
        true
    }

    /// Whether all of these slots of a page are in use.
    fn has(&self, page: u32, slots: u16) -> bool {
        let used = match self.shared.get(&page) {
            Some(shared) => shared.used,
            None => self.blocks.range(..=page).next_back().map_or(0, |(first, block)| block.slots_in(page - first)),
        };
        used & slots == slots
    }

    /// `slots` slots from `at` on go back. That is a whole chunk, or a piece of one: the engine splits some that have pages of their own, and is done
    /// with the pieces one by one.
    fn back(&mut self, at: usize, slots: u32) {
        let first = self.page(at).filter(|_| at.is_multiple_of(SLOT));
        let slot = (at % PAGE / SLOT) as u32;
        if let Some(page) = first.filter(|page| slot == 0 && self.blocks.get(page).is_some_and(|block| block.slots == slots))
            && let Some(block) = self.blocks.remove(&page)
        {
            return self.give(page, block.order, block.pages());
        }
        // Page by page.
        let pieces = |page: u32| {
            (0..(slot + slots).div_ceil(SLOTS)).map(move |i| {
                let from = if i == 0 { slot } else { 0 };
                (page + i, mask(from, (slot + slots - i * SLOTS).min(SLOTS) - from))
            })
        };
        let Some(first) = first.filter(|&page| pieces(page).all(|(page, slots)| self.has(page, slots))) else {
            return wrong(format_args!("{slots} slots at {at:#x} come back, and not all of them are somebody's"));
        };
        for (page, slots) in pieces(first) {
            if !self.shared.contains_key(&page) {
                self.split(page);
            }
            if let Some(&Shared { side, used }) = self.shared.get(&page) {
                self.share(page, side, used & !slots);
            }
        }
    }

    /// The pages of the block a page lies in are shared ones from now on.
    fn split(&mut self, page: u32) {
        let Some((&first, &block)) = self.blocks.range(..=page).next_back() else { return };
        self.blocks.remove(&first);
        for i in 0..1 << block.order {
            // (Those at the end have no memory, and count for nothing.)
            if i < block.pages() { self.share(first + i, block.side, block.slots_in(i)) } else { self.free.give(first + i, 0) }
        }
    }

    /// All chunks of a list; of the processor's last one, what is to stay stays.
    fn give_back(&mut self, list: List) {
        for i in 0..list.count() {
            let (slots, stays) = (slots_of(list.bytes(i)), list.stays(i));
            if stays < slots {
                self.back(list.address(i) + stays as usize * SLOT, slots - stays);
            }
        }
        self.counts.back += 1;
    }
}

/// The engine and the pool do not agree. What it is about stays in use.
fn wrong(what: std::fmt::Arguments) {
    const SAID: u64 = 32;
    static COUNT: AtomicU64 = AtomicU64::new(0);
    #[cfg(test)]
    tests::WRONG.set(tests::WRONG.get() + 1);
    if COUNT.fetch_add(1, Relaxed) < SAID {
        tracing::error!("streamed memory: {what}");
    }
}

// ---- In the place of the engine's ----------------------------------------------------------------------------------------------------------

/// Where the engine keeps what it knows of the pool.
mod place {
    /// The range, once for each processor, and its size.
    pub const RANGE: [usize; 2] = [0x9E1_DAC0, 0x9E1_DAD0];
    pub const BYTES: usize = 0x9E1_DAC8;
    /// The range that was set aside when the program began, and its size.
    pub const ASIDE: usize = 0x71B_F970;
    pub const ASIDE_BYTES: usize = 0x71B_F980;
    pub const USED: usize = 0x98D_26D8;
    pub const MOST: usize = 0x75D_DB98;
    pub const BUDGET: usize = 0x9C3_E060;
    pub const STARVED: usize = 0x98D_26D0;
    /// The budgets of ten kinds of things.
    pub const SHARES: usize = 0x98D_26E0;
}

static POOL: OnceLock<Mutex<Pool>> = OnceLock::new();
static CAME_BACK: Condvar = Condvar::new();
static ASKED: OnceLock<Asked> = OnceLock::new();

/// What the pool has to know from others.
pub struct Asked {
    /// How much the engine should aim to have streamed in; nothing: as much as it wants to. (See [`lowered`].)
    pub target: Option<u64>,
    /// Explicit user/launcher hard stream budget (`LARP_STREAM_BUDGET_MB`), if supplied.
    pub explicit_budget: Option<u64>,
    /// Whether something is being read into these bytes.
    pub awaited: fn(usize, usize) -> bool,
}

fn pool() -> Option<MutexGuard<'static, Pool>> {
    Some(POOL.get()?.lock().unwrap_or_else(PoisonError::into_inner))
}

/// A budget of the engine's for one kind of thing, when it is to aim for `target` instead of the `pool` it has.
/// Preserves tiny essential categories (`<= 16 MiB`, `#3895`) untouched so maps/UI/phone never starve.
fn lowered(share: u64, target: u64, pool: u64) -> u64 {
    if share <= KEEP_CATEGORY_AT_OR_UNDER {
        return share;
    }
    let scaled = ((u128::from(share) * u128::from(target) / u128::from(pool)) as u64) & !(PAGE as u64 - 1);
    scaled.max(KEEP_CATEGORY_AT_OR_UNDER)
}

/// Sets the pool up, after the engine has set its budgets.
extern "system" fn begin(bytes: usize, _memory: usize) -> bool {
    let word = |rva: usize| (super::base() + rva) as *mut u64;
    // SAFETY: variables of the engine's, which this function sets; nobody reads them before it is done.
    let (there, aside) = unsafe { (word(place::RANGE[0]).read(), [word(place::ASIDE).read(), word(place::ASIDE_BYTES).read()]) };
    if there != 0 {
        return false;
    }
    let (at, bytes) = match aside {
        [at, aside] if at != 0 && aside != 0 => (at as usize, aside as usize),
        _ => match memory::range(bytes, 0, false) {
            Some(at) => (at, bytes),
            None => return false,
        },
    };
    // SAFETY: as above; the engine reads and writes its figures word by word.
    unsafe {
        place::RANGE.iter().for_each(|&rva| word(rva).write(at as u64));
        word(place::BYTES).write(bytes as u64);
        RANGE_BOUNDS[0].store(at as u64, Relaxed);
        RANGE_BOUNDS[1].store((at + bytes) as u64, Relaxed);
        let figure = |rva: usize| AtomicU64::from_ptr(word(rva));
        let starved = AtomicU8::from_ptr(word(place::STARVED).cast());
        let figures = Figures { used: figure(place::USED), most: figure(place::MOST), budget: figure(place::BUDGET), starved };
        let _ = PRESSURE_REFS.set((figures.used, figures.budget));
        let asked = ASKED.get();
        let budget = figures.budget.load(Relaxed);
        let dedicated = crate::render::card_memory();
        let auto_override = auto_budget_override();
        let raw_explicit = asked.and_then(|a| a.explicit_budget);
        if dedicated > 0
            && dedicated < CARD_4GB_UNDER
            && auto_override != Some(false)
            && raw_explicit.is_some_and(|b| b >= budget)
        {
            tracing::warn!(
                "streamed memory: explicit budget {} MiB >= engine pool {} MiB on 4 GB GPU; applying 4 GB auto protection ({}..{}..{} MiB, set LARP_AUTO_STREAM_BUDGET=0 to force native)",
                raw_explicit.unwrap() >> 20,
                budget >> 20,
                AUTO_MIN_4GB >> 20,
                AUTO_START_4GB >> 20,
                AUTO_MAX_4GB.min(budget) >> 20,
            );
        }
        let policy = resolve_budget_policy(
            budget,
            asked.and_then(|a| a.target),
            raw_explicit,
            dedicated,
            auto_override,
        );
        if policy.hard_budget != budget {
            figures.budget.store(policy.hard_budget, Relaxed);
        }
        if let Some(target) = policy.soft_target {
            let mut title_shares = [0u64; 10];
            let share_ptrs: [&'static AtomicU64; 10] = std::array::from_fn(|i| figure(place::SHARES + 8 * i));
            for i in 0..10 {
                title_shares[i] = share_ptrs[i].load(Relaxed);
                share_ptrs[i].store(lowered(title_shares[i], target, budget), Relaxed);
            }
            let is_tight = dedicated > 0 && dedicated <= 6_800 << 20;
            let floor = soft_shares_floor(dedicated);
            let soft_shares_on = is_tight && elastic_shares_enabled() && target > floor;
            if soft_shares_on {
                let _ = SOFT_SHARES.set(Mutex::new(SoftShares {
                    title_budget: budget,
                    title_shares,
                    share_ptrs,
                    used_ptr: figures.used,
                    base_target: target,
                    floor_target: floor,
                    cur_target: target,
                    hot_frames: 0,
                    calm_frames: 0,
                }));
            }
            if policy.elastic_on {
                let _ = ELASTIC.set(Mutex::new(Elastic {
                    title_budget: budget,
                    min_budget: policy.min_budget,
                    max_budget: policy.max_budget,
                    title_shares,
                    share_ptrs,
                    used_ptr: figures.used,
                    budget_ptr: figures.budget,
                    base_target: target,
                    base_budget: policy.hard_budget,
                    cur_budget: policy.hard_budget,
                    last_refusals: 0,
                    calm_frames: 0,
                    shrink_cool: 0,
                    over_frames: 0,
                    shares_managed_separately: soft_shares_on,
                }));
                if soft_shares_on {
                    tracing::info!(
                        "streamed memory: the engine aims for {} MiB (elastic soft shares {}..{} MiB), in a pool of {} MiB (hard budget {} MiB, closed-loop {}..{}..{} MiB, kept cache {} MiB)",
                        target >> 20,
                        floor >> 20,
                        target >> 20,
                        budget >> 20,
                        policy.hard_budget >> 20,
                        policy.min_budget >> 20,
                        policy.hard_budget >> 20,
                        policy.max_budget >> 20,
                        kept_limit() >> 20,
                    );
                } else {
                    tracing::info!(
                        "streamed memory: the engine aims for {} MiB, in a pool of {} MiB (hard budget {} MiB, closed-loop {}..{}..{} MiB, kept cache {} MiB)",
                        target >> 20,
                        budget >> 20,
                        policy.hard_budget >> 20,
                        policy.min_budget >> 20,
                        policy.hard_budget >> 20,
                        policy.max_budget >> 20,
                        kept_limit() >> 20,
                    );
                }
            } else if soft_shares_on {
                tracing::info!(
                    "streamed memory: the engine aims for {} MiB (elastic soft shares {}..{} MiB), in a pool of {} MiB (hard budget {} MiB, kept cache {} MiB)",
                    target >> 20,
                    floor >> 20,
                    target >> 20,
                    budget >> 20,
                    policy.hard_budget >> 20,
                    kept_limit() >> 20,
                );
            } else {
                tracing::info!(
                    "streamed memory: the engine aims for {} MiB, in a pool of {} MiB (hard budget {} MiB, kept cache {} MiB)",
                    target >> 20,
                    budget >> 20,
                    policy.hard_budget >> 20,
                    kept_limit() >> 20,
                );
            }
        } else {
            tracing::info!(
                "streamed memory: native pool of {} MiB (hard budget {} MiB, kept cache {} MiB)",
                budget >> 20,
                policy.hard_budget >> 20,
                kept_limit() >> 20,
            );
        }
        let awaited = asked.map_or((|_, _| false) as fn(usize, usize) -> bool, |asked| asked.awaited);
        POOL.set(Mutex::new(Pool::new(at, bytes, figures, awaited))).is_ok()
    }
}

/// The engine wants the memory of a list. (What it passes first are the console's orders for its page tables.)
extern "system" fn hand_out(_orders: usize, list: *mut u8) -> bool {
    let Some(mut pool) = pool() else { return false };
    // SAFETY: the engine's list, which is this call's.
    if pool.hand_out(unsafe { List::new(list) }) {
        pool.refused_in_a_row = 0;
        return true;
    }
    pool.refused_in_a_row += 1;
    if pool.refused_in_a_row > PATIENCE {
        drop(CAME_BACK.wait_timeout(pool, MOMENT));
    }
    false
}

/// It is done with a list.
extern "system" fn give_back(_orders: usize, list: *mut u8) {
    // SAFETY: the engine's list, which is this call's.
    let list = unsafe { List::new(list) };
    // (The renderer hears first: as soon as the pool has the memory, somebody else can get it.)
    for i in 0..list.count() {
        let (stays, bytes) = (list.stays(i) as usize * SLOT, (list.bytes(i) as usize).max(1).next_multiple_of(SLOT));
        if stays < bytes {
            crate::render::memory_goes(list.address(i) + stays, bytes - stays);
        }
    }
    if let Some(mut pool) = pool() {
        pool.give_back(list);
    }
    CAME_BACK.notify_all();
}

/// Which of the console's pages lie behind an address: none do.
extern "system" fn no_pages(_address: usize, _bytes: usize) -> u32 {
    0
}

/// The engine writes the lines of the processor's cache that hold a list back to memory, if both processors have the same address for it. The
/// card gets what is streamed as a copy.
extern "system" fn nothing_to_write_back(_list: usize) {}

/// How it stands, for the log.
pub(super) fn line() -> String {
    let Some(mut pool) = pool() else { return "streamed memory: none yet".into() };
    let counts = std::mem::take(&mut pool.counts);
    let mb = |bytes: &AtomicU64| bytes.load(Relaxed) >> 20;
    format!(
        "streamed memory: {} of {} MiB in use, {} at the most, {} MiB more kept; since the last line {} lists out, {} back, {} refused for the budget and {} for want \
         of room, {} blocks came back before their data had arrived",
        mb(pool.figures.used),
        mb(pool.figures.budget),
        mb(pool.figures.most),
        pool.kept.pages as usize * PAGE >> 20,
        counts.out,
        counts.back,
        counts.over_budget,
        counts.no_room,
        counts.landed_late,
    )
}

/// # Safety
/// `base` is where the game's program is mapped, of the build this is for, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize, asked: Asked) -> Result<(), String> {
    let _ = ASKED.set(asked);
    let replace = |what: &str, rva: usize, entry: &[u8], ours: usize| {
        // SAFETY: a function of the build's, compared with how it begins, and ours takes what it takes.
        unsafe { larp_loader::replace(base + rva, entry, ours) }.map_err(|e| format!("the pool of what is streamed, {what} at +{rva:x}: {e}"))
    };
    replace("its beginning", 0x1E6_C110, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], begin as *const () as usize)?;
    replace("a list out", 0x14_C640, &[0x41, 0x56, 0x56, 0x57, 0x53], hand_out as *const () as usize)?;
    replace("a list back", 0x4F8_ED40, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], give_back as *const () as usize)?;
    replace("the console's pages", 0x4FF_D920, &[0x41, 0x56, 0x56, 0x57, 0x53], no_pages as *const () as usize)?;
    replace("the cache's lines", 0x50F_75C0, &[0x48, 0x8B, 0x05, 0xF9, 0x64, 0xD2, 0x04], nothing_to_write_back as *const () as usize)
}

#[cfg(test)]
#[path = "streamed_tests.rs"]
mod tests;
