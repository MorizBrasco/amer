// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Pictures between the engine's: the place for whoever makes frames of its own (`docs/PC_RENDER.md`, "Pictures between the engine's").
//!
//! A [`Between`] makes so many pictures to each of the engine's, in the present's list, from the engine's picture without anything over it. Then what
//! lies over that is laid over all of them alike, the interface and the panels, so neither goes through what makes them. The frame's pictures are
//! finished then, as large as the window's buffers, the engine's own as the last, and wait. A thread shows them ([`super::screen`]): the first as soon
//! as the card has made it, the others after it at even distances, by how long frames take just now ([`Steps`]).
//!
//! The window's buffers belong to a queue of their own then ([`Apart`]). On the engine's, a picture would be shown when the card is through with
//! whatever of the next frame came before it, and a card that has as much to do as it can would show both at once.
//!
//! After `Presenting` and `pacer` of `dlssfg.rs` on `prior-base`; that one presents on the engine's queue and counts from the engine's presents.
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::screen::Air;
use super::{ffx, framegen, fsrfg, mvfg};
use crate::d3d::err;

/// The most pictures between two of the engine's (up to 6x = 5 generated frames).
pub(super) const MOST: usize = 5;
/// So many of the engine's frames can wait to be shown; with one more it waits itself.
pub(super) const FRAMES: usize = 3;

/// Sentinel indicating runtime F10/settings has not overridden startup `initial_fg()` yet.
const UNSET: u32 = u32::MAX;
/// Generator selection configured via `settings.ini` (`frame_generator` / `frame_generation`) or `LARP_FG_BACKEND`.
/// `0 = off/unset`, `1 = dlss`, `2 = fsr`, `3 = xess`, `4 = mvfg`.
static GEN_ID: AtomicU32 = AtomicU32::new(UNSET);
static GEN_COUNT: AtomicU32 = AtomicU32::new(UNSET);
static ACTIVE_KIND: AtomicU32 = AtomicU32::new(0);
static ACTIVE_EACH: AtomicU32 = AtomicU32::new(0);
static GEN_FRAMES: AtomicU64 = AtomicU64::new(0);
static BASE_FRAMES: AtomicU64 = AtomicU64::new(0);

/// Updates runtime frame-generator selection from `settings.rs`.
pub(crate) fn configure(gen_id: Option<u32>, count: Option<u32>) {
    if let Some(id) = gen_id {
        GEN_ID.store(id, Relaxed);
    }
    if let Some(n) = count {
        GEN_COUNT.store(n.min(MOST as u32), Relaxed);
    }
}

fn resolved_pair() -> (u32, u32) {
    let mut id = GEN_ID.load(Relaxed);
    let mut count = GEN_COUNT.load(Relaxed);
    if (id == UNSET || count == UNSET)
        && let Some((init_id, init_count)) = crate::settings::initial_fg()
    {
        if id == UNSET {
            id = init_id;
        }
        if count == UNSET {
            count = init_count;
        }
    }
    if id == UNSET {
        id = std::env::var("LARP_FG_BACKEND")
            .ok()
            .map(|v| match v.trim().to_ascii_lowercase().as_str() {
                "fsr" | "fsr3" | "amd" => 2,
                "xess" | "intel" => 3,
                "mvfg" | "amer" => 4,
                "dlss" | "ngx" | "streamline" => 1,
                _ => 0,
            })
            .unwrap_or(0);
    }
    if count == UNSET {
        count = 0;
    }
    (id, count.min(MOST as u32))
}

fn env_again() -> usize {
    std::env::var("LARP_PC_RENDER_AGAIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
}

/// True when a `Between`-driven frame generator (`FSR` or `MVFG`, or test `LARP_PC_RENDER_AGAIN`) is selected.
pub(crate) fn is_selected() -> bool {
    if env_again() > 0 {
        return true;
    }
    let (id, count) = resolved_pair();
    matches!(id, 2 | 4) && count > 0
}

/// True when `Between` needs depth & motion copies from `framegen`.
pub(crate) fn active() -> bool {
    let (id, count) = resolved_pair();
    (matches!(id, 2 | 4) && count > 0) || (ACTIVE_KIND.load(Relaxed) != 0 && ACTIVE_EACH.load(Relaxed) > 0)
}

/// Active display multiplier and generator short label (`"FSR"` / `"MVFG"`) for the F9 HUD.
pub(crate) fn shown_for_one_with_name() -> Option<(f32, &'static str)> {
    let kind = ACTIVE_KIND.load(Relaxed);
    let each = ACTIVE_EACH.load(Relaxed);
    if each == 0 {
        return None;
    }
    let name = match kind {
        2 => "FSR",
        4 => "MVFG",
        _ => return None,
    };
    Some(((each + 1) as f32, name))
}

/// Summary line for the session log.
pub(super) fn line() -> Option<String> {
    let kind = ACTIVE_KIND.load(Relaxed);
    let each = ACTIVE_EACH.load(Relaxed);
    let base = BASE_FRAMES.load(Relaxed);
    let generated = GEN_FRAMES.load(Relaxed);
    if kind == 0 && generated == 0 {
        return None;
    }
    let name = match kind {
        2 => "FSR 3.1/4 FG",
        4 => "MVFG",
        _ => "Between FG",
    };
    Some(format!("{name} ({}x): {generated} generated across {base} engine frames", each + 1))
}

/// The engine's newest picture.
#[allow(dead_code)]
pub(crate) struct Newest<'a> {
    pub(crate) picture: &'a ID3D12Resource,
    pub(crate) size: [u32; 2],
    /// What its texels are read as, and what those of the pictures to be made are.
    pub(crate) format: DXGI_FORMAT,
    /// It is made for a screen in HDR.
    pub(crate) bright: bool,
    /// It comes right after the one there was last. If not, that one is of no use.
    pub(crate) follows: bool,
    /// Depth, motion vectors, and camera metadata captured at the upscaler pass.
    pub(super) inputs: Option<&'a framegen::Inputs>,
    /// Underlying DXGI swap chain pointer (for FSR FG configuration).
    pub(crate) swap_chain: *mut c_void,
}

/// Whoever makes them. [`wanted`] says who that is.
pub(crate) trait Between: Send {
    /// How many are wanted to each of the engine's pictures from the next one on, [`MOST`] at the most. 0: none, and the present is as if there were
    /// nobody.
    fn each(&mut self) -> usize;

    /// Records what makes them: those between the picture there was last and this one go into `into`, the oldest first. Whether they are to be shown;
    /// if not, the engine's is shown alone.
    ///
    /// # Safety
    /// `list` is open, and runs on the engine's graphics queue behind what drew the picture. All textures are at home (`layouts.rs`), and are left
    /// there. What else the list uses is kept until it has run.
    unsafe fn make(&mut self, list: &ID3D12GraphicsCommandList7, newest: &Newest, into: &[ID3D12Resource]) -> Result<bool, String>;
}

/// The engine's picture again, so many times. It makes no frame smoother: it shows how evenly pictures get to the screen.
struct Again(usize);

impl Between for Again {
    fn each(&mut self) -> usize {
        self.0
    }

    unsafe fn make(&mut self, list: &ID3D12GraphicsCommandList7, newest: &Newest, into: &[ID3D12Resource]) -> Result<bool, String> {
        // SAFETY: the caller's; they are as large as the picture, and of its kind.
        into.iter().for_each(|to| unsafe { list.CopyResource(to, newest.picture) });
        Ok(true)
    }
}

/// Pure Enhanced Barrier transition for `Between` output textures (`COMMON <-> UNORDERED_ACCESS`),
/// matching `screen.rs` which transitions the same `into` textures via Enhanced Barriers in the same command list.
///
/// # Safety
/// `list` is open; every texture in `outputs` lies in `COMMON` (when `to_uav`) or `UNORDERED_ACCESS` (when `!to_uav`)
/// and lives until `list` has executed.
unsafe fn turn_outputs_enhanced(list: &ID3D12GraphicsCommandList7, outputs: &[ID3D12Resource], to_uav: bool) {
    if outputs.is_empty() {
        return;
    }
    let (sb, sa, ab, aa, lb, la) = if to_uav {
        (
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_ACCESS_COMMON,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_LAYOUT_COMMON,
            D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
        )
    } else {
        (
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_ACCESS_COMMON,
            D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
            D3D12_BARRIER_LAYOUT_COMMON,
        )
    };
    let mut barriers: [D3D12_TEXTURE_BARRIER; MOST] = std::array::from_fn(|_| D3D12_TEXTURE_BARRIER::default());
    let n = outputs.len().min(MOST);
    for (slot, tex) in barriers.iter_mut().take(n).zip(outputs.iter()) {
        *slot = D3D12_TEXTURE_BARRIER {
            SyncBefore: sb,
            SyncAfter: sa,
            AccessBefore: ab,
            AccessAfter: aa,
            LayoutBefore: lb,
            LayoutAfter: la,
            // SAFETY: borrowed pointer the barrier never releases.
            pResource: unsafe { std::mem::transmute_copy(tex) },
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
            Flags: D3D12_BARRIER_BARRIER_FLAG_NONE_COMPAT,
        };
    }
    let group = [D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: n as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: barriers.as_ptr() },
    }];
    // SAFETY: stack arrays stay live for the call.
    unsafe { list.Barrier(&group) };
}

const D3D12_BARRIER_BARRIER_FLAG_NONE_COMPAT: D3D12_TEXTURE_BARRIER_FLAGS = D3D12_TEXTURE_BARRIER_FLAG_NONE;

/// Runtime-switchable frame generator driving AMD FSR 3.1/4 FG (2x) and built-in MVFG (2x..6x).
struct DynamicBetween {
    fsr: Option<([u32; 2], DXGI_FORMAT, [u32; 2], u32, fsrfg::Context)>,
    fsr_failed: bool,
    mv: Option<([u32; 2], DXGI_FORMAT, [u32; 2], mvfg::Context)>,
    mv_failed: bool,
    retired: VecDeque<Vec<ID3D12Resource>>,
    retired_fsr: VecDeque<(u8, fsrfg::Context)>,
    retired_mv: VecDeque<(u8, mvfg::Context)>,
    last_frame: Option<Instant>,
    /// Previous frame's validated camera view for FSR `earlier_depth` reprojection.
    last_view: Option<framegen::View>,
}

impl DynamicBetween {
    fn new() -> Self {
        Self {
            fsr: None,
            fsr_failed: false,
            mv: None,
            mv_failed: false,
            retired: VecDeque::new(),
            retired_fsr: VecDeque::new(),
            retired_mv: VecDeque::new(),
            last_frame: None,
            last_view: None,
        }
    }

    fn retire(&mut self, old: Vec<ID3D12Resource>) {
        if !old.is_empty() {
            self.retired.push_back(old);
        }
        while self.retired.len() > 6 {
            self.retired.pop_front();
        }
    }

    /// Retires replaced FG contexts after 6 frames (past all in-flight command lists) so neither
    /// GPU UAF nor lingering VRAM retention can occur after a live render-resolution change.
    fn tick_retired_contexts(&mut self) {
        for (ttl, _) in &mut self.retired_fsr {
            *ttl = ttl.saturating_sub(1);
        }
        while self.retired_fsr.front().is_some_and(|(ttl, _)| *ttl == 0) {
            self.retired_fsr.pop_front();
        }
        for (ttl, _) in &mut self.retired_mv {
            *ttl = ttl.saturating_sub(1);
        }
        while self.retired_mv.front().is_some_and(|(ttl, _)| *ttl == 0) {
            self.retired_mv.pop_front();
        }
    }

    unsafe fn make_fsr(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        newest: &Newest,
        into: &[ID3D12Resource],
        inputs: &framegen::Inputs,
        frame_ms: f32,
    ) -> Result<bool, String> {
        if self.fsr_failed || into.is_empty() {
            return Ok(false);
        }
        if let Err(why) = ffx::prepare(ffx::Library::Amd) {
            self.fsr_failed = true;
            tracing::warn!("FSR FG unavailable: {why}");
            return Err(why);
        }
        let said = inputs.said;
        let render = [said.render[0].max(1), said.render[1].max(1)];
        let vectors_at_output = said.motion_size != said.render;
        let flags = fsrfg::flags(said.depth_inverted, said.motion_jittered, vectors_at_output, newest.format);
        self.tick_retired_contexts();
        let need_new = self
            .fsr
            .as_ref()
            .is_none_or(|(sz, fmt, r, fl, _)| *sz != newest.size || *fmt != newest.format || *r != render || *fl != flags);
        if need_new {
            if let Some((_, _, _, _, old_ctx)) = self.fsr.take() {
                self.retired_fsr.push_back((6, old_ctx));
            }
            match fsrfg::Context::make(ffx::Library::Amd, newest.size, newest.format, render, flags) {
                Ok(ctx) => {
                    tracing::info!(
                        "FSR FG active: provider={} {}x{} render={}x{} vram={} MiB",
                        ctx.provider,
                        newest.size[0],
                        newest.size[1],
                        render[0],
                        render[1],
                        ctx.memory >> 20
                    );
                    self.fsr = Some((newest.size, newest.format, render, flags, ctx));
                }
                Err(why) => {
                    self.fsr_failed = true;
                    tracing::warn!("FSR FG context creation failed: {why}");
                    return Err(why);
                }
            }
        }
        let Some((_, _, _, _, ctx)) = self.fsr.as_ref() else { return Ok(false) };
        let reset = said.reset || !newest.follows;
        let current_view = inputs.view();
        let to_earlier = match (reset, current_view, self.last_view) {
            (false, Some(now), Some(earlier)) => Some(now.to_earlier(&earlier)),
            _ => None,
        };
        self.last_view = current_view;
        let [right, up, forward, position] = inputs.camera_axes();
        let depth = inputs.depth();
        let vectors = inputs.motion();
        let output = &into[0];
        let list_base: ID3D12GraphicsCommandList = list.cast().map_err(err("fsrfg list cast"))?;
        let f = fsrfg::Frame {
            swap_chain: newest.swap_chain,
            depth,
            vectors,
            picture: newest.picture,
            output,
            size: newest.size,
            format: newest.format,
            render,
            vectors_size: [said.motion_size[0].max(1), said.motion_size[1].max(1)],
            jitter: said.jitter,
            vectors_scale: said.motion_scale,
            planes: said.planes,
            fov: said.fov,
            frame_ms,
            reset,
            position,
            up,
            right,
            forward,
            to_earlier,
            // Keep `hudless: None` by default: `newest.picture` is already HUD-less (`over` & `panes` are composited
            // after `between.make()`), and passing the exact same `ID3D12Resource` pointer to both `Configure::hudless`
            // and `Generate::picture` aliases 1 texture into 2 FFX slots (causing intermittent black sky flicker in FSR 3.1.6).
            // Opt-in debug toggle via `LARP_FSR_FG_HUDLESS_SELF=1`.
            hudless: std::env::var("LARP_FSR_FG_HUDLESS_SELF")
                .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
                .then_some(newest.picture),
        };
        // SAFETY: textures rest in COMMON and are returned to COMMON before returning.
        // AMD FidelityFX transitions resources with legacy barriers internally, so bracket all
        // textures passed to it with legacy transitions from/to COMMON (matches Darner `fsr_generated.rs`).
        let res = unsafe {
            framegen::turn(list, newest.picture, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            framegen::turn(list, depth, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            framegen::turn(list, vectors, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            framegen::turn(list, output, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let r = ctx.generate(&list_base, &f);
            framegen::turn(list, output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
            framegen::turn(list, vectors, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
            framegen::turn(list, depth, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
            framegen::turn(list, newest.picture, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
            r
        };
        res?;
        ACTIVE_KIND.store(2, Relaxed);
        ACTIVE_EACH.store(1, Relaxed);
        BASE_FRAMES.fetch_add(1, Relaxed);
        GEN_FRAMES.fetch_add(1, Relaxed);
        Ok(true)
    }

    unsafe fn make_mvfg(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        newest: &Newest,
        into: &[ID3D12Resource],
        inputs: &framegen::Inputs,
    ) -> Result<bool, String> {
        if self.mv_failed || into.is_empty() {
            return Ok(false);
        }
        let said = inputs.said;
        let render = [said.render[0].max(1), said.render[1].max(1)];
        self.tick_retired_contexts();
        let need_new = self
            .mv
            .as_ref()
            .is_none_or(|(sz, fmt, r, _)| *sz != newest.size || *fmt != newest.format || *r != render);
        if need_new {
            if let Some((_, _, _, old_ctx)) = self.mv.take() {
                self.retired_mv.push_back((6, old_ctx));
            }
            match mvfg::Context::make(newest.size, newest.format, render) {
                Ok(ctx) => {
                    tracing::info!(
                        "MVFG active: {}x{} render={}x{} vram={} MiB",
                        newest.size[0],
                        newest.size[1],
                        render[0],
                        render[1],
                        ctx.memory >> 20
                    );
                    self.mv = Some((newest.size, newest.format, render, ctx));
                }
                Err(why) => {
                    self.mv_failed = true;
                    tracing::warn!("MVFG context creation failed: {why}");
                    return Err(why);
                }
            }
        }
        let Some((_, _, _, ctx)) = self.mv.as_ref() else { return Ok(false) };
        let depth = inputs.depth();
        let vectors = inputs.motion();
        let list_base: ID3D12GraphicsCommandList = list.cast().map_err(err("mvfg list cast"))?;
        let f = mvfg::Frame {
            depth,
            vectors,
            picture: newest.picture,
            outputs: into,
            size: newest.size,
            format: newest.format,
            render,
            vectors_scale: said.motion_scale,
            planes: said.planes,
            depth_inverted: said.depth_inverted,
            reset: said.reset || !newest.follows,
        };
        // SAFETY: textures rest in COMMON and are returned to COMMON before returning.
        // Outputs use Enhanced Barriers to match `screen.rs::finish` in the same command list.
        let res = unsafe {
            framegen::turn(list, newest.picture, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            framegen::turn(list, depth, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            framegen::turn(list, vectors, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            turn_outputs_enhanced(list, into, true);
            let r = ctx.generate(&list_base, &f);
            turn_outputs_enhanced(list, into, false);
            framegen::turn(list, vectors, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
            framegen::turn(list, depth, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
            framegen::turn(list, newest.picture, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
            r
        };
        let retired = res?;
        self.retire(retired);
        ACTIVE_KIND.store(4, Relaxed);
        ACTIVE_EACH.store(into.len() as u32, Relaxed);
        BASE_FRAMES.fetch_add(1, Relaxed);
        GEN_FRAMES.fetch_add(into.len() as u64, Relaxed);
        Ok(true)
    }
}

impl Between for DynamicBetween {
    fn each(&mut self) -> usize {
        let (id, count) = resolved_pair();
        let each = match id {
            2 if count > 0 && !self.fsr_failed => 1,
            4 if count > 0 && !self.mv_failed => (count as usize).min(MOST),
            _ => 0,
        };
        if each == 0 {
            ACTIVE_KIND.store(0, Relaxed);
            ACTIVE_EACH.store(0, Relaxed);
        }
        each
    }

    unsafe fn make(&mut self, list: &ID3D12GraphicsCommandList7, newest: &Newest, into: &[ID3D12Resource]) -> Result<bool, String> {
        let now = Instant::now();
        let frame_ms = self.last_frame.replace(now).map_or(16.67, |prev| now.saturating_duration_since(prev).as_secs_f32() * 1000.0).clamp(1.0, 200.0);
        let Some(inputs) = newest.inputs else {
            return Ok(false);
        };
        let (id, _) = resolved_pair();
        // SAFETY: caller guarantees `list` is open and textures rest in COMMON.
        unsafe {
            match id {
                2 => self.make_fsr(list, newest, into, inputs, frame_ms),
                4 => {
                    self.last_view = None;
                    self.make_mvfg(list, newest, into, inputs)
                }
                _ => {
                    self.last_view = None;
                    Ok(false)
                }
            }
        }
    }
}

/// Who makes pictures in this run.
pub(super) fn wanted() -> Box<dyn Between> {
    let again = env_again();
    if again > 0 {
        return Box::new(Again(again));
    }
    Box::new(DynamicBetween::new())
}

// ---------------------------------------------------------------------------
// When each is shown
// ---------------------------------------------------------------------------

/// How long the frames take just now.
#[derive(Default)]
pub(super) struct Steps {
    last: Option<Instant>,
    frame: Duration,
}

impl Steps {
    /// The card has made a frame's pictures; how far apart they are to be shown. Half of it is how long this frame took, half how long they took
    /// before: a single long one does not hold the next ones up.
    pub(super) fn next(&mut self, now: Instant, pictures: usize) -> Duration {
        // (A pause is no frame.)
        let took = self.last.replace(now).map(|last| now.saturating_duration_since(last).clamp(Duration::from_millis(4), Duration::from_millis(100)));
        self.frame = match took {
            Some(took) if !self.frame.is_zero() => (self.frame + took) / 2,
            Some(took) => took,
            None => Duration::ZERO,
        };
        self.frame / pictures.max(1) as u32
    }
}

/// How far apart presents were, for the log.
#[derive(Default)]
pub(super) struct Distances {
    last: Option<Instant>,
    /// Microseconds.
    all: Vec<u32>,
}

impl Distances {
    pub(super) fn one(&mut self, now: Instant) {
        if let Some(last) = self.last.replace(now)
            && self.all.len() < 1 << 14
        {
            self.all.push(now.saturating_duration_since(last).as_micros().min(u32::MAX.into()) as u32);
        }
    }

    /// Those since the last line.
    pub(super) fn line(&mut self) -> String {
        let mut all = std::mem::take(&mut self.all);
        all.sort_unstable();
        let Some(&longest) = all.last() else { return "no presents".into() };
        let at = |of_100: usize| f64::from(all[(all.len() - 1) * of_100 / 100]) / 1000.0;
        format!(
            "{} presents, {:.1} ms apart, of 100 five under {:.1} and five over {:.1}, the longest {:.1}",
            all.len(),
            at(50),
            at(5),
            at(95),
            f64::from(longest) / 1000.0
        )
    }
}

// ---------------------------------------------------------------------------
// Where they wait
// ---------------------------------------------------------------------------

/// What the textures of [`Kept`] are made for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Sizes {
    /// The window's buffers.
    pub(super) window: [u32; 2],
    /// The engine's picture.
    pub(super) drawn: [u32; 2],
    /// The engine's picture format (`Kept::into`, matching `Newest::picture`).
    pub(super) drawn_format: DXGI_FORMAT,
    /// The window's buffer format (`Kept::frames`, matching the swap chain).
    pub(super) window_format: DXGI_FORMAT,
    pub(super) each: usize,
}

/// A texture that is drawn into, and its view.
pub(super) type Target = (ID3D12Resource, D3D12_CPU_DESCRIPTOR_HANDLE);

/// The textures. All are at home between lists.
pub(super) struct Kept {
    pub(super) of: Sizes,
    /// What a [`Between`] writes.
    pub(super) into: Vec<ID3D12Resource>,
    /// The finished pictures of each frame that may wait.
    pub(super) frames: Vec<Vec<Target>>,
    _views: ID3D12DescriptorHeap,
}

impl Kept {
    pub(super) fn new(device: &ID3D12Device, of: Sizes) -> Result<Kept, String> {
        let into = (0..of.each).map(|_| texture(device, of.drawn, of.drawn_format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)).collect::<Result<_, _>>()?;
        let count = (FRAMES * (of.each + 1)) as u32;
        let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: count, ..Default::default() };
        // SAFETY: a plain creation and plain questions.
        let (views, step) = unsafe {
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&desc).map_err(err("views of pictures that wait"))?;
            (views, device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize)
        };
        // SAFETY: as above.
        let mut at = unsafe { views.GetCPUDescriptorHandleForHeapStart() };
        let mut target = || -> Result<Target, String> {
            let made = texture(device, of.window, of.window_format, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)?;
            let desc = D3D12_RENDER_TARGET_VIEW_DESC { Format: of.window_format, ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D, ..Default::default() };
            let view = at;
            // SAFETY: a view of a live texture; the heap has room for as many.
            unsafe { device.CreateRenderTargetView(&made, Some(&desc), view) };
            at.ptr += step;
            Ok((made, view))
        };
        let frames = (0..FRAMES).map(|_| (0..=of.each).map(|_| target()).collect()).collect::<Result<_, _>>()?;
        Ok(Kept { of, into, frames, _views: views })
    }
}

fn texture(device: &ID3D12Device, [width, height]: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width.into(),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation.
    unsafe {
        let device: ID3D12Device10 = device.cast().map_err(err("a device that knows layouts"))?;
        device
            .CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut made)
            .map_err(err("memory for pictures that wait"))?;
    }
    made.ok_or("no memory for pictures that wait".into())
}

/// A frame that is on its way to the window.
#[derive(Clone, Copy)]
pub(super) struct Waiting {
    pub(super) number: u64,
    /// Its place in [`Kept::frames`].
    pub(super) at: usize,
    /// How many pictures it has, the engine's as the last.
    pub(super) pictures: usize,
    /// The card has made them when the present's fence is there.
    pub(super) made: u64,
}

/// What is there while pictures are shown between the engine's.
pub(super) struct Apart {
    /// The window's own queue, which goes before the engine's.
    pub(super) queue: ID3D12CommandQueue,
    pub(super) air: Air,
    pub(super) kept: Option<Kept>,
    /// The oldest first.
    pub(super) waiting: VecDeque<Waiting>,
    /// When the card is through with what each place in [`Kept::frames`] had last.
    pub(super) until: [u64; FRAMES],
    /// How many frames there were.
    pub(super) frames: u64,
    /// As [`Newest::follows`], for the next one.
    pub(super) follows: bool,
    /// Pictures that were made and shown, and those there was no time for.
    pub(super) shown: u64,
    pub(super) let_go: u64,
    pub(super) distances: Distances,
}

impl Apart {
    pub(super) fn new(device: &ID3D12Device) -> Result<Apart, String> {
        let desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
            ..Default::default()
        };
        // SAFETY: a plain creation.
        let queue = unsafe { device.CreateCommandQueue(&desc) }.map_err(err("the window's own queue"))?;
        Ok(Apart {
            queue,
            air: Air::new(device)?,
            kept: None,
            waiting: VecDeque::new(),
            until: [0; FRAMES],
            frames: 0,
            follows: false,
            shown: 0,
            let_go: 0,
            distances: Distances::default(),
        })
    }

    pub(super) fn line(&mut self) -> String {
        let each = self.kept.as_ref().map_or(0, |k| k.of.each);
        format!("; {each} between two of the engine's, {} shown and {} let go; since the last line {}", self.shown, self.let_go, self.distances.line())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::render) fn again(each: usize) -> impl Between {
        Again(each)
    }

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn pictures_are_as_far_apart_as_the_frames_leave_room_for() {
        let (mut steps, start) = (Steps::default(), Instant::now());
        let mut at = |ms: u32, pictures| steps.next(start + MS * ms, pictures).as_micros();
        // Nobody knows yet how long a frame takes: no waiting.
        assert_eq!(at(0, 2), 0);
        assert_eq!([at(20, 2), at(40, 2), at(60, 4)], [10_000, 10_000, 5_000]);
        // One long frame counts half, and is soon forgotten.
        assert_eq!([at(120, 1), at(140, 1), at(160, 1)], [40_000, 30_000, 25_000]);
        // A pause is no frame of a minute, and two at once are none of no length.
        assert_eq!(at(60_160, 1), 62_500);
        assert_eq!(at(60_160, 1), 33_250);
    }

    #[test]
    fn the_log_says_how_even_presents_were_since_the_last_line() {
        let (mut d, start) = (Distances::default(), Instant::now());
        assert_eq!(d.line(), "no presents");
        let mut now = start;
        for n in 0..201u32 {
            d.one(now);
            now += if n == 100 { 40 * MS } else { 8 * MS };
        }
        assert_eq!(d.line(), "200 presents, 8.0 ms apart, of 100 five under 8.0 and five over 8.0, the longest 40.0");
        assert_eq!(d.line(), "no presents");
        d.one(now);
        assert_eq!(d.line(), "1 presents, 8.0 ms apart, of 100 five under 8.0 and five over 8.0, the longest 8.0");
    }

    #[test]
    fn live_f10_off_disables_mvfg_and_fsr_without_reverting_to_startup() {
        let prev_id = GEN_ID.swap(4, Relaxed);
        let prev_count = GEN_COUNT.swap(2, Relaxed);
        let mut dyn_b = DynamicBetween::new();
        assert_eq!(dyn_b.each(), 2);
        // Simulate live F10 toggle to Off (0): must stay 0 and never revert to startup initial_fg.
        configure(None, Some(0));
        assert_eq!(resolved_pair(), (4, 0));
        assert_eq!(dyn_b.each(), 0);
        // Re-enable live via F10 (FSR 2x):
        configure(Some(2), Some(3));
        assert_eq!(dyn_b.each(), 1);
        configure(None, Some(0));
        assert_eq!(dyn_b.each(), 0);
        GEN_ID.store(prev_id, Relaxed);
        GEN_COUNT.store(prev_count, Relaxed);
    }
}
