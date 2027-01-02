// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Safe GPU-side cold tile compaction for [`Space`] (`LARP_SPACE_COMPACT=0` disables).
//!
//! Over long city sessions, scattered 64 KiB streamed buffers leave 70–239 `2 MiB` ReBAR heaps
//! `< 50%` full (`150–320 MiB` of stranded VRAM slack). This module drains the sparsest cold
//! `streamed` heaps into existing holes of fuller heaps without ever allocating new memory:
//!
//! 1. **Strict eligibility (zero touch on GPU-written or active data):** only `dealt` heaps
//!    whose every active granule is `held > 0`, not in `leaving`/`copied`/`turns`, not `shown_at`,
//!    has **`by_card == 0`** (never GPU-written), and has an unchanged `written` stamp for at
//!    least [`COLD_FRAMES`] frames (and [`COLD_AGE`]).
//! 2. **GPU-side copy on [`Mapper`]'s Copy Queue:** copies `old_heap._whole -> new_heap._whole`
//!    at full VRAM bandwidth (`CopyBufferRegion`, avoiding slow CPU reads of Write-Combined ReBAR
//!    memory) and waits for completion on the background `pc-memory` thread before committing so
//!    any immediate CPU read/write on the new tile sees finished bytes.
//! 3. **Atomic commit under `backing` + `io_lock.write()`:** re-verifies `places`, `held`, `left`,
//!    `copied`, `shown_at`, `by_card == 0`, and `written == snapshot` for every tile. Any tile
//!    touched concurrently is cleanly aborted (zero lost writes, zero corruption).
//! 4. **Safe retirement:** all GPU aliases (`window`, `also_before` over-seam, `second` `< 2 GiB`,
//!    `seen_earlier` 12-byte texels) are remapped in one batch, and source tiles remain pinned in
//!    `Backing::retiring` (with `Tiles::retiring_mask`) for [`FRAMES`] frames AND `mapper.done()`
//!    before their `used` count drops and the empty source heap is released back to the OS.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::render::mapper::CopyOp;
use super::*;

/// Background compaction poll interval on the `pc-memory` thread.
pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Minimum frames a heap's tiles must remain unmodified (`written` unchanged) before compaction.
/// Paired with [`COLD_AGE`] (`3s`), this keeps cold gating at `3s` on 30-144 FPS GPUs and `3-4s`
/// on 15-20 FPS 4 GB GPUs instead of waiting 9-15s under `180` frames.
const COLD_FRAMES: u64 = 60;
/// Minimum wall-clock time a heap's tiles must remain unmodified before compaction.
const COLD_AGE: Duration = Duration::from_secs(3);
/// Maximum sparse heaps compacted per [`POLL_INTERVAL`] round (normal vs burst when `half >= BURST_HALF_THRESHOLD`).
const HEAPS_PER_ROUND: usize = 2;
const HEAPS_PER_ROUND_BURST: usize = 4;
const BURST_HALF_THRESHOLD: usize = 48;
/// Hard cap on tiles copied per [`POLL_INTERVAL`] round (`32 * 64 KiB = 2 MiB`, < 0.02 ms GPU copy)
/// so burst mode never spikes copy/mapping work on 4 GB or 6 GB cards.
const MAX_TILES_PER_ROUND: usize = 32;
/// Minimum number of `< 50%` full streamed heaps before compaction kicks in (4 GB / 6 GB / 8 GB+).
const MIN_HALF_4GB: usize = 8;
const MIN_HALF_TIGHT: usize = 12;
const MIN_HALF_WIDE: usize = 24;
/// Cooldown applied to a heap that was skipped (GPU-written / hot) or partially aborted.
const SKIP_COOLDOWN: Duration = Duration::from_secs(12);
/// Cooldown applied to a heap whose every tile was cold & eligible (prevents immediate re-check while retiring).
const DRAIN_COOLDOWN: Duration = Duration::from_secs(5);

/// Cold gating for `L0` (system RAM) buffer spill — much stricter than VRAM-to-VRAM compaction
/// so only genuinely cold streamed buffers ever move off local VRAM.
const SPILL_COLD_FRAMES: u64 = 180;
const SPILL_COLD_AGE: Duration = Duration::from_secs(10);
/// Hard cap on total `L0` spill pool size (4 GB tight vs 6 GB+ emergency WDDM demotion).
const MAX_L0_SPILL_4GB: u64 = 320 << 20;
const MAX_L0_SPILL_EMERGENCY: u64 = 256 << 20;
/// Headroom below which 4 GB cards engage automatic `L0` spill (keeps >= 256 MiB safety cushion below WDDM cliff).
const SPILL_HEADROOM_4GB: u64 = 256 << 20;
/// Minimum OS/WDDM demotion (`governor::demoted_bytes()`) that engages emergency `L0` spill on any card.
const SPILL_DEMOTE_ENGAGE: u64 = 32 << 20;
/// Minimum free system RAM required before creating another `L0` spill heap (protects 16 GB laptops).
const SPILL_MIN_RAM_PROBE: u64 = 32 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpillMode {
    Off,
    Auto,
    ForceOn,
}

fn parse_spill_mode(raw: Option<&str>) -> SpillMode {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("1" | "on" | "true" | "yes") => SpillMode::ForceOn,
        Some("auto") => SpillMode::Auto,
        _ => SpillMode::Off,
    }
}

fn spill_mode() -> SpillMode {
    static MODE: OnceLock<SpillMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_spill_mode(std::env::var("LARP_SPACE_SPILL_L0").ok().as_deref());
        match mode {
            SpillMode::Off => {}
            SpillMode::Auto => tracing::info!("PC renderer: space L0 cold buffer spill opted-in (LARP_SPACE_SPILL_L0=auto)"),
            SpillMode::ForceOn => tracing::info!("PC renderer: space L0 cold buffer spill forced ON (LARP_SPACE_SPILL_L0=1)"),
        }
        mode
    })
}

/// Pure trigger decision for automatic `L0` cold buffer spill:
/// - `Off`: never spills.
/// - `ForceOn`: spills (when system RAM is sufficient) for A/B testing on any GPU.
/// - `Auto`: 0% active on healthy 6 GB / 8 GB+ GPUs (`demoted < 32 MiB`); engages ONLY when
///   Windows is actively demoting `>= 32 MiB` (Win11 WDDM or Win10 PDH `strayed`) OR on a 4 GB card
///   whose local VRAM headroom drops below `256 MiB`.
fn should_spill_l0_with(mode: SpillMode, is_4gb: bool, demoted: u64, mem: Option<[u64; 2]>, ram_ok: bool) -> bool {
    if !ram_ok {
        return false;
    }
    match mode {
        SpillMode::Off => false,
        SpillMode::ForceOn => true,
        SpillMode::Auto => {
            if demoted >= SPILL_DEMOTE_ENGAGE {
                return true;
            }
            if is_4gb && let Some([used, room]) = mem && room > 0 {
                return used.saturating_add(SPILL_HEADROOM_4GB) > room;
            }
            false
        }
    }
}

/// Kill-switch: `LARP_SPACE_COMPACT=0|off|false|no` disables cold compaction completely.
pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("LARP_SPACE_COMPACT")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        if !on {
            tracing::info!("PC renderer: space cold compaction disabled (LARP_SPACE_COMPACT=0)");
        }
        on
    })
}

/// Snapshot of a heap's active granule write-stamps to verify coldness across frames.
struct ColdStamp {
    /// Combined digest `(count, xor_sum, add_sum)` of `(tile, granule, written_count)` for all active tiles.
    digest: (u32, u64, u64),
    since_frame: u64,
    since_time: Instant,
}

#[derive(Default)]
struct Book {
    /// Per-heap coldness tracking (`heap_idx -> ColdStamp`).
    stamps: HashMap<u32, ColdStamp>,
    /// Per-heap backoff deadline (`heap_idx -> skip until`).
    cooldown: HashMap<u32, Instant>,
    /// Last round execution timestamp & frame number.
    last_round: Option<Instant>,
    last_frame: u64,
}

/// Compaction state & telemetry embedded in [`Space`].
#[derive(Default)]
pub(super) struct State {
    book: Mutex<Book>,
    pub(super) moved_tiles: AtomicU64,
    pub(super) heaps_drained: AtomicU64,
    pub(super) aborted: AtomicU64,
    pub(super) skipped_gpu: AtomicU64,
    pub(super) skipped_hot: AtomicU64,
    pub(super) failed_copies: AtomicU64,
    pub(super) l0_spilled_tiles: AtomicU64,
    pub(super) l0_heaps_drained: AtomicU64,
}

/// One planned tile relocation before GPU copy.
struct PlannedTile {
    granule: u64,
    src_tile: u32,
    dst_heap: u32,
    dst_tile: u32,
    written_before: u32,
}

/// Outcome of a single compaction attempt (used by background pacing and unit tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Idle,
    Drained { heap: u32, moved: usize, half_before: usize },
    Partial { heap: u32, moved: usize, aborted: usize },
    Skipped,
}

/// Computes the per-round heap cap (`2` normal, `4` when `half_before >= 48`).
#[inline]
fn round_heap_cap(half_before: usize) -> usize {
    if half_before >= BURST_HALF_THRESHOLD { HEAPS_PER_ROUND_BURST } else { HEAPS_PER_ROUND }
}

/// Policy knobs for [`Space::compact_one`] (production uses conservative defaults; tests may run deterministically).
#[derive(Clone, Copy)]
pub(super) struct Policy {
    pub(super) cold_frames: u64,
    pub(super) cold_age: Duration,
    pub(super) min_half_heaps: usize,
    pub(super) only_streamed: bool,
    pub(super) respect_cooldown: bool,
}

impl Policy {
    fn for_tier(is_4gb: bool, tight: bool) -> Self {
        let min_half_heaps = if is_4gb {
            MIN_HALF_4GB
        } else if tight {
            MIN_HALF_TIGHT
        } else {
            MIN_HALF_WIDE
        };
        Self {
            cold_frames: COLD_FRAMES,
            cold_age: COLD_AGE,
            min_half_heaps,
            only_streamed: crate::system::streamed::is_active(),
            respect_cooldown: true,
        }
    }

    fn production(tight: bool) -> Self {
        Self::for_tier(card::is_4gb(), tight)
    }
}

/// Policy knobs for [`Space::spill_l0_one`] (cold streamed VRAM -> system RAM `L0`).
#[derive(Clone, Copy)]
pub(super) struct SpillPolicy {
    pub(super) cold_frames: u64,
    pub(super) cold_age: Duration,
    pub(super) max_l0_bytes: u64,
    pub(super) only_streamed: bool,
    pub(super) respect_cooldown: bool,
    pub(super) check_system_ram: bool,
}

impl SpillPolicy {
    fn production(is_4gb: bool) -> Self {
        Self {
            cold_frames: SPILL_COLD_FRAMES,
            cold_age: SPILL_COLD_AGE,
            max_l0_bytes: if is_4gb { MAX_L0_SPILL_4GB } else { MAX_L0_SPILL_EMERGENCY },
            only_streamed: crate::system::streamed::is_active(),
            respect_cooldown: true,
            check_system_ram: true,
        }
    }
}

impl Space {
    /// Returns the `by_card` GPU-write bitmask for granule `g` (`0` = never GPU-written since backed).
    #[inline]
    fn by_card_of(&self, g: u64) -> u64 {
        self.part(g / PER).map_or(0, |p| p.by_card[(g % PER) as usize].load(Acquire))
    }

    /// Returns the `written` generation counter for granule `g`.
    #[inline]
    fn written_of(&self, g: u64) -> u32 {
        self.part(g / PER).map_or(0, |p| p.written[(g % PER) as usize].load(Acquire))
    }

    /// Updates `Part::granules[g]` to `new_cpu` during an atomic compaction commit, bumping `given` and `written`
    /// so `unchanged.rs::only_ours()` and `kept.rs::stamp()` observe the relocation cleanly without touching `by_card`.
    fn relocate_granule(&self, g: u64, new_cpu: usize) {
        let p = self.part_of(g / PER);
        let idx = (g % PER) as usize;
        p.given[idx].fetch_add(1, Release);
        p.granules[idx].store(new_cpu, Release);
        p.written[idx].fetch_add(1, Release);
    }

    /// Verifies that granule `g` at `(src_heap, src_tile)` satisfies every safety invariant for cold relocation.
    fn tile_is_safe(&self, b: &Backing, g: u64, src_heap: u32, src_tile: u32) -> bool {
        b.places.get(&g) == Some(&(src_heap, src_tile))
            && b.held.get(&g).copied().unwrap_or(0) > 0
            && !b.left.contains_key(&g)
            && !b.copied.contains(&g)
            && !b.turns.contains(g)
            && self.shown_at(g) == 0
            && self.by_card_of(g) == 0
    }

    /// Background compaction step called from [`Space::round`] on the `pc-memory` worker thread.
    pub(super) fn compact_background(&self) {
        if !enabled() {
            return;
        }
        let now_frame = self.frame.load(Relaxed);
        let now_time = Instant::now();
        {
            let mut book = self.compact.book.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(last) = book.last_round
                && now_time.saturating_duration_since(last) < POLL_INTERVAL
            {
                return;
            }
            // Do not churn while the game is paused / loading with zero frame progress.
            if now_frame == book.last_frame {
                book.last_round = Some(now_time);
                return;
            }
            book.last_round = Some(now_time);
            book.last_frame = now_frame;
        }
        let policy = Policy::production(self.heap_bytes <= HEAP_TIGHT);
        let mut max_heaps = HEAPS_PER_ROUND;
        let mut done_heaps = 0usize;
        let mut moved_tiles = 0usize;
        while done_heaps < max_heaps && moved_tiles < MAX_TILES_PER_ROUND {
            match self.compact_one(policy) {
                Ok(Outcome::Drained { moved, half_before, .. }) => {
                    done_heaps += 1;
                    moved_tiles += moved;
                    max_heaps = max_heaps.max(round_heap_cap(half_before));
                }
                Ok(Outcome::Partial { .. } | Outcome::Skipped | Outcome::Idle) => break,
                Err(why) => {
                    self.compact.failed_copies.fetch_add(1, Relaxed);
                    tracing::warn!(why, "PC renderer: space cold compaction copy failed; skipping round");
                    break;
                }
            }
        }
        // Layer 3 VRAM defense: gently spill at most 1 cold streamed heap (2 MiB) per 500 ms poll into system RAM (`L0`)
        // ONLY when 4 GB headroom < 256 MiB or Windows is actively demoting >= 32 MiB (or forced for A/B testing).
        let mode = spill_mode();
        if mode != SpillMode::Off {
            let is_4gb = card::is_4gb();
            let demoted = crate::render::governor::demoted_bytes();
            let mem = card::memory_used();
            let ram_ok = crate::render::limit::ordinary_has(SPILL_MIN_RAM_PROBE);
            if should_spill_l0_with(mode, is_4gb, demoted, mem, ram_ok) {
                if let Err(why) = self.spill_l0_one(SpillPolicy::production(is_4gb)) {
                    self.compact.failed_copies.fetch_add(1, Relaxed);
                    tracing::warn!(why, "PC renderer: space L0 cold spill failed; skipping round");
                }
            }
        }
    }

    /// Attempts to compact at most one sparse cold heap using the 3-phase safe protocol:
    /// Plan (reserve dst tiles, drain-lock src heap) -> GPU Copy (unlocked) -> Atomic Re-Check & Commit.
    pub(super) fn compact_one(&self, policy: Policy) -> Result<Outcome, String> {
        let tiles_per_heap = (self.heap_bytes / GRANULE) as u32;
        let max_used = tiles_per_heap / 2;
        if max_used == 0 {
            return Ok(Outcome::Idle);
        }
        let now_frame = self.frame.load(Relaxed);
        let now_time = Instant::now();

        // -------------------------------------------------------------------
        // Phase 1: Plan under `backing` lock (no GPU work while locked).
        // -------------------------------------------------------------------
        let plan = {
            let mut b = self.lock();
            let mut book = self.compact.book.lock().unwrap_or_else(|e| e.into_inner());
            // Prune cooldown/stamp entries for heaps that are gone or vacant.
            book.stamps.retain(|&idx, _| b.heaps.get(idx as usize).is_some_and(|t| t.heap.is_some() && !t.shows.is_empty() && t.used > 0));
            book.cooldown.retain(|_, until| *until > now_time);

            let mut half_count = 0usize;
            let mut candidates: Vec<(u32, u32, bool)> = Vec::new();
            for (i, t) in b.heaps.iter().enumerate() {
                if t.heap.is_none() || t.shows.is_empty() || t.draining || t.retiring_mask != 0 || t.l0 {
                    continue;
                }
                if policy.only_streamed && !t.streamed {
                    continue;
                }
                if t.used > 0 && t.used <= max_used {
                    half_count += 1;
                    let idx = i as u32;
                    if policy.respect_cooldown && book.cooldown.get(&idx).is_some_and(|&until| until > now_time) {
                        continue;
                    }
                    candidates.push((t.used, idx, t.streamed));
                }
            }
            if half_count < policy.min_half_heaps || candidates.is_empty() {
                return Ok(Outcome::Idle);
            }
            // Pick the sparsest eligible heap first (fewest tiles to copy per 2 MiB reclaimed).
            candidates.sort_unstable_by_key(|&(used, idx, _)| (used, idx));

            let mut chosen = None;
            for (used, src_heap, streamed) in candidates {
                let cls = usize::from(streamed);
                // Never force a new heap allocation for compaction; keep a modest reserve in `free[cls]`.
                let free_other = b.free[cls].free_count_except(src_heap);
                if free_other < used as usize {
                    continue;
                }

                // Inspect every live tile in `src_heap` via the O(32) reverse map.
                let mut active: Vec<(u32, u64, u32)> = Vec::with_capacity(used as usize);
                let mut has_gpu_write = false;
                let mut ineligible = false;
                let mut xor_sum = 0u64;
                let mut add_sum = 0u64;
                for (tile_idx, slot) in b.heaps[src_heap as usize].granules.iter().enumerate() {
                    let Some(g) = *slot else { continue };
                    if !self.tile_is_safe(&b, g, src_heap, tile_idx as u32) {
                        if self.by_card_of(g) != 0 {
                            has_gpu_write = true;
                        }
                        ineligible = true;
                        break;
                    }
                    let w = self.written_of(g);
                    let mix = g.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(w) ^ (u64::from(tile_idx as u32) << 48);
                    xor_sum ^= mix;
                    add_sum = add_sum.wrapping_add(mix);
                    active.push((tile_idx as u32, g, w));
                }

                if ineligible || active.is_empty() || active.len() != used as usize {
                    if has_gpu_write {
                        self.compact.skipped_gpu.fetch_add(1, Relaxed);
                    }
                    book.cooldown.insert(src_heap, now_time + SKIP_COOLDOWN);
                    book.stamps.remove(&src_heap);
                    continue;
                }

                let digest = (active.len() as u32, xor_sum, add_sum);
                if policy.cold_frames > 0 || !policy.cold_age.is_zero() {
                    let stamp = book.stamps.entry(src_heap).or_insert(ColdStamp {
                        digest,
                        since_frame: now_frame,
                        since_time: now_time,
                    });
                    if stamp.digest != digest {
                        *stamp = ColdStamp { digest, since_frame: now_frame, since_time: now_time };
                        self.compact.skipped_hot.fetch_add(1, Relaxed);
                        continue;
                    }
                    if now_frame.saturating_sub(stamp.since_frame) < policy.cold_frames
                        || now_time.saturating_duration_since(stamp.since_time) < policy.cold_age
                    {
                        self.compact.skipped_hot.fetch_add(1, Relaxed);
                        continue;
                    }
                }

                // Reserve exclusive destination tiles in other heaps & pin them (`dst.used += 1`) so they cannot go empty during Phase 2.
                // Drain-lock `src_heap` by removing it from `b.free[cls]` so `back_locked` cannot place new tiles in it mid-drain.
                b.free[cls].drop_heap(src_heap);
                b.heaps[src_heap as usize].draining = true;

                let src_whole = b.heaps[src_heap as usize].there()._whole.clone();
                let mut planned = Vec::with_capacity(active.len());
                let mut copy_ops = Vec::with_capacity(active.len());
                let mut ok = true;
                for (src_tile, granule, written_before) in active {
                    let Some((dst_heap, dst_tile)) = b.free[cls].pop_fullest_except(src_heap) else {
                        ok = false;
                        break;
                    };
                    debug_assert_ne!(dst_heap, src_heap);
                    b.heaps[dst_heap as usize].used += 1;
                    let dst_whole = b.heaps[dst_heap as usize].there()._whole.clone();
                    copy_ops.push(CopyOp {
                        dst: dst_whole,
                        dst_offset: u64::from(dst_tile) * GRANULE,
                        src: src_whole.clone(),
                        src_offset: u64::from(src_tile) * GRANULE,
                        bytes: GRANULE,
                    });
                    planned.push(PlannedTile { granule, src_tile, dst_heap, dst_tile, written_before });
                }

                if !ok {
                    // Roll back every reservation cleanly.
                    for p in planned {
                        self.release_reserved_dst(&mut b, cls, p.dst_heap, p.dst_tile, now_frame);
                    }
                    self.restore_src_heap(&mut b, cls, src_heap);
                    book.cooldown.insert(src_heap, now_time + SKIP_COOLDOWN);
                    continue;
                }

                book.cooldown.insert(src_heap, now_time + DRAIN_COOLDOWN);
                book.stamps.remove(&src_heap);
                chosen = Some((src_heap, cls, half_count, planned, copy_ops));
                break;
            }
            chosen
        };

        let Some((src_heap, cls, half_before, planned, copy_ops)) = plan else {
            return Ok(Outcome::Skipped);
        };

        // -------------------------------------------------------------------
        // Phase 2: GPU Copy on Mapper's Copy Queue (OUTSIDE all locks).
        // Wait for copy completion before committing so new CPU pointers never race with GPU copy writes.
        // -------------------------------------------------------------------
        let copy_result = self.mapper.copy_tiles(&self.device, &copy_ops);
        let copy_fence = match copy_result {
            Ok(v) => {
                self.mapper.wait_value(v);
                v
            }
            Err(why) => {
                let mut b = self.lock();
                let frame = self.frame.load(Relaxed);
                for p in planned {
                    self.release_reserved_dst(&mut b, cls, p.dst_heap, p.dst_tile, frame);
                }
                self.restore_src_heap(&mut b, cls, src_heap);
                return Err(why);
            }
        };
        let _ = copy_fence;
        // Drop COM refs held by `copy_ops` now that the copy fence has completed.
        drop(copy_ops);

        // -------------------------------------------------------------------
        // Phase 3: Atomic Re-Check & Commit under `backing` -> `io_lock.write()`.
        // -------------------------------------------------------------------
        let mut b = self.lock();
        let commit_frame = self.frame.load(Relaxed);
        let mut runs = Runs::default();
        let mut moved = 0usize;
        let mut aborted = 0usize;
        let mut newly_retiring: Vec<(u32, u32)> = Vec::new();

        {
            let _io = self.io_lock.write().unwrap_or_else(|e| e.into_inner());
            for p in &planned {
                let still_valid = self.tile_is_safe(&b, p.granule, src_heap, p.src_tile)
                    && self.written_of(p.granule) == p.written_before
                    && b.heaps[p.dst_heap as usize].heap.is_some();
                if !still_valid {
                    aborted += 1;
                    self.release_reserved_dst(&mut b, cls, p.dst_heap, p.dst_tile, commit_frame);
                    continue;
                }

                let dst_tile = (p.dst_heap, p.dst_tile);
                let g = p.granule;
                b.places.insert(g, dst_tile);
                b.heaps[p.dst_heap as usize].granules[p.dst_tile as usize] = Some(g);
                b.heaps[src_heap as usize].granules[p.src_tile as usize] = None;
                b.heaps[src_heap as usize].retiring_mask |= 1u64 << p.src_tile;
                newly_retiring.push((src_heap, p.src_tile));

                // Remap ALL GPU aliases for granule `g`:
                // 1. Primary window.
                runs.add(g / PER, 0, (g % PER) as u32, dst_tile);
                // 2. Over-seam previous window (`also_before`).
                if self.also_before(g) && g >= PER {
                    let before = g / PER - 1;
                    runs.add(before, 0, (g - before * PER) as u32, dst_tile);
                }
                // 3. Low `< 2 GiB` second address alias (`Second::at`).
                if let Some(second) = &b.second {
                    for &n in second.at.get(&g).into_iter().flatten() {
                        runs.add(second.from / STEP, 0, (second.from % STEP / GRANULE) as u32 + n, dst_tile);
                    }
                }
                // 4. 12-byte texel shifted windows (`seen_earlier`).
                for (step, earlier, to) in self.seen_earlier(g) {
                    runs.add(step, earlier, to, dst_tile);
                }

                // Atomically publish the new CPU ReBAR pointer under `io_lock.write()`.
                let new_cpu = b.heaps[p.dst_heap as usize].there().cpu + p.dst_tile as usize * GRANULE as usize;
                self.relocate_granule(g, new_cpu);
                moved += 1;
            }

            if !runs.0.is_empty()
                && let Err(why) = self.map(&mut b, runs.0)
            {
                // Window already exists for every mapped granule, so `self.map` cannot fail in practice; log defensively.
                tracing::warn!(why, "PC renderer: space compaction tile remap failed");
            }
        }

        if !newly_retiring.is_empty() {
            let remap_sent = self.mapper.sent();
            for (h, t) in newly_retiring {
                b.retiring.push_back((commit_frame, remap_sent, h, t));
            }
        }

        // Check whether any active tile remains in `src_heap` (excluding tiles currently retiring).
        let still_active = b.heaps[src_heap as usize].granules.iter().any(Option::is_some);
        if still_active {
            // Partial abort: un-drain `src_heap` and return only genuinely free (non-active, non-retiring) tiles.
            self.restore_src_heap(&mut b, cls, src_heap);
            self.compact.book.lock().unwrap_or_else(|e| e.into_inner()).cooldown.insert(src_heap, Instant::now() + SKIP_COOLDOWN);
        }

        if moved > 0 {
            self.compact.moved_tiles.fetch_add(moved as u64, Relaxed);
        }
        if aborted > 0 {
            self.compact.aborted.fetch_add(aborted as u64, Relaxed);
        }
        if !still_active && moved > 0 {
            self.compact.heaps_drained.fetch_add(1, Relaxed);
            Ok(Outcome::Drained { heap: src_heap, moved, half_before })
        } else {
            Ok(Outcome::Partial { heap: src_heap, moved, aborted })
        }
    }

    /// Safely spills at most one cold `streamed` VRAM heap into system RAM (`MEMORY_POOL_L0`) using the
    /// exact 3-phase safe protocol (Plan -> CopyBufferRegion unlocked -> Atomic Re-Check & Commit + 4-alias remap).
    /// Guarantees `l0` heaps stay segregated in `Backing::l0_free` and never mix with VRAM `Backing::free`.
    pub(super) fn spill_l0_one(&self, policy: SpillPolicy) -> Result<Outcome, String> {
        let now_frame = self.frame.load(Relaxed);
        let now_time = Instant::now();

        // Phase 0: Check whether `l0_free` needs a fresh L0 heap BEFORE locking for Phase 1.
        // We allocate outside `backing` lock to avoid blocking hot `back_locked` callers.
        let need_l0_heap = {
            let b = self.lock();
            let tiles_per_heap = (self.heap_bytes / GRANULE) as usize;
            let l0_now = self.counts.l0_heaps.load(Relaxed);
            b.l0_free.len() < tiles_per_heap && l0_now.saturating_add(self.heap_bytes) <= policy.max_l0_bytes
        };
        if need_l0_heap {
            if policy.check_system_ram && !crate::render::limit::ordinary_has(self.heap_bytes) {
                return Ok(Outcome::Idle);
            }
            let heap = self.heap_l0_spill(self.heap_bytes)?;
            let mut b = self.lock();
            self.deal_l0(&mut b, heap);
        }

        // -------------------------------------------------------------------
        // Phase 1: Plan under `backing` lock (no GPU work while locked).
        // -------------------------------------------------------------------
        let plan = {
            let mut b = self.lock();
            let mut book = self.compact.book.lock().unwrap_or_else(|e| e.into_inner());
            book.stamps.retain(|&idx, _| b.heaps.get(idx as usize).is_some_and(|t| t.heap.is_some() && !t.shows.is_empty() && t.used > 0 && !t.l0));
            book.cooldown.retain(|_, until| *until > now_time);

            let free_l0 = b.l0_free.len();
            if free_l0 == 0 {
                return Ok(Outcome::Idle);
            }

            let mut candidates: Vec<(u32, u32, bool)> = Vec::new();
            for (i, t) in b.heaps.iter().enumerate() {
                if t.heap.is_none() || t.shows.is_empty() || t.draining || t.retiring_mask != 0 || t.l0 || t.used == 0 {
                    continue;
                }
                if policy.only_streamed && !t.streamed {
                    continue;
                }
                if (t.used as usize) > free_l0 {
                    continue;
                }
                let idx = i as u32;
                if policy.respect_cooldown && book.cooldown.get(&idx).is_some_and(|&until| until > now_time) {
                    continue;
                }
                candidates.push((t.used, idx, t.streamed));
            }
            if candidates.is_empty() {
                return Ok(Outcome::Idle);
            }
            // Prefer oldest cold stamp first (or fewest tiles on tie) so coldest buffers spill first with minimal copy cost.
            candidates.sort_unstable_by_key(|&(used, idx, _)| {
                let age_key = book.stamps.get(&idx).map_or(u64::MAX, |s| s.since_frame);
                (age_key, used, idx)
            });

            let mut chosen = None;
            for (used, src_heap, streamed) in candidates {
                let cls = usize::from(streamed);
                let mut active: Vec<(u32, u64, u32)> = Vec::with_capacity(used as usize);
                let mut has_gpu_write = false;
                let mut ineligible = false;
                let mut xor_sum = 0u64;
                let mut add_sum = 0u64;
                for (tile_idx, slot) in b.heaps[src_heap as usize].granules.iter().enumerate() {
                    let Some(g) = *slot else { continue };
                    if !self.tile_is_safe(&b, g, src_heap, tile_idx as u32) {
                        if self.by_card_of(g) != 0 {
                            has_gpu_write = true;
                        }
                        ineligible = true;
                        break;
                    }
                    let w = self.written_of(g);
                    let mix = g.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(w) ^ (u64::from(tile_idx as u32) << 48);
                    xor_sum ^= mix;
                    add_sum = add_sum.wrapping_add(mix);
                    active.push((tile_idx as u32, g, w));
                }

                if ineligible || active.is_empty() || active.len() != used as usize {
                    if has_gpu_write {
                        self.compact.skipped_gpu.fetch_add(1, Relaxed);
                    }
                    book.cooldown.insert(src_heap, now_time + SKIP_COOLDOWN);
                    book.stamps.remove(&src_heap);
                    continue;
                }

                let digest = (active.len() as u32, xor_sum, add_sum);
                if policy.cold_frames > 0 || !policy.cold_age.is_zero() {
                    let stamp = book.stamps.entry(src_heap).or_insert(ColdStamp {
                        digest,
                        since_frame: now_frame,
                        since_time: now_time,
                    });
                    if stamp.digest != digest {
                        *stamp = ColdStamp { digest, since_frame: now_frame, since_time: now_time };
                        self.compact.skipped_hot.fetch_add(1, Relaxed);
                        continue;
                    }
                    if now_frame.saturating_sub(stamp.since_frame) < policy.cold_frames
                        || now_time.saturating_duration_since(stamp.since_time) < policy.cold_age
                    {
                        self.compact.skipped_hot.fetch_add(1, Relaxed);
                        continue;
                    }
                }

                // Drain-lock `src_heap` from VRAM `b.free[cls]` and reserve `dst` tiles exclusively from `b.l0_free`.
                b.free[cls].drop_heap(src_heap);
                b.heaps[src_heap as usize].draining = true;

                let src_whole = b.heaps[src_heap as usize].there()._whole.clone();
                let mut planned = Vec::with_capacity(active.len());
                let mut copy_ops = Vec::with_capacity(active.len());
                let mut ok = true;
                for (src_tile, granule, written_before) in active {
                    let Some((dst_heap, dst_tile)) = b.l0_free.pop_fullest() else {
                        ok = false;
                        break;
                    };
                    debug_assert!(b.heaps[dst_heap as usize].l0);
                    debug_assert_ne!(dst_heap, src_heap);
                    b.heaps[dst_heap as usize].used += 1;
                    let dst_whole = b.heaps[dst_heap as usize].there()._whole.clone();
                    copy_ops.push(CopyOp {
                        dst: dst_whole,
                        dst_offset: u64::from(dst_tile) * GRANULE,
                        src: src_whole.clone(),
                        src_offset: u64::from(src_tile) * GRANULE,
                        bytes: GRANULE,
                    });
                    planned.push(PlannedTile { granule, src_tile, dst_heap, dst_tile, written_before });
                }

                if !ok {
                    for p in planned {
                        self.release_reserved_dst(&mut b, cls, p.dst_heap, p.dst_tile, now_frame);
                    }
                    self.restore_src_heap(&mut b, cls, src_heap);
                    book.cooldown.insert(src_heap, now_time + SKIP_COOLDOWN);
                    continue;
                }

                book.cooldown.insert(src_heap, now_time + DRAIN_COOLDOWN);
                book.stamps.remove(&src_heap);
                chosen = Some((src_heap, cls, planned, copy_ops));
                break;
            }
            chosen
        };

        let Some((src_heap, cls, planned, copy_ops)) = plan else {
            return Ok(Outcome::Skipped);
        };

        // -------------------------------------------------------------------
        // Phase 2: GPU Copy VRAM -> L0 on Mapper's Copy Queue (OUTSIDE all locks).
        // -------------------------------------------------------------------
        let copy_result = self.mapper.copy_tiles(&self.device, &copy_ops);
        match copy_result {
            Ok(v) => self.mapper.wait_value(v),
            Err(why) => {
                let mut b = self.lock();
                let frame = self.frame.load(Relaxed);
                for p in planned {
                    self.release_reserved_dst(&mut b, cls, p.dst_heap, p.dst_tile, frame);
                }
                self.restore_src_heap(&mut b, cls, src_heap);
                return Err(why);
            }
        }
        drop(copy_ops);

        // -------------------------------------------------------------------
        // Phase 3: Atomic Re-Check & Commit under `backing` -> `io_lock.write()`.
        // -------------------------------------------------------------------
        let mut b = self.lock();
        let commit_frame = self.frame.load(Relaxed);
        let mut runs = Runs::default();
        let mut moved = 0usize;
        let mut aborted = 0usize;
        let mut newly_retiring: Vec<(u32, u32)> = Vec::new();

        {
            let _io = self.io_lock.write().unwrap_or_else(|e| e.into_inner());
            for p in &planned {
                let still_valid = self.tile_is_safe(&b, p.granule, src_heap, p.src_tile)
                    && self.written_of(p.granule) == p.written_before
                    && b.heaps[p.dst_heap as usize].heap.is_some();
                if !still_valid {
                    aborted += 1;
                    self.release_reserved_dst(&mut b, cls, p.dst_heap, p.dst_tile, commit_frame);
                    continue;
                }

                let dst_tile = (p.dst_heap, p.dst_tile);
                let g = p.granule;
                b.places.insert(g, dst_tile);
                b.heaps[p.dst_heap as usize].granules[p.dst_tile as usize] = Some(g);
                b.heaps[src_heap as usize].granules[p.src_tile as usize] = None;
                b.heaps[src_heap as usize].retiring_mask |= 1u64 << p.src_tile;
                newly_retiring.push((src_heap, p.src_tile));

                // Remap ALL 4 GPU aliases for granule `g`.
                runs.add(g / PER, 0, (g % PER) as u32, dst_tile);
                if self.also_before(g) && g >= PER {
                    let before = g / PER - 1;
                    runs.add(before, 0, (g - before * PER) as u32, dst_tile);
                }
                if let Some(second) = &b.second {
                    for &n in second.at.get(&g).into_iter().flatten() {
                        runs.add(second.from / STEP, 0, (second.from % STEP / GRANULE) as u32 + n, dst_tile);
                    }
                }
                for (step, earlier, to) in self.seen_earlier(g) {
                    runs.add(step, earlier, to, dst_tile);
                }

                let new_cpu = b.heaps[p.dst_heap as usize].there().cpu + p.dst_tile as usize * GRANULE as usize;
                self.relocate_granule(g, new_cpu);
                moved += 1;
            }

            if !runs.0.is_empty()
                && let Err(why) = self.map(&mut b, runs.0)
            {
                tracing::warn!(why, "PC renderer: space L0 spill tile remap failed");
            }
        }

        if !newly_retiring.is_empty() {
            let remap_sent = self.mapper.sent();
            for (h, t) in newly_retiring {
                b.retiring.push_back((commit_frame, remap_sent, h, t));
            }
        }

        let still_active = b.heaps[src_heap as usize].granules.iter().any(Option::is_some);
        if still_active {
            self.restore_src_heap(&mut b, cls, src_heap);
            self.compact.book.lock().unwrap_or_else(|e| e.into_inner()).cooldown.insert(src_heap, Instant::now() + SKIP_COOLDOWN);
        }

        if moved > 0 {
            self.compact.l0_spilled_tiles.fetch_add(moved as u64, Relaxed);
        }
        if aborted > 0 {
            self.compact.aborted.fetch_add(aborted as u64, Relaxed);
        }
        if !still_active && moved > 0 {
            self.compact.l0_heaps_drained.fetch_add(1, Relaxed);
            Ok(Outcome::Drained { heap: src_heap, moved, half_before: 0 })
        } else {
            Ok(Outcome::Partial { heap: src_heap, moved, aborted })
        }
    }

    /// Returns a reserved destination tile to `b.l0_free` (if `l0`) or `b.free[cls]` and decrements `dst_heap.used`.
    fn release_reserved_dst(&self, b: &mut Backing, cls: usize, dst_heap: u32, dst_tile: u32, now: u64) {
        let (is_l0, empty_now, draining) = {
            let heap = &mut b.heaps[dst_heap as usize];
            heap.used -= 1;
            (heap.l0, heap.used == 0, heap.draining)
        };
        if empty_now {
            if is_l0 {
                b.empty.push_front((now, dst_heap, Instant::now()));
            } else {
                b.empty.push_back((now, dst_heap, Instant::now()));
            }
        }
        if !draining {
            if is_l0 {
                b.l0_free.insert((dst_heap, dst_tile));
            } else {
                b.free[cls].insert((dst_heap, dst_tile));
            }
        }
    }

    /// Clears `draining` on `src_heap` and returns only tiles that are neither active nor retiring to `b.free[cls]`.
    fn restore_src_heap(&self, b: &mut Backing, cls: usize, src_heap: u32) {
        let heap = &mut b.heaps[src_heap as usize];
        debug_assert!(!heap.l0, "L0 heaps are never compacted or spilled as sources");
        heap.draining = false;
        let mut free_mask = 0u64;
        for (idx, slot) in heap.granules.iter().enumerate() {
            if slot.is_none() && (heap.retiring_mask & (1u64 << idx)) == 0 {
                free_mask |= 1u64 << idx;
            }
        }
        b.free[cls].restore_heap_tiles(src_heap, free_mask);
    }

    /// Releases source tiles whose GPU remap + [`FRAMES`] safety window have completed.
    pub(super) fn retire_compacted(&self, b: &mut Backing, now: u64) {
        if b.retiring.is_empty() {
            return;
        }
        let done = self.mapper.done();
        while let Some(&(since, sent, heap_idx, tile)) = b.retiring.front()
            && since + FRAMES <= now
            && sent <= done
        {
            b.retiring.pop_front();
            let (cls, is_l0, empty_now, draining) = {
                let heap = &mut b.heaps[heap_idx as usize];
                debug_assert!(heap.retiring_mask & (1u64 << tile) != 0);
                heap.retiring_mask &= !(1u64 << tile);
                heap.used -= 1;
                (usize::from(heap.streamed), heap.l0, heap.used == 0, heap.draining)
            };
            if empty_now {
                if draining || is_l0 {
                    b.empty.push_front((now, heap_idx, Instant::now()));
                } else {
                    b.empty.push_back((now, heap_idx, Instant::now()));
                }
            }
            if !draining {
                if is_l0 {
                    b.l0_free.insert((heap_idx, tile));
                } else {
                    b.free[cls].insert((heap_idx, tile));
                }
            }
        }
    }

    /// Formats compaction & L0 spill telemetry for [`Space::line`].
    pub(super) fn compact_line(&self) -> String {
        let c = &self.compact;
        let tiles = c.moved_tiles.load(Relaxed);
        let drained = c.heaps_drained.load(Relaxed);
        let aborted = c.aborted.load(Relaxed);
        let skip_gpu = c.skipped_gpu.load(Relaxed);
        let skip_hot = c.skipped_hot.load(Relaxed);
        let l0_tiles = c.l0_spilled_tiles.load(Relaxed);
        let l0_drained = c.l0_heaps_drained.load(Relaxed);
        let l0_now = self.counts.l0_heaps.load(Relaxed) >> 20;
        let l0_peak = self.counts.l0_heaps_most.load(Relaxed) >> 20;
        let l0_part = if l0_tiles > 0 || l0_now > 0 {
            format!(
                "; spill_l0: {l0_tiles} tiles ({} MiB) moved, {l0_drained} VRAM heaps drained, {l0_now} MiB L0 live (peak {l0_peak} MiB)",
                (l0_tiles * GRANULE) >> 20
            )
        } else {
            String::new()
        };
        format!(
            "; compact: {tiles} tiles ({} MiB) moved, {drained} heaps drained, {aborted} aborted, {skip_gpu} gpu-written/{skip_hot} hot skipped{l0_part}",
            (tiles * GRANULE) >> 20
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::render::testgpu::Gpu;
    use super::*;

    fn test_policy() -> Policy {
        Policy {
            cold_frames: 0,
            cold_age: Duration::ZERO,
            min_half_heaps: 1,
            only_streamed: false,
            respect_cooldown: false,
        }
    }

    /// Helper: fills a 64 KiB buffer at `address` with deterministic per-dword pattern derived from `seed`.
    fn fill_pattern(space: &Space, address: u64, seed: u32) {
        let words: Vec<u32> = (0..(GRANULE / 4) as u32).map(|i| seed.wrapping_mul(0x0101_0101) ^ i.wrapping_mul(0x9E37_79B9)).collect();
        // SAFETY: slice covers `GRANULE` valid bytes.
        unsafe { space.write(address, words.as_ptr().cast(), GRANULE) }.expect("write pattern");
    }

    /// Helper: verifies both CPU `space.read()` and GPU `gpu.read_buffer()` match `seed` bit-for-bit.
    fn assert_pattern_cpu_and_gpu(gpu: &Gpu, space: &Space, address: u64, seed: u32) {
        let mut cpu_buf = vec![0u32; (GRANULE / 4) as usize];
        // SAFETY: `cpu_buf` holds `GRANULE` bytes.
        assert!(unsafe { space.read(address, cpu_buf.as_mut_ptr().cast(), GRANULE) }, "cpu read failed at {address:#x}");
        let (buf, off) = space.place(address).expect("gpu place");
        let gpu_bytes = gpu.read_buffer(buf, off, GRANULE);
        let gpu_buf: &[u32] = bytemuck_u32(&gpu_bytes);
        for i in 0..(GRANULE / 4) as usize {
            let expected = seed.wrapping_mul(0x0101_0101) ^ (i as u32).wrapping_mul(0x9E37_79B9);
            assert_eq!(cpu_buf[i], expected, "CPU mismatch at {address:#x} dword {i}");
            assert_eq!(gpu_buf[i], expected, "GPU mismatch at {address:#x} dword {i}");
        }
    }

    fn bytemuck_u32(bytes: &[u8]) -> &[u32] {
        assert!(bytes.len().is_multiple_of(4));
        // SAFETY: `Vec<u8>` from `gpu.read_buffer` is aligned or we copy if unaligned; verify alignment first.
        assert!((bytes.as_ptr() as usize).is_multiple_of(4));
        unsafe { std::slice::from_raw_parts(bytes.as_ptr().cast::<u32>(), bytes.len() / 4) }
    }

    #[test]
    fn cold_compaction_drains_sparse_heaps_and_preserves_all_aliases_bit_exact() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new_with_heap_bytes(&gpu.device, HEAP_TIGHT).expect("space");
        let per_heap = (HEAP_TIGHT / GRANULE) as u64; // 32 tiles per 2 MiB heap

        // Allocate 3 full 2 MiB heaps (96 granules), including one straddling a 2 GiB seam,
        // one with a `< 2 GiB` second address (`short`), and one with a 12-byte texel window (`on_twelve`).
        let base = 4 * STEP - 2 * GRANULE; // crosses seam at 4 * STEP!
        let mut addrs = Vec::new();
        for i in 0..(3 * per_heap) {
            let a = base + i * GRANULE;
            space.hold(a, GRANULE).expect("hold");
            fill_pattern(&space, a, 1000 + i as u32);
            addrs.push(a);
        }
        // Create a `short` alias on one survivor and an `on_twelve` alias on another survivor, plus over-seam coverage.
        let seam_addr = base + GRANULE; // crosses into 4*STEP
        space.hold(seam_addr + 32768, GRANULE).expect("over-seam hold");
        let short_target = addrs[0];
        let short_alias = space.short(short_target, GRANULE);
        let twelve_target = addrs[per_heap as usize]; // heap 1, tile 0
        let twelve_place = space.on_twelve(twelve_target + 4, GRANULE - 4).expect("on_twelve");

        // Free 75% of heaps 0, 1, 2 leaving 8 scattered survivors per heap (all 3 heaps `< 50%` full!).
        let mut survivors = Vec::new();
        for (i, &a) in addrs.iter().enumerate() {
            let in_heap = i % per_heap as usize;
            let keep = in_heap < 8 || a == seam_addr || a == seam_addr + GRANULE || a == short_target || a == twelve_target;
            if keep {
                survivors.push((a, 1000 + i as u32));
            } else {
                space.let_go(a, GRANULE);
            }
        }
        space.let_go(seam_addr + 32768, GRANULE);
        // Advance FRAMES+1 so freed tiles return to `free[0]`.
        for _ in 0..=FRAMES {
            space.frame();
        }

        let heaps_before = space.counts.heaps.load(Relaxed);
        // Compact until no more sparse heaps can be drained.
        let mut drained = 0usize;
        for _ in 0..4 {
            match space.compact_one(test_policy()).expect("compact") {
                Outcome::Drained { .. } => drained += 1,
                _ => break,
            }
        }
        assert!(drained >= 1, "expected at least 1 sparse heap to drain");

        // Flush mappings and verify EVERY survivor is 100% bit-exact on both CPU and GPU,
        // including over-seam, `< 2 GiB` short alias, and 12-byte texel window!
        space.mapper().settle();
        for &(a, seed) in &survivors {
            assert_pattern_cpu_and_gpu(&gpu, &space, a, seed);
        }
        if let Some(sa) = short_alias {
            let (sbuf, soff) = space.place(sa).expect("short place");
            let sbytes = gpu.read_buffer(sbuf, soff, 64);
            let expected0 = 1000u32.wrapping_mul(0x0101_0101);
            assert_eq!(u32::from_le_bytes(sbytes[0..4].try_into().unwrap()), expected0, "short alias mismatch");
        }
        {
            let tbytes = gpu.read_buffer(twelve_place.0, twelve_place.1, 64);
            let expected_dw1 = (1000 + per_heap as u32).wrapping_mul(0x0101_0101) ^ 1u32.wrapping_mul(0x9E37_79B9);
            assert_eq!(u32::from_le_bytes(tbytes[0..4].try_into().unwrap()), expected_dw1, "on_twelve alias mismatch");
        }

        // Advance FRAMES + 2 so retiring tiles release, draining heap empties & returns to OS immediately.
        for _ in 0..=(FRAMES + 2) {
            space.frame();
        }
        space.mapper().settle();
        // Flush `b.gone` without worker thread via another frame tick.
        space.frame();
        let heaps_after = space.counts.heaps.load(Relaxed);
        assert!(heaps_after < heaps_before, "expected VRAM heaps to shrink: before={heaps_before} after={heaps_after}");
        println!("compaction test: heaps {} -> {} MiB | {}", heaps_before >> 20, heaps_after >> 20, space.compact_line());

        // Verify survivors STILL match after old heaps were physically dropped!
        for &(a, seed) in &survivors {
            assert_pattern_cpu_and_gpu(&gpu, &space, a, seed);
        }
        // Clean up.
        for &(a, _) in &survivors {
            space.let_go(a, GRANULE);
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 Debug Layer complaints: {said:?}");
    }

    #[test]
    fn compaction_never_touches_gpu_written_heaps() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new_with_heap_bytes(&gpu.device, HEAP_TIGHT).expect("space");
        let per_heap = (HEAP_TIGHT / GRANULE) as u64;
        let base = 8 * STEP;
        for i in 0..(2 * per_heap) {
            let a = base + i * GRANULE;
            space.hold(a, GRANULE).expect("hold");
            fill_pattern(&space, a, 2000 + i as u32);
        }
        // Mark 1 tile in heap 0 and 1 tile in heap 1 as GPU-written (`by_card != 0`).
        space.card_writes(base, 64);
        space.card_writes(base + per_heap * GRANULE, 64);
        // Free most tiles in both heaps so both are `< 50%` full.
        for i in 4..per_heap {
            space.let_go(base + i * GRANULE, GRANULE);
            space.let_go(base + (per_heap + i) * GRANULE, GRANULE);
        }
        for _ in 0..=FRAMES {
            space.frame();
        }

        let outcome = space.compact_one(test_policy()).expect("compact");
        assert_eq!(outcome, Outcome::Skipped, "GPU-written heaps must never be compacted");
        assert!(space.compact.skipped_gpu.load(Relaxed) >= 2);
        assert_eq!(space.compact.moved_tiles.load(Relaxed), 0);

        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 Debug Layer complaints: {said:?}");
    }

    #[test]
    fn compaction_skips_hot_writes_and_handles_concurrent_writers_without_data_loss() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Arc::new(Space::new_with_heap_bytes(&gpu.device, HEAP_TIGHT).expect("space"));
        let per_heap = (HEAP_TIGHT / GRANULE) as u64;
        let base = 12 * STEP;

        // Allocate 3 heaps, keep 6 survivors per heap.
        let mut survivors = Vec::new();
        for i in 0..(3 * per_heap) {
            let a = base + i * GRANULE;
            space.hold(a, GRANULE).expect("hold");
            fill_pattern(&space, a, 3000 + i as u32);
            if (i % per_heap) < 6 {
                survivors.push((a, 3000 + i as u32));
            } else {
                space.let_go(a, GRANULE);
            }
        }
        for _ in 0..=FRAMES {
            space.frame();
        }

        // First verify cold-frame gating rejects brand-new writes.
        let cold_policy = Policy { cold_frames: 60, cold_age: Duration::ZERO, min_half_heaps: 1, only_streamed: false, respect_cooldown: false };
        assert_eq!(space.compact_one(cold_policy).expect("cold check 1"), Outcome::Skipped);
        assert!(space.compact.skipped_hot.load(Relaxed) >= 1);

        // Now run concurrent CPU writers on the first survivor while compaction runs repeatedly!
        let hot_addr = survivors[0].0;
        let stop = Arc::new(AtomicBool::new(false));
        let writer_space = space.clone();
        let writer_stop = stop.clone();
        let writer = std::thread::spawn(move || {
            let mut seq = 1u32;
            while !writer_stop.load(Relaxed) {
                let block = [seq; 64];
                // SAFETY: 256 valid bytes.
                unsafe { writer_space.write(hot_addr, block.as_ptr().cast(), 256) }.expect("concurrent write");
                seq = seq.wrapping_add(1);
            }
            seq.wrapping_sub(1)
        });

        for _ in 0..12 {
            let _ = space.compact_one(test_policy()).expect("compact under contention");
            space.frame();
        }
        stop.store(true, Relaxed);
        let last_seq = writer.join().expect("writer join");
        space.mapper().settle();

        // The hot survivor MUST contain the exact `last_seq` written by the writer (zero lost writes!),
        // and all cold survivors MUST match their original patterns bit-exact on CPU & GPU!
        let mut got = [0u32; 64];
        // SAFETY: 256 valid bytes.
        assert!(unsafe { space.read(hot_addr, got.as_mut_ptr().cast(), 256) });
        assert_eq!(got, [last_seq; 64], "CPU read lost concurrent write");
        let (buf, off) = space.place(hot_addr).expect("hot place");
        let gpu_bytes = gpu.read_buffer(buf, off, 256);
        assert_eq!(bytemuck_u32(&gpu_bytes), &[last_seq; 64], "GPU read lost concurrent write");

        for &(a, seed) in &survivors[1..] {
            assert_pattern_cpu_and_gpu(&gpu, &space, a, seed);
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 Debug Layer complaints: {said:?}");
    }

    #[test]
    fn compaction_drains_many_sparse_heaps_and_reclaims_real_vram_without_pingpong() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new_with_heap_bytes(&gpu.device, HEAP_TIGHT).expect("space");
        let per_heap = (HEAP_TIGHT / GRANULE) as u64; // 32 tiles per 2 MiB heap
        // Simulate city fragmentation: 24 heaps (48 MiB) populated, then 75% freed scattered -> 24 heaps at 25% full (12 MiB live in 48 MiB).
        let base = 20 * STEP;
        let mut survivors = Vec::new();
        for h in 0..24u64 {
            for t in 0..per_heap {
                let a = base + (h * per_heap + t) * GRANULE;
                space.hold(a, GRANULE).expect("hold");
                if t < 8 {
                    fill_pattern(&space, a, (h as u32) * 100 + t as u32);
                    survivors.push((a, (h as u32) * 100 + t as u32));
                } else {
                    space.let_go(a, GRANULE);
                }
            }
        }
        for _ in 0..=FRAMES {
            space.frame();
        }
        let before_mib = space.counts.heaps.load(Relaxed) >> 20;
        assert_eq!(before_mib, 48, "expected 48 MiB before compaction");

        // Drain sparse heaps into fuller heaps; expect dramatic VRAM drop (48 MiB -> <= 16 MiB).
        let mut rounds = 0usize;
        while let Ok(Outcome::Drained { .. }) = space.compact_one(test_policy()) {
            rounds += 1;
            if rounds >= 24 {
                break;
            }
        }
        assert!(rounds >= 16, "expected >= 16 sparse heaps drained, got {rounds}");

        // Settle GPU mappings and advance FRAMES+2 so retiring tiles release & drained heaps return to OS.
        space.mapper().settle();
        for _ in 0..=(FRAMES + 2) {
            space.frame();
        }
        space.mapper().settle();
        space.frame();

        let after_mib = space.counts.heaps.load(Relaxed) >> 20;
        println!("city-frag compaction: {before_mib} MiB -> {after_mib} MiB (-{} MiB) | {}", before_mib - after_mib, space.compact_line());
        assert!(after_mib <= 18, "expected VRAM <= 18 MiB after compacting 12 MiB live data, got {after_mib} MiB");

        // Verify a sample of survivors across every original heap is 100% bit-exact on CPU & GPU!
        for &(a, seed) in survivors.iter().step_by(4) {
            assert_pattern_cpu_and_gpu(&gpu, &space, a, seed);
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 Debug Layer complaints: {said:?}");
    }

    #[test]
    fn compaction_tier_policy_and_burst_budget_stay_bounded() {
        let p4 = Policy::for_tier(true, true);
        let p6 = Policy::for_tier(false, true);
        let p8 = Policy::for_tier(false, false);
        assert_eq!((p4.min_half_heaps, p6.min_half_heaps, p8.min_half_heaps), (8, 12, 24));
        assert_eq!((p4.cold_frames, p4.cold_age), (60, Duration::from_secs(3)));
        assert_eq!(round_heap_cap(0), 2);
        assert_eq!(round_heap_cap(47), 2);
        assert_eq!(round_heap_cap(48), 4);
        assert_eq!(MAX_TILES_PER_ROUND, 32);
    }

    #[test]
    fn spill_l0_trigger_stays_idle_on_healthy_6gb_and_engages_on_demote_or_tight_4gb() {
        const MIB: u64 = 1 << 20;
        // Healthy 6 GB RTX 4050 (`4920 / 5152 MiB`, `demoted = 0`): MUST stay idle in Auto mode!
        assert!(!should_spill_l0_with(SpillMode::Auto, false, 0, Some([4920 * MIB, 5152 * MIB]), true));
        // Healthy 8 GB+ (`6500 / 7238 MiB`, `demoted = 0`): MUST stay idle in Auto mode!
        assert!(!should_spill_l0_with(SpillMode::Auto, false, 0, Some([6500 * MIB, 7238 * MIB]), true));
        // Win10 / Win11 demotion (`demoted >= 32 MiB`) on 6 GB or 8 GB: engages immediately!
        assert!(should_spill_l0_with(SpillMode::Auto, false, 32 * MIB, Some([4586 * MIB, 5187 * MIB]), true));
        assert!(should_spill_l0_with(SpillMode::Auto, false, 634 * MIB, Some([6209 * MIB, 7238 * MIB]), true));
        // 4 GB card with plenty of headroom (`2900 / 3367 MiB`, 467 MiB free): stays idle.
        assert!(!should_spill_l0_with(SpillMode::Auto, true, 0, Some([2900 * MIB, 3367 * MIB]), true));
        // 4 GB card tight (`3200 / 3367 MiB`, 167 MiB < 256 MiB free): engages automatically.
        assert!(should_spill_l0_with(SpillMode::Auto, true, 0, Some([3200 * MIB, 3367 * MIB]), true));
        // Kill-switch & low system RAM guard always stop spilling.
        assert!(!should_spill_l0_with(SpillMode::Off, true, 512 * MIB, Some([3360 * MIB, 3367 * MIB]), true));
        assert!(!should_spill_l0_with(SpillMode::Auto, true, 512 * MIB, Some([3360 * MIB, 3367 * MIB]), false));
        assert!(!should_spill_l0_with(SpillMode::ForceOn, false, 0, None, false));
        assert!(should_spill_l0_with(SpillMode::ForceOn, false, 0, None, true));
        assert_eq!(parse_spill_mode(None), SpillMode::Off);
        assert_eq!(parse_spill_mode(Some("0")), SpillMode::Off);
        assert_eq!(parse_spill_mode(Some("off")), SpillMode::Off);
        assert_eq!(parse_spill_mode(Some("auto")), SpillMode::Auto);
        assert_eq!(parse_spill_mode(Some("1")), SpillMode::ForceOn);
    }

    #[test]
    fn spill_cold_heap_to_l0_reclaims_vram_preserves_all_aliases_and_keeps_pools_isolated() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new_with_heap_bytes(&gpu.device, HEAP_TIGHT).expect("space");
        let per_heap = (HEAP_TIGHT / GRANULE) as u64; // 32 tiles per 2 MiB heap

        // Allocate 2 full 2 MiB VRAM heaps (64 granules) with over-seam, `< 2 GiB` short, and 12-byte texel aliases.
        let base = 24 * STEP - 2 * GRANULE;
        let mut addrs = Vec::new();
        for i in 0..(2 * per_heap) {
            let a = base + i * GRANULE;
            space.hold(a, GRANULE).expect("hold");
            fill_pattern(&space, a, 5000 + i as u32);
            addrs.push(a);
        }
        let seam_addr = base + GRANULE;
        space.hold(seam_addr + 32768, GRANULE).expect("over-seam hold");
        let short_alias = space.short(addrs[0], GRANULE);
        let twelve_place = space.on_twelve(addrs[per_heap as usize] + 4, GRANULE - 4).expect("on_twelve");
        space.let_go(seam_addr + 32768, GRANULE);
        for _ in 0..=FRAMES {
            space.frame();
        }

        let vram_before = space.counts.heaps.load(Relaxed);
        assert_eq!(vram_before, 2 * HEAP_TIGHT);
        assert_eq!(space.counts.l0_heaps.load(Relaxed), 0);

        let spill_policy = SpillPolicy {
            cold_frames: 0,
            cold_age: Duration::ZERO,
            max_l0_bytes: 2 * HEAP_TIGHT,
            only_streamed: false,
            respect_cooldown: false,
            check_system_ram: false,
        };
        // Spill 1 full 2 MiB VRAM heap to L0.
        let outcome = space.spill_l0_one(spill_policy).expect("spill_l0_one");
        assert!(matches!(outcome, Outcome::Drained { moved: 32, .. }), "expected full 32-tile L0 spill, got {outcome:?}");
        assert_eq!(space.counts.l0_heaps.load(Relaxed), HEAP_TIGHT);

        // Settle GPU mappings and advance past FRAMES retire window so the drained VRAM heap returns to OS!
        space.mapper().settle();
        for _ in 0..=(FRAMES + 2) {
            space.frame();
        }
        space.mapper().settle();
        space.frame();

        let vram_after = space.counts.heaps.load(Relaxed);
        assert_eq!(vram_after, HEAP_TIGHT, "expected VRAM heaps to drop from 4 MiB to 2 MiB after L0 spill");
        println!("L0 spill test: VRAM {} -> {} MiB | L0={} MiB | {}", vram_before >> 20, vram_after >> 20, space.counts.l0_heaps.load(Relaxed) >> 20, space.compact_line());

        // Verify ALL 64 granules (32 in L0, 32 in VRAM) + short & on_twelve aliases match bit-exact on CPU & GPU!
        for (i, &a) in addrs.iter().enumerate() {
            assert_pattern_cpu_and_gpu(&gpu, &space, a, 5000 + i as u32);
        }
        if let Some(sa) = short_alias {
            let (sbuf, soff) = space.place(sa).expect("short place");
            let sbytes = gpu.read_buffer(sbuf, soff, 64);
            assert_eq!(u32::from_le_bytes(sbytes[0..4].try_into().unwrap()), 5000u32.wrapping_mul(0x0101_0101));
        }
        {
            let tbytes = gpu.read_buffer(twelve_place.0, twelve_place.1, 64);
            let expected_dw1 = (5000 + per_heap as u32).wrapping_mul(0x0101_0101) ^ 1u32.wrapping_mul(0x9E37_79B9);
            assert_eq!(u32::from_le_bytes(tbytes[0..4].try_into().unwrap()), expected_dw1);
        }

        // Release all granules and confirm L0 heap returns cleanly to OS (0 MiB L0 left) and never leaked into VRAM `free`.
        for &a in &addrs {
            space.let_go(a, GRANULE);
        }
        for _ in 0..=(FRAMES + 2) {
            space.frame();
        }
        space.mapper().settle();
        for _ in 0..=(FRAMES + 2) {
            space.frame();
        }
        assert_eq!(space.counts.l0_heaps.load(Relaxed), 0, "empty L0 spill heap must be released back to OS");
        {
            let b = space.lock();
            for h in &b.heaps {
                if h.l0 {
                    assert!(h.heap.is_none(), "no live L0 heap should remain");
                }
            }
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 Debug Layer complaints: {said:?}");
    }

    #[test]
    fn spill_l0_never_touches_gpu_written_heaps_and_enforces_cap() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new_with_heap_bytes(&gpu.device, HEAP_TIGHT).expect("space");
        let per_heap = (HEAP_TIGHT / GRANULE) as u64;
        let base = 28 * STEP;
        for i in 0..(2 * per_heap) {
            let a = base + i * GRANULE;
            space.hold(a, GRANULE).expect("hold");
            fill_pattern(&space, a, 6000 + i as u32);
        }
        // Mark heap 0 as GPU-written (`by_card != 0`); heap 1 stays CPU-only cold.
        space.card_writes(base, 64);
        for _ in 0..=FRAMES {
            space.frame();
        }

        // Cap at 1 heap (2 MiB): heap 0 is skipped (GPU-written), heap 1 spills, second call hits cap (Idle).
        let cap_policy = SpillPolicy {
            cold_frames: 0,
            cold_age: Duration::ZERO,
            max_l0_bytes: HEAP_TIGHT,
            only_streamed: false,
            respect_cooldown: false,
            check_system_ram: false,
        };
        let first = space.spill_l0_one(cap_policy).expect("first spill");
        assert!(matches!(first, Outcome::Drained { moved: 32, .. }), "heap 1 should spill while heap 0 is skipped: {first:?}");
        assert!(space.compact.skipped_gpu.load(Relaxed) >= 1);
        let second = space.spill_l0_one(cap_policy).expect("second spill hits cap");
        assert_eq!(second, Outcome::Idle, "must stop once max_l0_bytes cap is reached");

        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 Debug Layer complaints: {said:?}");
    }
}
