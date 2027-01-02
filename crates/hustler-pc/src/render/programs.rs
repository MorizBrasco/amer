// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The pipelines of the engine's pipeline objects ([`super::pipelines`] has them by description).
//!
//! The engine draws with an object of its device's; what it described when it created the object was written down then
//! ([`super::device::described`]). An object's address is used again when it is gone, so the description decides: another one at the same address
//! is another pipeline.
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use super::ahead::{Drawn, Wanted};
use super::{collect, created, frames};
use super::desc::Pipeline;
use super::fast::Map;
use super::parts;
use super::pipelines::{Made, Pipelines};
use super::rr::Behind;
use super::slow::{self, On};
use crate::system::window;

/// After so many turns what was drawn with in them is written down ([`Drawn::lately`]).
const LATELY: u32 = 120;
/// Maximum time a graphics draw waits for an uncompiled PSO during steady gameplay (once past initial world load).
/// Keeps newly-encountered area PSOs compiling on background workers without freezing the frame for 500-5000 ms.
/// Override via `LARP_PC_RENDER_PLAY_WAIT_MS` (`off`/`full` disables gameplay cap).
const PLAY_WAIT_MS_DEFAULT: u64 = 8;
/// Grace window after the first world frame (`frames::world_drawn()`) before gameplay non-blocking PSO wait kicks in,
/// so initial world-spawn atlases and scene passes always wait synchronously.
const PLAY_GRACE: Duration = Duration::from_secs(10);

fn play_wait_from(raw: Option<&str>) -> Option<Duration> {
    match raw.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("full") || v.eq_ignore_ascii_case("none") => None,
        Some(v) => v.parse::<u64>().ok().map(Duration::from_millis).or(Some(Duration::from_millis(PLAY_WAIT_MS_DEFAULT))),
        None => Some(Duration::from_millis(PLAY_WAIT_MS_DEFAULT)),
    }
}

fn play_wait_cap() -> Option<Duration> {
    static CAP: OnceLock<Option<Duration>> = OnceLock::new();
    *CAP.get_or_init(|| {
        let cap = play_wait_from(std::env::var("LARP_PC_RENDER_PLAY_WAIT_MS").ok().as_deref());
        if let Some(d) = cap {
            tracing::info!(
                "PC renderer: during steady gameplay ({}s after world load), graphics draws share a {} ms/frame wait budget for new pipelines before skipping a frame (LARP_PC_RENDER_PLAY_WAIT_MS=off for sync wait)",
                PLAY_GRACE.as_secs(),
                d.as_millis(),
            );
        }
        cap
    })
}

fn resolve_wait_limit(base_wait: Duration, is_graphics: bool, settled: bool, play_cap: Option<Duration>, frame_spent_us: u64) -> Duration {
    if is_graphics
        && settled
        && let Some(cap) = play_cap
    {
        let budget_us = cap.as_micros().min(u64::MAX as u128) as u64;
        let left_us = budget_us.saturating_sub(frame_spent_us);
        return base_wait.min(Duration::from_micros(left_us));
    }
    base_wait
}

fn world_settled() -> bool {
    if !frames::world_drawn() {
        return false;
    }
    static FIRST_WORLD: OnceLock<Instant> = OnceLock::new();
    FIRST_WORLD.get_or_init(Instant::now).elapsed() >= PLAY_GRACE
}

/// What the engine's object stands for.
pub(crate) struct Program {
    of: Pipeline,
    /// The engine's words for it.
    words: Arc<[u8]>,
    /// As drawn as a rule, and the form that leaves out pixels of each four ([`super::engine::quad_pixels`]).
    whole: Arc<Made>,
    quad: OnceLock<Arc<Made>>,
    pub(crate) samples: u32,
    pub(crate) sample_mask: u32,
    /// What Ray Reconstruction wants of it.
    pub(crate) behind: Option<Behind>,
    /// Whether this pipeline's pixel stage is the Pause Map composite pass needing `ui_half` `cb128` scaling.
    pub(crate) map_composite_cbuf: bool,
    /// Whether draws with this pipeline may be skipped when the per-frame gameplay PSO wait cap is spent (`no_drop_once`).
    may_skip: bool,
    /// In how many parts its dispatches run whose numbers of groups the card reads ([`super::parts`]).
    pub(super) parts: u32,
}

/// The words the engine described an object with.
pub(crate) type Describe = Box<dyn Fn(usize) -> Option<Arc<[u8]>> + Send + Sync>;

type Known = (Arc<[u8]>, Option<Arc<Program>>);

pub(crate) struct Programs {
    pub(crate) pipelines: Pipelines,
    describe: Describe,
    by_object: RwLock<Map<usize, Known>>,
    /// Draws wait this long for a pipeline that is not made yet; then they are left out.
    wait: Duration,
    /// Microseconds already spent waiting for cold graphics pipelines in the current frame (reset each frame).
    frame_wait_us: AtomicU64,
    /// The list of what is drawn with, for the next start.
    drawn: Option<Drawn>,
    pub(crate) counts: Counts,
    failed: Mutex<Vec<String>>,
}

#[derive(Default)]
pub(crate) struct Counts {
    objects: AtomicU64,
    /// Objects nobody described, or whose description says something new.
    unknown: AtomicU64,
    /// Draws and dispatches left out because their pipeline was not there yet, and because there never will be one.
    pub(crate) late: AtomicU64,
    pub(crate) without: AtomicU64,
    waited_us: AtomicU64,
}

impl Program {
    /// Whether it is the compute program of this hash.
    #[inline]
    pub(crate) fn computes(&self, hash: u64) -> bool {
        self.of.compute == Some(hash)
    }

    /// Its programs' hashes, for people.
    pub(crate) fn names(&self) -> String {
        let of = &self.of;
        let mut names: Vec<String> = Vec::new();
        for (stage, hash) in [("cs", of.compute), ("ms", of.mesh), ("vs", of.vertex), ("ps", of.pixel)] {
            names.extend(hash.map(|h| format!("{stage}={h:016x}")));
        }
        names.join(" ")
    }

}

impl Programs {
    pub(crate) fn new(pipelines: Pipelines, describe: Describe, wait: Duration) -> Programs {
        Programs {
            pipelines,
            describe,
            by_object: RwLock::default(),
            wait,
            frame_wait_us: AtomicU64::new(0),
            drawn: None,
            counts: Counts::default(),
            failed: Mutex::default(),
        }
    }

    /// Writes down from now on what is drawn with.
    pub(crate) fn noted_in(self, drawn: Option<Drawn>) -> Programs {
        Programs { drawn, ..self }
    }

    /// Selects up to `preload` pipelines from `before`, prioritizing ALL compute pipelines first (in recency order)
    /// so sync-waited compute dispatches are resident before driving and never stall on `D3DSCache.dll` locks,
    /// then filling the remaining budget with the hottest graphics pipelines.
    fn select_preload<'a>(before: &'a [Wanted], preload: usize) -> Vec<&'a Wanted> {
        let compute = before.iter().filter(|(of, _)| of.compute.is_some());
        let graphics = before.iter().filter(|(of, _)| of.compute.is_none());
        compute.chain(graphics).take(preload).collect()
    }

    /// Fallback compute-only preload list when `drawn.bin` is empty (first launch after cache reset),
    /// deduplicated by compute hash and bounded to `cap` pipelines so `pc-ahead` warms critical sync-waited
    /// compute passes in the background without filling the PSO cache cap.
    pub(crate) fn fallback_compute_from(all: impl IntoIterator<Item = Pipeline>, cap: usize) -> Vec<Wanted> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for of in all {
            if let Some(hash) = of.compute
                && seen.insert(hash)
            {
                out.push((of, false));
                if out.len() >= cap {
                    break;
                }
            }
        }
        out
    }

    pub(crate) fn fallback_compute(lists: &[std::path::PathBuf], cap: usize) -> Vec<Wanted> {
        Self::fallback_compute_from(
            lists.iter().flat_map(|list| created::pipelines(list).unwrap_or_default()),
            cap,
        )
    }

    /// Makes what was drawn with in earlier runs, prioritizing compute pipelines first and leaving room for what is new.
    /// (Behind what a draw waits for.) Returns those that have to wait for one of Fidelity's programs: [`Self::later`].
    pub(crate) fn ahead<'a>(&self, before: &'a [Wanted]) -> Vec<&'a Wanted> {
        let most = self.pipelines.most();
        let preload = most.saturating_sub(512).max(most * 3 / 4);
        let picked = Self::select_preload(before, preload);
        let compute_picked = picked.iter().filter(|(of, _)| of.compute.is_some()).count();
        tracing::info!(
            "PC renderer: preloading {} pipelines ahead ({} compute prioritized first, {} graphics; cap {})",
            picked.len(),
            compute_picked,
            picked.len() - compute_picked,
            most,
        );
        let (wait, now): (Vec<_>, Vec<_>) = picked.into_iter().partition(|(of, _)| self.pipelines.awaits(of));
        now.into_iter().for_each(|(of, quad)| drop(self.pipelines.prepare(of, *quad)));
        wait
    }

    /// Makes those too, as their programs come, for as long as `most`: some the engine may not make in this run at all.
    pub(crate) fn later(&self, mut wait: Vec<&Wanted>, most: Duration) {
        let began = Instant::now();
        while !wait.is_empty() && began.elapsed() < most {
            std::thread::sleep(Duration::from_millis(500));
            wait.retain(|(of, quad)| {
                let waits = self.pipelines.awaits(of);
                if !waits {
                    drop(self.pipelines.prepare(of, *quad));
                }
                waits
            });
        }
    }

    /// Has the driver compile what is in this PC's own list ([`super::met`]) and not kept yet: some pipelines more after each run. How many that were.
    pub(crate) fn keep(&self, list: &Path) -> usize {
        let all = created::pipelines(list).unwrap_or_default();
        all.iter().filter(|of| self.pipelines.keep(of, false) == Ok(true)).count()
    }

    /// Resets the per-frame graphics pipeline wait budget at frame boundary.
    pub(crate) fn frame(&self) {
        self.frame_wait_us.store(0, Relaxed);
    }

    /// A turn of the pipelines is over ([`Pipelines::turn`]). Now and then it is written down what was drawn with lately.
    ///
    /// # Safety
    /// As there.
    pub(crate) unsafe fn turn(&self, through: &dyn Fn(Instant) -> bool) {
        // SAFETY: the caller's.
        let now = unsafe { self.pipelines.turn(through) };
        if now.is_multiple_of(LATELY)
            && let Some(d) = &self.drawn
        {
            d.lately(&self.pipelines.wanted_since(now - LATELY));
        }
    }

    fn note(&self, of: &Pipeline, quad: bool, words: &[u8]) {
        if let Some(d) = &self.drawn {
            d.note(of, quad, words);
        }
    }

    /// What an API object of the engine's draws with. `None`: nobody knows it.
    pub(crate) fn of(&self, object: usize) -> Option<Arc<Program>> {
        let words = (self.describe)(object)?;
        if let Some((w, p)) = self.by_object.read().unwrap_or_else(|e| e.into_inner()).get(&object)
            && Arc::ptr_eq(w, &words)
        {
            return p.clone();
        }
        let program = match created::pipeline(&words) {
            Ok(of) => {
                let whole = self.pipelines.get(&of, false);
                self.note(&of, false, &words);
                let (samples, sample_mask) = of.graphics.as_ref().map_or((1, 1), |g| (g.samples.Count.max(1), g.sample_mask));
                self.counts.objects.fetch_add(1, Relaxed);
                let behind = Behind::of(of.compute, of.pixel);
                let map_composite_cbuf = super::ui_half::is_map_composite_ps(of.pixel);
                let may_skip = !super::no_drop_once::on() || super::no_drop_once::comes_again(&of);
                // (Without Ray Reconstruction it is as it always was.)
                let output = crate::settings::output().map(|(w, h)| [w, h]);
                let parts = if super::rr::on() { parts::of(of.compute, output) } else { 1 };
                Some(Arc::new(Program { of, words: words.clone(), whole, quad: OnceLock::new(), samples, sample_mask, behind, map_composite_cbuf, may_skip, parts }))
            }
            Err(why) => {
                self.counts.unknown.fetch_add(1, Relaxed);
                self.say(&format!("a pipeline's description: {why}"));
                None
            }
        };
        self.by_object.write().unwrap_or_else(|e| e.into_inner()).insert(object, (words, program.clone()));
        program
    }

    /// The pipeline to draw with now. `None`: not yet, or never (counted).
    pub(crate) fn ready<'a>(&self, p: &'a Program, quad: bool) -> Option<&'a Arc<Made>> {
        let with_mask = || {
            self.note(&p.of, true, &p.words);
            self.pipelines.get(&p.of, true)
        };
        let made = if quad { p.quad.get_or_init(with_mask) } else { &p.whole };
        let made = made.instead().unwrap_or(made);
        if self.pipelines.want(made) {
            return Some(made);
        }
        if let Some(why) = made.failed() {
            self.counts.without.fetch_add(1, Relaxed);
            self.say(why);
            return None;
        }
        // (It may only have been asked for ahead of its time, or its state went because nobody wanted it for long: now it is wanted.)
        let _ = self.pipelines.get(&p.of, quad);
        let is_skippable = p.of.graphics.is_some() && p.of.compute.is_none() && p.may_skip;
        let spent_us = if is_skippable { self.frame_wait_us.load(Relaxed) } else { 0 };
        let limit = self.wait_limit(is_skippable, world_settled(), play_wait_cap(), spent_us);
        let began = Instant::now();
        let there = self.comes(made, limit);
        let elapsed = began.elapsed();
        let elapsed_us = elapsed.as_micros() as u64;
        self.counts.waited_us.fetch_add(elapsed_us, Relaxed);
        if is_skippable && elapsed_us != 0 {
            self.frame_wait_us.fetch_add(elapsed_us, Relaxed);
        }
        slow::spent(On::Programs, elapsed);
        // (The card may just have refused it with a program of Fidelity's.)
        if !there && let Some(other) = made.instead().filter(|other| self.pipelines.want(other)) {
            return Some(other);
        }
        if !there {
            self.counts.late.fetch_add(1, Relaxed);
        }
        there.then_some(made)
    }

    fn wait_limit(&self, is_graphics: bool, settled: bool, play_cap: Option<Duration>, frame_spent_us: u64) -> Duration {
        if collect::all_is_named() {
            return Duration::ZERO;
        }
        resolve_wait_limit(self.wait, is_graphics, settled, play_cap, frame_spent_us)
    }

    /// Whether it is there within the time a draw waits. The engine takes a frame of half a minute for the end of all things, and the first one of the world
    /// may well wait that long for its pipelines, one after the other: meanwhile it is told that somebody works.
    fn comes(&self, made: &Made, mut left: Duration) -> bool {
        const SAYS_SO: Duration = Duration::from_secs(1);
        while !left.is_zero() {
            window::goes_on();
            let (began, time) = (Instant::now(), left.min(SAYS_SO));
            if made.wait(time).is_some() {
                return true;
            }
            // (Sooner than that: there will be none.)
            if began.elapsed() < time {
                return false;
            }
            left -= time;
        }
        false
    }

    fn say(&self, why: &str) {
        let mut f = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        if f.len() < 40 && !f.iter().any(|w| w == why) {
            tracing::warn!(why, "PC renderer: a pipeline that will not draw");
            f.push(why.to_owned());
        }
    }

    pub(crate) fn waiting(&self) -> u64 {
        self.pipelines.stats().waiting
    }

    pub(crate) fn line(&self) -> String {
        let (c, s) = (&self.counts, self.pipelines.stats());
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "pipelines: {} objects of the engine's ({} not understood), {} made in {:.0} ms of threads (longest {:.0} ms), {} of them from disk in {:.0} ms, {} gone again and {} of those wanted once more ({} \
             may stay), {} waiting, {} failed; \
             {} draws left out until theirs is there, {} for good; waited {} ms; {} root signatures; {}; {} drawn with so far, in all runs; {}; {}",
            n(&c.objects),
            n(&c.unknown),
            s.made,
            s.milliseconds,
            s.longest_milliseconds,
            s.from_disk,
            s.from_disk_milliseconds,
            s.gone,
            s.again,
            self.pipelines.most(),
            s.waiting,
            s.failed,
            n(&c.late),
            n(&c.without),
            n(&c.waited_us) / 1000,
            s.signatures,
            self.pipelines.kept(),
            self.drawn.as_ref().map_or(0, Drawn::len),
            super::meshtrim::line(),
            super::promoted_rows_opt::line()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_wait_parses_default_ms_and_off() {
        assert_eq!(play_wait_from(None), Some(Duration::from_millis(PLAY_WAIT_MS_DEFAULT)));
        assert_eq!(play_wait_from(Some("12")), Some(Duration::from_millis(12)));
        assert_eq!(play_wait_from(Some("0")), Some(Duration::ZERO));
        assert_eq!(play_wait_from(Some("off")), None);
        assert_eq!(play_wait_from(Some("FULL")), None);
    }

    #[test]
    fn wait_limit_caps_only_settled_graphics_draws() {
        let cap = Some(Duration::from_millis(8));
        let full = Duration::from_secs(60);
        assert_eq!(resolve_wait_limit(full, true, false, cap, 0), full, "pre-world graphics waits full");
        assert_eq!(resolve_wait_limit(full, false, true, cap, 0), full, "settled compute always waits full");
        assert_eq!(resolve_wait_limit(full, true, true, None, 0), full, "off disables gameplay cap");
        assert_eq!(resolve_wait_limit(full, true, true, cap, 0), Duration::from_millis(8), "settled graphics capped at 8 ms");
        assert_eq!(resolve_wait_limit(Duration::from_millis(4), true, true, cap, 0), Duration::from_millis(4), "never exceeds base wait");
    }

    #[test]
    fn per_frame_graphics_wait_budget_caps_cumulative_waits_and_never_caps_compute() {
        let cap = Some(Duration::from_millis(8));
        let full = Duration::from_secs(60);
        // First cold graphics draw gets full 8 ms budget.
        assert_eq!(resolve_wait_limit(full, true, true, cap, 0), Duration::from_millis(8));
        // After 3.5 ms spent in the same frame, remaining budget is 4.5 ms.
        assert_eq!(resolve_wait_limit(full, true, true, cap, 3_500), Duration::from_micros(4_500));
        // Once >= 8 ms has been spent in this frame, further cold graphics draws skip immediately (0 ms) instead of stacking 10 x 8 ms = 80 ms.
        assert_eq!(resolve_wait_limit(full, true, true, cap, 8_000), Duration::ZERO);
        assert_eq!(resolve_wait_limit(full, true, true, cap, 15_000), Duration::ZERO);
        // Compute pipelines are NEVER capped even if graphics budget is exhausted.
        assert_eq!(resolve_wait_limit(full, false, true, cap, 15_000), full);
        // Disabling cap (`off`) always waits full even when frame_spent_us > 0.
        assert_eq!(resolve_wait_limit(full, true, true, None, 15_000), full);
    }

    #[test]
    fn select_preload_prioritizes_all_compute_before_graphics_in_recency_order() {
        let comp = |h: u64| -> Wanted {
            (Pipeline { compute: Some(h), vertex: None, mesh: None, pixel: None, graphics: None }, false)
        };
        let gfx = |h: u64| -> Wanted {
            (Pipeline { compute: None, vertex: Some(h), mesh: None, pixel: Some(h), graphics: None }, false)
        };
        // Compute #99 sits behind the preload cutoff (index 4 > preload 3) in recency order.
        let before = vec![gfx(1), gfx(2), comp(10), gfx(3), comp(99), gfx(4)];
        let picked = Programs::select_preload(&before, 3);
        let ids: Vec<(bool, u64)> = picked
            .iter()
            .map(|(p, _)| (p.compute.is_some(), p.compute.or(p.vertex).unwrap()))
            .collect();
        assert_eq!(ids, vec![(true, 10), (true, 99), (false, 1)], "all compute prioritized in order, then hottest graphics");
        // Respects strict cap when compute count exceeds preload limit.
        let tiny = Programs::select_preload(&before, 1);
        assert_eq!(tiny[0].0.compute, Some(10));
    }

    #[test]
    fn one_shot_graphics_passes_bypass_gameplay_skip_cap() {
        use super::super::no_drop_once::tests::{MATERIAL, words};

        let cap = Some(Duration::from_millis(8));
        let full = Duration::from_secs(60);
        // One-shot clothes bake (`comes_again == false`) must NEVER be capped even after the 8 ms frame budget is spent.
        let clothes = created::pipeline(&words([1, 0xc0a7_fe77_b186_2e10], &[29, 28, 28, 28, 28], 0, false, false)).unwrap();
        let may_skip_clothes = super::super::no_drop_once::comes_again(&clothes);
        assert!(!may_skip_clothes);
        assert_eq!(resolve_wait_limit(full, may_skip_clothes, true, cap, 15_000), full);
        // Regular scene G-buffer geometry (`comes_again == true`) still shares the 8 ms/frame wait cap.
        let scene = created::pipeline(&words([1, 0xf87d_da0c_8e09_d11c], MATERIAL, 20, true, true)).unwrap();
        let may_skip_scene = super::super::no_drop_once::comes_again(&scene);
        assert!(may_skip_scene);
        assert_eq!(resolve_wait_limit(full, may_skip_scene, true, cap, 0), Duration::from_millis(8));
        assert_eq!(resolve_wait_limit(full, may_skip_scene, true, cap, 8_000), Duration::ZERO);
    }

    #[test]
    fn fallback_compute_deduplicates_skips_graphics_and_respects_cap() {
        let comp = |h: u64| Pipeline { compute: Some(h), vertex: None, mesh: None, pixel: None, graphics: None };
        let gfx = |h: u64| Pipeline { compute: None, vertex: Some(h), mesh: None, pixel: Some(h), graphics: None };
        let all = vec![gfx(1), comp(10), gfx(2), comp(10), comp(20), comp(30)];
        let picked = Programs::fallback_compute_from(all, 2);
        let hashes: Vec<Option<u64>> = picked.iter().map(|(p, quad)| (!quad).then_some(p.compute).flatten()).collect();
        assert_eq!(hashes, vec![Some(10), Some(20)]);
    }
}
