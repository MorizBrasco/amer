// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What frame generation ([`super::streamline`]) has to know of each of the engine's frames, from its upscaler's call to its present.
//!
//! The call comes on a thread that records, the present on the one that feeds the queues, and the next frame is recorded meanwhile. So copies of
//! depth and motion are made where the upscaler is called ([`copies`]), they wait with the number of the list they are made in ([`recorded`])
//! until that goes to the card ([`went`]), and the present takes them ([`present`]). (As in larp-dilih 1.2.2, whose code much of this is: GPL-3.0.)
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use super::streamline;
use crate::d3d::err;

const REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COMMON;
/// The state our depth/motion copies rest in between lists, for XeSS FG tagging (`D3D12_RESOURCE_STATE_COMMON`).
pub(super) const XEFG_INPUT_STATE: D3D12_RESOURCE_STATES = REST;
/// What a picture without the interface is in between its uses (`D3D12_RESOURCE_STATE_COMMON`).
const BARE_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COMMON;
/// Copies taken in turn: Streamline / XeSS FG reads a frame's after its present, in work of its own.
/// Slots grow lazily on demand up to `SETS_MAX` and are only reused once `Arc::strong_count == 1`
/// (after both the copy command list AND XeSS FG's post-`Present` retirement fence have completed).
const SETS_MAX: usize = 10;
/// And so many presents nothing it was given goes (Streamline path).
const KEPT: usize = 8;

/// Picks the first idle `Arc<T>` (`strong_count == 1`) starting at `*next`, advancing `*next`.
fn pick_idle<T>(all: &[Arc<T>], next: &mut usize) -> Option<Arc<T>> {
    let len = all.len();
    if len == 0 {
        return None;
    }
    let start = *next % len;
    for offset in 0..len {
        let idx = (start + offset) % len;
        if Arc::strong_count(&all[idx]) == 1 {
            *next = (idx + 1) % len;
            return Some(all[idx].clone());
        }
    }
    None
}

/// Enhanced-barrier layouts for frame-generation owned copies & HUD-less targets. All rest at [`Lie::Home`] (`COMMON`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lie {
    Home,
    CopiedInto,
    Target,
}

impl Lie {
    fn api(self) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT) {
        match self {
            Lie::Home => (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON),
            Lie::CopiedInto => (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_LAYOUT_COPY_DEST),
            Lie::Target => (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET),
        }
    }
}

/// Pure Enhanced Barrier transition for our frame-generation owned textures (never mixes legacy barriers).
///
/// # Safety
/// An open list; every texture in `textures` lies in `from` and lives until the list has run.
unsafe fn turn_enhanced(list: &ID3D12GraphicsCommandList7, textures: &[&ID3D12Resource], from: Lie, to: Lie) {
    let ((sync_before, access_before, layout_before), (sync_after, access_after, layout_after)) = (from.api(), to.api());
    let mut barriers: [D3D12_TEXTURE_BARRIER; 2] = std::array::from_fn(|_| D3D12_TEXTURE_BARRIER::default());
    debug_assert!(textures.len() <= barriers.len());
    for (slot, &texture) in barriers.iter_mut().zip(textures) {
        *slot = D3D12_TEXTURE_BARRIER {
            SyncBefore: sync_before,
            SyncAfter: sync_after,
            AccessBefore: access_before,
            AccessAfter: access_after,
            LayoutBefore: layout_before,
            LayoutAfter: layout_after,
            // SAFETY: borrowed pointer the barrier never releases.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
        };
    }
    let group = [D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: textures.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: barriers.as_ptr() },
    }];
    // SAFETY: arrays live for the call; caller guarantees list & textures are valid.
    unsafe { list.Barrier(&group) };
}

fn held<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether there is somebody to give all this to.
pub(crate) fn on() -> bool {
    super::xefg::on() || (streamline::count() > 0 && streamline::reflex_ready()) || super::between::active()
}

/// A texture's change of state in the older kind of barrier, which Streamline's own are of as well.
///
/// # Safety
/// An open list; the texture is ours, in `from`, and lives until the list has run.
pub(super) unsafe fn turn(list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer the barrier never releases.
                pResource: unsafe { std::mem::transmute_copy(texture) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: from,
                StateAfter: to,
            }),
        },
    };
    // SAFETY: the caller's.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

fn texture_common(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC1) -> Result<ID3D12Resource, String> {
    let device10: ID3D12Device10 = device.cast().map_err(err("a device that knows layouts"))?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain Enhanced-Barrier `COMMON` texture creation.
    unsafe {
        device10.CreateCommittedResource3(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            desc,
            D3D12_BARRIER_LAYOUT_COMMON,
            None,
            None,
            None,
            &mut made,
        )
    }
    .map_err(err("a texture for frame generation"))?;
    made.ok_or_else(|| "no texture for frame generation".into())
}

/// Copies of a frame's depth and motion.
pub(crate) struct Copies {
    depth: ID3D12Resource,
    motion: ID3D12Resource,
    of: [(u64, u32, i32, u16, bool); 2],
}

struct Sets {
    all: Vec<Arc<Copies>>,
    next: usize,
}
static SETS_MADE: Mutex<Sets> = Mutex::new(Sets { all: Vec::new(), next: 0 });

/// What the upscaler's call says of a frame.
#[derive(Clone, Copy)]
pub(crate) struct Said {
    pub(crate) render: [u32; 2],
    /// The part of the motion texture that is used.
    pub(crate) motion_size: [u32; 2],
    pub(crate) motion_scale: [f32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) planes: [f32; 2],
    pub(crate) fov: f32,
    pub(crate) depth_inverted: bool,
    pub(crate) motion_jittered: bool,
}

/// A frame, from its upscaler's call to its present.
pub(super) struct Inputs {
    pub(super) copies: Arc<Copies>,
    pub(super) said: Said,
    camera: Option<Camera>,
}

impl Inputs {
    pub(super) fn depth(&self) -> &ID3D12Resource {
        &self.copies.depth
    }

    pub(super) fn motion(&self) -> &ID3D12Resource {
        &self.copies.motion
    }

    /// Camera projection/view of this frame, if valid (used by FSR `earlier_depth` reprojection).
    pub(super) fn view(&self) -> Option<View> {
        self.camera
            .as_ref()
            .and_then(|c| View::of(c, self.said.planes, self.said.fov, self.said.depth_inverted))
    }

    /// World-space camera `(right, up, forward, position)` for FSR 3.1/4 FG, or identity axes if unavailable.
    pub(super) fn camera_axes(&self) -> [[f32; 3]; 4] {
        self.view()
            .map_or([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 0.0]], |v| v.axes())
    }
}

static PENDING: Mutex<Vec<(u64, Inputs)>> = Mutex::new(Vec::new());
static ANY: AtomicBool = AtomicBool::new(false);
static WENT: Mutex<Option<Inputs>> = Mutex::new(None);
/// Frames with nothing of this at their present; with it but without a camera; lists that never went; busy slot skips.
static WITHOUT: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static LOST: AtomicU64 = AtomicU64::new(0);
static COPIES_BUSY: AtomicU64 = AtomicU64::new(0);
static BARE_BUSY: AtomicU64 = AtomicU64::new(0);

/// Records copies of depth and motion, bracketing both source textures from `COMMON` into
/// `COPY_SOURCE` and back. Never overwrites a copy pair still held by an in-flight copy list
/// or XeSS FG post-`Present` fence (`Arc::strong_count > 1`).
///
/// # Safety
/// An open list, which both textures are at home (`COMMON`) for; they live until it has run.
pub(crate) unsafe fn copies(list: &ID3D12GraphicsCommandList7, depth: &ID3D12Resource, motion: &ID3D12Resource) -> Result<Arc<Copies>, String> {
    super::xefg::reap_retired();
    let device = &super::card::get().ok_or("there is no device")?.device;
    // SAFETY: descriptions of live textures.
    let descs = unsafe { [depth.GetDesc(), motion.GetDesc()] };
    let of = descs.each_ref().map(|d| (d.Width, d.Height, d.Format.0, d.MipLevels, d.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)));
    let set = {
        let mut sets_guard = held(&SETS_MADE);
        let sets = &mut *sets_guard;
        if sets.all.first().is_some_and(|c| c.of != of) {
            // (Who still has one keeps it.)
            (sets.all, sets.next) = (Vec::new(), 0);
        }
        if let Some(idle) = pick_idle(&sets.all, &mut sets.next) {
            idle
        } else if sets.all.len() < SETS_MAX {
            let like = |desc: D3D12_RESOURCE_DESC| D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: desc.Width,
                Height: desc.Height,
                DepthOrArraySize: 1,
                MipLevels: desc.MipLevels,
                Format: desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                ..Default::default()
            };
            let [d, m] = descs.map(like);
            let made = Arc::new(Copies { depth: texture_common(device, &d)?, motion: texture_common(device, &m)?, of });
            sets.all.push(made.clone());
            sets.next = 0;
            made
        } else {
            COPIES_BUSY.fetch_add(1, Relaxed);
            return Err(format!("all {SETS_MAX} frame-generation copy pairs are still in use"));
        }
    };
    // SAFETY: sources rest in `COMMON` (implicit COPY_SOURCE promotion, matching Tequila `generate.rs:593-599`
    // without mixing Enhanced & Legacy barriers on post-NGX sources); ours transition with pure Enhanced Barriers.
    unsafe {
        turn_enhanced(list, &[&set.depth, &set.motion], Lie::Home, Lie::CopiedInto);
        list.CopyResource(&set.depth, depth);
        list.CopyResource(&set.motion, motion);
        turn_enhanced(list, &[&set.depth, &set.motion], Lie::CopiedInto, Lie::Home);
    }
    Ok(set)
}

/// Copies that were not made: the frame has none between it and the one before.
pub(crate) fn failed(why: &str) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!("frame generation: no copies of a frame's depth and motion: {why} (said once)");
    }
}

/// They were recorded into the list of this number, on the thread that draws the frame.
pub(crate) fn recorded(list: u64, copies: Arc<Copies>, said: Said) {
    let inputs = Inputs { copies, said, camera: camera() };
    let mut pending = held(&PENDING);
    if pending.len() >= 8 {
        pending.remove(0);
        LOST.fetch_add(1, Relaxed);
    }
    pending.push((list, inputs));
    ANY.store(true, Relaxed);
}

/// The list of this number goes to the card, on the thread that presents.
/// Returns a clone of its `Arc<Copies>` so `Submission` can hold it on `Landing` until the GPU
/// finishes executing the copy list (preventing premature reuse even if `WENT` is superseded).
pub(super) fn went(list: u64) -> Option<Arc<Copies>> {
    if !ANY.load(Relaxed) {
        return None;
    }
    let mut pending = held(&PENDING);
    if let Some(i) = pending.iter().position(|(n, _)| *n == list) {
        let (_, mut inputs) = pending.remove(i);
        let held_copies = inputs.copies.clone();
        let mut went = held(&WENT);
        // (A frame that was never shown: that it began anew still counts.)
        inputs.said.reset |= went.as_ref().is_some_and(|before| before.said.reset);
        *went = Some(inputs);
        ANY.store(!pending.is_empty(), Relaxed);
        return Some(held_copies);
    }
    None
}

/// The frame that is about to be shown.
pub(super) fn take() -> Option<Inputs> {
    held(&WENT).take()
}

/// One HUD-less picture slot; kept in an `Arc` so [`Bare::next`] never overwrites a slot still
/// referenced by XeSS FG's post-`Present` retirement fence or Streamline's `GIVEN` ring.
pub(crate) struct BareSlot {
    pub(super) texture: ID3D12Resource,
    pub(super) view: D3D12_CPU_DESCRIPTOR_HANDLE,
}

/// Pictures without the interface, leased by GPU completion: what is generated is generated from them, and the interface stays as it is.
pub(super) struct Bare {
    of: ([u32; 2], DXGI_FORMAT),
    desc: D3D12_RESOURCE_DESC1,
    all: Vec<Arc<BareSlot>>,
    _views: ID3D12DescriptorHeap,
    first: usize,
    step: usize,
    next: usize,
}

impl Bare {
    pub(super) fn next(there: &mut Option<Bare>, device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Result<Arc<BareSlot>, String> {
        super::xefg::reap_retired();
        if there.as_ref().is_none_or(|b| b.of != (size, format)) {
            *there = Some(Bare::new(device, size, format)?);
        }
        let b = there.as_mut().ok_or("just made")?;
        if let Some(idle) = pick_idle(&b.all, &mut b.next) {
            return Ok(idle);
        }
        if b.all.len() < SETS_MAX {
            let idx = b.all.len();
            let made = texture_common(device, &b.desc)?;
            let view = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: b.first + b.step * idx };
            // SAFETY: heap was created with `SETS_MAX` RTV descriptors and `idx < SETS_MAX`.
            unsafe { device.CreateRenderTargetView(&made, None, view) };
            let slot = Arc::new(BareSlot { texture: made, view });
            b.all.push(slot.clone());
            b.next = 0;
            return Ok(slot);
        }
        BARE_BUSY.fetch_add(1, Relaxed);
        Err(format!("all {SETS_MAX} HUD-less frame-generation textures are still in use"))
    }

    fn new(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Result<Bare, String> {
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: size[0].into(),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let heap = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: SETS_MAX as u32, ..Default::default() };
        // SAFETY: plain heap creation; textures are allocated lazily on demand up to `SETS_MAX`.
        unsafe {
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&heap).map_err(err("views for frame generation"))?;
            let first = views.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            Ok(Bare { of: (size, format), desc, all: Vec::with_capacity(SETS_MAX), _views: views, first, step, next: 0 })
        }
    }

    /// Transitions our HUD-less target from `COMMON` into `RENDER_TARGET` via Enhanced Barriers.
    ///
    /// # Safety
    /// Open list; `texture` rests at `COMMON` and lives until the list has run.
    pub(super) unsafe fn begins(list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource) {
        // SAFETY: the caller's.
        unsafe { turn_enhanced(list, &[texture], Lie::Home, Lie::Target) };
    }

    /// Transitions our HUD-less target from `RENDER_TARGET` back to `COMMON` via Enhanced Barriers.
    ///
    /// # Safety
    /// Open list; `texture` is in `RENDER_TARGET` and lives until the list has run.
    pub(super) unsafe fn ends(list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource) {
        // SAFETY: the caller's.
        unsafe { turn_enhanced(list, &[texture], Lie::Target, Lie::Home) };
    }
}

type Given = Option<(Arc<Copies>, Option<Arc<BareSlot>>)>;
static GIVEN: Mutex<VecDeque<Given>> = Mutex::new(VecDeque::new());
static EARLIER: Mutex<Option<View>> = Mutex::new(None);

/// Right before the present of the frame `number`: Streamline is given what there is of it. `bare`: its picture without the interface.
pub(super) fn present(number: u64, inputs: Option<Inputs>, bare: Option<Arc<BareSlot>>, size: [u32; 2], buffers: u32) {
    if !on() {
        return;
    }
    let mut earlier = held(&EARLIER);
    let view = inputs.as_ref().and_then(|i| View::of(i.camera.as_ref()?, i.said.planes, i.said.fov, i.said.depth_inverted));
    let camera = view.as_ref().map(|view| for_streamline(view, earlier.as_ref().unwrap_or(view)));
    match &inputs {
        None => WITHOUT.fetch_add(1, Relaxed),
        Some(_) => NO_CAMERA.fetch_add(camera.is_none().into(), Relaxed),
    };
    let frame = inputs.as_ref().map(|i| streamline::Frame {
        depth: &i.copies.depth,
        vectors: &i.copies.motion,
        render: i.said.render,
        vectors_size: i.said.motion_size,
        vectors_scale: i.said.motion_scale,
        jitter: i.said.jitter,
        // (Also where there is no frame before that the camera came from.)
        reset: i.said.reset || (camera.is_some() && earlier.is_none()),
        planes: i.said.planes,
        fov: i.said.fov,
        depth_inverted: i.said.depth_inverted,
        vectors_jittered: i.said.motion_jittered,
        camera,
        hudless: bare.as_ref().map(|t| (&t.texture, BARE_REST.0 as u32)),
    });
    let generated = streamline::present(number, frame.as_ref(), size, buffers, streamline::count());
    *earlier = if generated { view } else { None };
    let mut given = held(&GIVEN);
    given.push_back(inputs.map(|i| (i.copies, bare)));
    while given.len() > KEPT {
        given.pop_front();
    }
}

/// Tags the frame's depth, motion vectors, optional HUD-less picture, and camera matrices
/// on `list` for Intel XeSS frame generation (before `list` is closed and submitted).
///
/// # Safety
/// `list` must be open and submitted on the graphics queue before `Present()`.
pub(super) unsafe fn tag_xefg(list: &ID3D12GraphicsCommandList7, inputs: Option<&Inputs>, bare: Option<&ID3D12Resource>, size: [u32; 2]) {
    let camera = inputs
        .and_then(|i| View::of(i.camera.as_ref()?, i.said.planes, i.said.fov, i.said.depth_inverted))
        .map(|v| (single(&v.from_world), single(&v.to_clip)));
    match inputs {
        None => WITHOUT.fetch_add(1, Relaxed),
        Some(_) => NO_CAMERA.fetch_add(camera.is_none().into(), Relaxed),
    };
    let frame = inputs.map(|i| super::xefg::TagFrame {
        depth: &i.copies.depth,
        vectors: &i.copies.motion,
        render: i.said.render,
        vectors_size: i.said.motion_size,
        vectors_scale: i.said.motion_scale,
        jitter: i.said.jitter,
        reset: i.said.reset,
        depth_inverted: i.said.depth_inverted,
        vectors_jittered: i.said.motion_jittered,
        vectors_at_output: i.said.motion_size != i.said.render,
        camera,
    });
    // SAFETY: caller guarantees `list` is open and tagged resources stay alive until post-Present fence.
    unsafe { super::xefg::tag(list, frame.as_ref(), bare.map(|b| (b, BARE_REST)), size) };
}

/// Extracts the owned `Arc<Copies>` from `Inputs` so XeSS FG can hold it until its post-`Present` fence completes.
pub(super) fn copies_of(inputs: Option<Inputs>) -> Option<Arc<Copies>> {
    inputs.map(|i| i.copies)
}

/// Raw frame-generation counters `(without, no_camera, lost, copies_busy, bare_busy)` for F6 diagnostics.
pub(super) fn diag_counters() -> [u64; 5] {
    [&WITHOUT, &NO_CAMERA, &LOST, &COPIES_BUSY, &BARE_BUSY].map(|n| n.load(Relaxed))
}

/// Active frame generation multiplier & backend label (`"XeSS"`, `"DLSS"`, `"FSR"`, `"MVFG"`) for F9 HUD.
pub(crate) fn shown_for_one_with_name() -> Option<(f32, &'static str)> {
    if let Some(m) = super::xefg::shown_for_one() {
        return Some((m, "XeSS"));
    }
    if let Some(m) = streamline::shown_for_one() {
        return Some((m, "DLSS"));
    }
    if let Some((m, name)) = super::between::shown_for_one_with_name() {
        return Some((m, name));
    }
    None
}

/// What the log says of it now and then.
pub(super) fn line() -> Option<String> {
    let said = super::xefg::line().or_else(streamline::line).or_else(super::between::line)?;
    let [without, blind, lost, copies_busy, bare_busy] = diag_counters();
    let busy = if copies_busy + bare_busy > 0 { format!(", {copies_busy}/{bare_busy} busy skips") } else { String::new() };
    Some(format!("{said}; {without} frames had no depth and motion, {blind} no camera, {lost} lists never went{busy}"))
}

/// The engine's camera: its place in the world (rows: right, up, back, position), and how it sees.
#[derive(Clone, Copy, Debug)]
struct Camera {
    matrix: [[f32; 4]; 4],
    near: f32,
    far: f32,
    fov_degrees: f32,
    aspect: f32,
}

/// The one the calling thread draws with: that of the engine's viewport its last pass takes the upscaler's planes from.
fn camera() -> Option<Camera> {
    let base = super::hooks::base()?;
    let v = crate::engine::places().ok()?.viewports?;
    let block = crate::engine::thread_block();
    if block == 0 {
        return None;
    }
    // SAFETY: the thread's own data and the engine's, where the table for this build says they are; the number is held to what there is.
    unsafe {
        let flags = ((block + v.thread_flags) as *const u32).read_unaligned();
        let index = ((base + v.index[usize::from(flags & v.thread_mask != 0)]) as *const i32).read_volatile();
        if !(0..16).contains(&index) {
            return None;
        }
        let record = base + v.table + index as usize * v.record;
        let matrix = ((record + v.camera) as *const [[f32; 4]; 4]).read_volatile();
        let [near, far, fov_degrees, aspect] = ((record + v.perspective) as *const [f32; 4]).read_volatile();
        Some(Camera { matrix, near, far, fov_degrees, aspect })
    }
}

fn for_streamline(view: &View, before: &View) -> streamline::Camera {
    let [right, up, forward, position] = view.axes();
    streamline::Camera {
        view_to_clip: single(&view.to_clip),
        clip_to_view: single(&view.from_clip),
        clip_to_prev_clip: single(&view.clip_to_clip_of(before)),
        prev_clip_to_clip: single(&before.clip_to_clip_of(view)),
        position,
        up,
        right,
        forward,
        near: view.near,
        far: view.far,
        fov: view.fov,
        aspect: view.aspect,
    }
}

type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// A camera as the feature wants it. Vectors are rows and a matrix stands
/// to their right, as in the title: translation in the fourth row.
#[derive(Clone, Copy)]
pub(super) struct View {
    /// Camera space to the world, and back.
    pub(super) to_world: M4,
    pub(super) from_world: M4,
    /// Camera space to clip space without jitter, and back.
    pub(super) to_clip: M4,
    pub(super) from_clip: M4,
    pub(super) near: f32,
    pub(super) far: f32,
    /// Radians.
    pub(super) fov: f32,
    pub(super) aspect: f32,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names.
    fn of(camera: &Camera, planes: [f32; 2], fov_given: f32, depth_inverted: bool) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        // The dispatch's planes and field of view come from this record.
        let (least, most) = (f64::from(planes[0].min(planes[1])), f64::from(planes[0].max(planes[1])));
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(close(near, least) && close(far, most) && close(fov, f64::from(fov_given))) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        // The inverse of a rotation and a translation.
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        // The camera looks down its negative third axis; depth runs from 0
        // at the near plane to 1 at the far one, or the other way round.
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    /// This camera turned where it stands, to look as `from_world` (a world
    /// to view matrix) does; its place in that is not read, so the step

    /// This camera's clip space to `other`'s.
    fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    /// This camera's clip space to `other`'s, in single precision for GPU shaders (`earlier_depth.hlsl`).
    pub(super) fn to_earlier(&self, earlier: &View) -> [[f32; 4]; 4] {
        single(&self.clip_to_clip_of(earlier))
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    pub(super) fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

/// A list of ours and its allocator, and our fence's value behind its

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32) -> Camera {
        let matrix = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [x, 0.0, 0.0, 1.0]];
        Camera { matrix, near: 0.1, far: 1000.0, fov_degrees: 60.0, aspect: 16.0 / 9.0 }
    }

    fn seen(p: [f64; 3], view: &View) -> [f64; 4] {
        let v = mul(&[[p[0], p[1], p[2], 1.0], [0.0; 4], [0.0; 4], [0.0; 4]], &mul(&view.from_world, &view.to_clip))[0];
        [v[0] / v[3], v[1] / v[3], v[2] / v[3], v[3]]
    }

    #[test]
    fn a_point_is_found_where_it_was_the_frame_before() {
        let view = |x| View::of(&at(x), [0.1, 1000.0], 60f32.to_radians(), true).unwrap();
        let (now, before) = (view(1.0), view(0.0));
        let point = [2.0, 1.0, -10.0];
        let [x, y, z, _] = seen(point, &now);
        let there = mul(&[[x, y, z, 1.0], [0.0; 4], [0.0; 4], [0.0; 4]], &now.clip_to_clip_of(&before))[0];
        let was = seen(point, &before);
        assert!((0..3).all(|i| (there[i] / there[3] - was[i]).abs() < 1e-6), "{there:?} {was:?}");
        assert!(was[0] > x, "it was further to the right before the camera went there");
    }

    #[test]
    fn a_camera_of_another_picture_is_none() {
        assert!(View::of(&at(0.0), [0.1, 500.0], 60f32.to_radians(), true).is_none());
        assert!(View::of(&at(0.0), [1000.0, 0.1], 50f32.to_radians(), true).is_none());
    }

    #[test]
    fn pick_idle_never_overwrites_held_slots() {
        let slots: Vec<Arc<usize>> = (0..3).map(Arc::new).collect();
        let mut next = 0;
        let a = pick_idle(&slots, &mut next).expect("slot 0 idle");
        assert_eq!(*a, 0);
        let b = pick_idle(&slots, &mut next).expect("slot 1 idle");
        assert_eq!(*b, 1);
        let c = pick_idle(&slots, &mut next).expect("slot 2 idle");
        assert_eq!(*c, 2);
        // All 3 slots are held (strong_count == 2): must return None rather than overwriting slot 0.
        assert!(pick_idle(&slots, &mut next).is_none());
        // Release slot 1 (out of order): must pick slot 1 and still skip 0 and 2.
        drop(b);
        let reused = pick_idle(&slots, &mut next).expect("slot 1 released");
        assert_eq!(*reused, 1);
        assert!(pick_idle(&slots, &mut next).is_none());
        drop((a, c, reused));
    }
}
