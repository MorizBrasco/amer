// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The layouts of our textures in the list being recorded, and the barriers between its commands (`docs/PC_RENDER.md`, "Barriers").
//!
//! The rule that keeps lists independent of each other: every texture is at **home** (`COMMON`) when a list begins and when it ends. Home
//! is good for reading and copying on any queue, so only three things leave it: what shaders write, targets, and depth.
//!
//! * What shaders write is what the engine says: its barriers, and its note of the first state it wants a texture in in a segment
//!   ([`Tracker::state`]). That is remembered over the ends of our lists ([`Tracker::enter`]).
//! * A target is one as long as it is bound ([`Tracker::bind`]): the next draw into something else, a dispatch or a copy takes it back to
//!   what the engine said of it. So the engine's own barriers for its targets are not needed, and neither is its book-keeping of them.
//!
//! What a barrier waits for is everything in front of it: the engine's own lists do that too where it counts (its caches are flushed whole),
//! and it is right for every case. It costs this card 1 us, and no less with fewer stages. What does count is that a texture's barrier says
//! exactly what is done in the layout it is written in ([`Layout::uses`]): "anything by anybody" on both sides took 2.6 us instead of a half
//! (measured in `barriers_cost.rs`), and there are some hundred in a frame.
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::decode::Part;
use super::fast::Map;
use super::poolheap;
use super::shared::{Held, Life, Who};
use super::textures::Tex;

/// A layout a texture of ours can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum Layout {
    Home,
    /// Shaders write it.
    Written,
    Target,
    Depth,
    /// Depth that is tested against and may be read by shaders at the same time.
    DepthRead,
    /// Aliasing acquire (`UNDEFINED` + `DISCARD`): previous heap contents belonged to another texture (`super::shared`).
    Nothing,
}

impl Layout {
    fn api(self) -> D3D12_BARRIER_LAYOUT {
        match self {
            Layout::Home => D3D12_BARRIER_LAYOUT_COMMON,
            Layout::Written => D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
            Layout::Target => D3D12_BARRIER_LAYOUT_RENDER_TARGET,
            Layout::Depth => D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE,
            Layout::DepthRead => D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ,
            Layout::Nothing => D3D12_BARRIER_LAYOUT_UNDEFINED,
        }
    }

    /// Who does something with a texture in this layout, and what.
    fn uses(self) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS) {
        match self {
            // (Read by anybody, and copied from and into.)
            Layout::Home => (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON),
            Layout::Written => (
                D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW.0),
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            ),
            Layout::Target => (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET),
            Layout::Depth => (D3D12_BARRIER_SYNC_DEPTH_STENCIL, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE),
            Layout::DepthRead => (
                D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_DEPTH_STENCIL.0 | D3D12_BARRIER_SYNC_ALL_SHADING.0),
                D3D12_BARRIER_ACCESS(D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ.0 | D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0),
            ),
            // Preceding memory/aliasing sync already flushed the displaced resource.
            Layout::Nothing => (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_NO_ACCESS),
        }
    }
}

/// A part of a texture: levels, slices and planes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub(crate) mips: [u32; 2],
    pub(crate) slices: [u32; 2],
    pub(crate) planes: [u32; 2],
}

/// `[mips, slices, planes]` of a texture.
fn shape(tex: &Tex) -> [u32; 3] {
    [tex.title.mips.max(1), tex.title.slices(), tex.planes.max(1)]
}

impl Range {
    pub(crate) fn whole(tex: &Tex) -> Range {
        let [m, s, p] = shape(tex);
        Range { mips: [0, m], slices: [0, s], planes: [0, p] }
    }

    /// The engine's short form of a part (`+0x4dbe170`): first level, plane and slice; their numbers; the texture's levels, or everything.
    pub(crate) fn of_engine(words: [u16; 3], tex: &Tex) -> Range {
        if words[2] >= 0xf000 {
            return Range::whole(tex);
        }
        let [first, count, _] = words.map(u32::from);
        Range { mips: [first & 0xf, count & 0xf], slices: [first >> 5, count >> 5], planes: [first >> 4 & 1, 1 + (count >> 4 & 1)] }.within(tex)
    }

    /// A barrier's `D3D12_BARRIER_SUBRESOURCE_RANGE`.
    pub(crate) fn of_barrier(sub: [u32; 6], tex: &Tex) -> Range {
        let [mips, slices, _] = shape(tex);
        if sub[1] != 0 {
            return Range { mips: [sub[0], sub[1]], slices: [sub[2], sub[3]], planes: [sub[4], sub[5]] }.within(tex);
        }
        if sub[0] == u32::MAX {
            return Range::whole(tex);
        }
        Range::one(sub[0], mips, slices).within(tex)
    }

    /// The subresource of number `n`.
    pub(crate) fn one(n: u32, mips: u32, slices: u32) -> Range {
        Range { mips: [n % mips, 1], slices: [n / mips % slices, 1], planes: [n / (mips * slices), 1] }
    }

    /// What a target view names, of plane `plane`.
    pub(crate) fn of_part(part: &Part, plane: u32) -> Range {
        Range { mips: [part.first_mip, part.mips], slices: [part.first_slice, part.slices], planes: [plane, 1] }
    }

    fn within(self, tex: &Tex) -> Range {
        let cut = |[first, count]: [u32; 2], of: u32| {
            let first = first.min(of);
            [first, count.min(of - first)]
        };
        let [m, s, p] = shape(tex);
        Range { mips: cut(self.mips, m), slices: cut(self.slices, s), planes: cut(self.planes, p) }
    }

    /// The numbers of its subresources in a texture of `mips` levels and `slices` slices.
    fn each(self, mips: u32, slices: u32) -> impl Iterator<Item = usize> {
        let run = |[first, count]: [u32; 2]| first..first + count;
        run(self.planes).flat_map(move |p| run(self.slices).flat_map(move |s| run(self.mips).map(move |m| (m + mips * (s + slices * p)) as usize)))
    }

    fn api(self) -> D3D12_BARRIER_SUBRESOURCE_RANGE {
        D3D12_BARRIER_SUBRESOURCE_RANGE {
            IndexOrFirstMipLevel: self.mips[0],
            NumMipLevels: self.mips[1],
            FirstArraySlice: self.slices[0],
            NumArraySlices: self.slices[1],
            FirstPlane: self.planes[0],
            NumPlanes: self.planes[1],
        }
    }
}

struct State {
    tex: Arc<Tex>,
    /// Of each subresource: the layout it has, and the one the engine said.
    now: Box<[Layout]>,
    want: Box<[Layout]>,
    /// The list being recorded may write it.
    wrote: bool,
    /// Shared-heap ownership state within this segment (`super::shared`).
    has: Has,
    /// Pending `begins()` to execute on the next `enter()`.
    due: bool,
}

/// What a segment knows about a shared texture's backing memory ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Has {
    /// Inherited from earlier lists.
    Unknown,
    /// Inherited and already read in this segment.
    Read,
    /// Owned by this texture.
    Own,
    /// Displaced by another texture in this segment.
    Lost,
}

/// A bound target: the texture, its part and the layout it must have.
#[derive(Clone)]
pub(crate) struct Bound {
    pub(crate) tex: Arc<Tex>,
    pub(crate) range: Range,
    pub(crate) layout: Layout,
}

impl Bound {
    /// For people.
    pub(crate) fn says(&self) -> String {
        format!("tex{}:{:?}", self.tex.id, self.layout)
    }
}

/// One texture barrier to come. Of a depth texture whose twins shaders write ([`Tex::twins`]), [`Layout::Written`] is the twins': the texture
/// itself is at home meanwhile, and the texels go to the other side when that one is next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Change {
    resource: usize,
    /// What shaders write in place of each of its planes (0: the texture has none such).
    twins: [usize; 2],
    /// The levels and slices there are.
    of: [u32; 2],
    from: Layout,
    to: Layout,
    /// `None`: all of it.
    range: Option<Range>,
    /// Emit `LayoutBefore = UNDEFINED` with `poolheap::discard_flag_for(tex_flags)`.
    discard: bool,
    /// Clear pooled RT to zero via `ClearRenderTargetView` during discard (`LARP_CLEAR_POOLED_RT`).
    clear_rt: bool,
    tex_flags: u32,
    tex_format: u32,
}

/// The texture barriers to come. Those of one batch go into one call, in no order; what changes a part a second time waits for the next.
#[derive(Default)]
struct Pending {
    changes: Vec<Change>,
    /// Where the last batch begins, and those before it.
    batch: usize,
    before: Vec<usize>,
    /// True once a preceding barrier batch in this `emit()` already fenced prior work.
    fenced: bool,
}

impl Pending {
    /// Ends the current batch so subsequent aliasing discards execute in a separate `Barrier()` call after prior flushes.
    fn breaks(&mut self) {
        self.before.push(self.batch);
        self.batch = self.changes.len();
        self.fenced = true;
    }

    /// True if the current batch already touches any of `resources`.
    fn has(&self, resources: &[usize]) -> bool {
        self.changes[self.batch..].iter().any(|c| resources.contains(&c.resource))
    }

    /// `true`: two changes of a part took each other back, but what was written between must still be seen.
    fn push(&mut self, c: Change) -> bool {
        if c.discard {
            if !self.changes[self.batch..].is_empty() {
                self.before.push(self.batch);
                self.batch = self.changes.len();
            }
            self.changes.push(c);
            return false;
        }
        if let Some(i) = self.changes[self.batch..].iter().position(|o| o.resource == c.resource && o.meets(&c)) {
            let i = self.batch + i;
            if self.changes[i].range == c.range && !self.changes[i].clear_rt && !self.changes[i].discard && self.changes[i].twins == c.twins {
                debug_assert_eq!(self.changes[i].to, c.from);
                self.changes[i].to = c.to;
                if !self.changes[i].discard && self.changes[i].from == c.to {
                    self.changes.swap_remove(i);
                    return true;
                }
                return false;
            }
            self.before.push(self.batch);
            self.batch = self.changes.len();
        }
        self.changes.push(c);
        false
    }
}

/// One texture barrier from `D3D12_BARRIER_LAYOUT_UNDEFINED` (aliasing acquire / discard).
fn discard_barrier(resource: usize, to: Layout, range: Option<Range>, tex_flags: u32) -> D3D12_TEXTURE_BARRIER {
    let (after, does) = to.uses();
    D3D12_TEXTURE_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_ALL,
        SyncAfter: after,
        AccessBefore: D3D12_BARRIER_ACCESS_NO_ACCESS,
        AccessAfter: does,
        LayoutBefore: D3D12_BARRIER_LAYOUT_UNDEFINED,
        LayoutAfter: to.api(),
        // SAFETY: the texture's own pointer, which its state keeps alive; it is only lent (nothing counts it).
        pResource: unsafe { std::mem::transmute::<usize, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(resource) },
        Subresources: range.map_or(D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() }, Range::api),
        Flags: poolheap::discard_flag_for(tex_flags),
    }
}

/// One texture barrier.
fn barrier(resource: usize, from: Layout, to: Layout, range: Option<Range>) -> D3D12_TEXTURE_BARRIER {
    debug_assert_ne!(from, Layout::Nothing, "Layout::Nothing must use discard_barrier with tex_flags");
    let ((before, wrote), (after, does)) = (from.uses(), to.uses());
    raw_barrier(resource, before, wrote, from.api(), after, does, to.api(), range)
}

/// One texture barrier with explicit sync/access/layout on both sides (used for copy-bracketed depth-twin hand-overs).
#[expect(clippy::too_many_arguments, reason = "maps 1:1 to D3D12_TEXTURE_BARRIER fields")]
fn raw_barrier(
    resource: usize,
    sync_before: D3D12_BARRIER_SYNC,
    access_before: D3D12_BARRIER_ACCESS,
    layout_before: D3D12_BARRIER_LAYOUT,
    sync_after: D3D12_BARRIER_SYNC,
    access_after: D3D12_BARRIER_ACCESS,
    layout_after: D3D12_BARRIER_LAYOUT,
    range: Option<Range>,
) -> D3D12_TEXTURE_BARRIER {
    D3D12_TEXTURE_BARRIER {
        SyncBefore: sync_before,
        SyncAfter: sync_after,
        AccessBefore: access_before,
        AccessAfter: access_after,
        LayoutBefore: layout_before,
        LayoutAfter: layout_after,
        // SAFETY: the texture's own pointer, which its state keeps alive; it is only lent (nothing counts it).
        pResource: unsafe { std::mem::transmute::<usize, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(resource) },
        Subresources: range.map_or(D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() }, Range::api),
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }
}

/// One call's barriers: everything written so far is seen (`memory`), and these layouts change.
fn put(list: &ID3D12GraphicsCommandList7, memory: bool, textures: &[D3D12_TEXTURE_BARRIER]) -> bool {
    let all = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_ALL,
        SyncAfter: D3D12_BARRIER_SYNC_ALL,
        AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
        AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
    };
    let mut groups: [D3D12_BARRIER_GROUP; 2] = [D3D12_BARRIER_GROUP::default(), D3D12_BARRIER_GROUP::default()];
    let mut n = 0usize;
    if memory {
        groups[n] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &all },
        };
        n += 1;
    }
    if !textures.is_empty() {
        groups[n] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr() },
        };
        n += 1;
    }
    if n > 0 {
        // SAFETY: the arrays live for the call, the textures in the tracker's states.
        unsafe { list.Barrier(&groups[..n]) };
    }
    n > 0
}

/// Acquires shared heap memory for `these` textures in a prepended command list (`submit::in_front`):
/// drains all preceding queue work, then emits `UNDEFINED -> COMMON` (`DISCARD` on RT/DS only per Enhanced Barriers spec).
pub(crate) fn take_into_use<'a>(list: &ID3D12GraphicsCommandList7, these: impl Iterator<Item = &'a Tex>) {
    let changes: Vec<_> = these
        .map(|t| discard_barrier(windows::core::Interface::as_raw(&t.resource) as usize, Layout::Home, None, t.flags))
        .collect();
    if changes.is_empty() {
        return;
    }
    put(list, true, &[]);
    put(list, false, &changes);
}

/// Has `f` record what shaders write into all of some textures that are at home, and brings them back there.
pub(super) fn written<const N: usize>(list: &ID3D12GraphicsCommandList7, these: [&Tex; N], f: impl FnOnce()) {
    let turn = |from, to| put(list, false, &these.map(|t| barrier(windows::core::Interface::as_raw(&t.resource) as usize, from, to, None)));
    turn(Layout::Home, Layout::Written);
    f();
    turn(Layout::Written, Layout::Home);
}

/// Copies the active UAV-viewed planes of a texture whose twins take over, or give back.
fn hand_over(list: &ID3D12GraphicsCommandList7, c: &Change) {
    let [mips, slices] = c.of;
    for i in c.parts().each(mips, slices) {
        let (plane, of_plane) = (i as u32 / (mips * slices), i as u32 % (mips * slices));
        let twin_res = c.twins.get(plane as usize).copied().unwrap_or(0);
        if twin_res == 0 {
            continue;
        }
        let place = |resource: usize, part: u32| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as in [`barrier`].
            pResource: unsafe { std::mem::transmute::<usize, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part },
        };
        // (A twin has the one plane it stands for.)
        let (own, twin) = (place(c.resource, i as u32), place(twin_res, of_plane));
        let (to, from) = if c.to == Layout::Written { (twin, own) } else { (own, twin) };
        // SAFETY: a plane and a texture of the same shape and family, both at home.
        unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
}

impl Change {
    /// Planes in this change that have an active UAV twin (`twins[plane] != 0`).
    fn active_planes(&self) -> impl Iterator<Item = u32> {
        let p = self.parts().planes;
        let twins = self.twins;
        (p[0]..p[0] + p[1]).filter(move |&plane| twins.get(plane as usize).copied().unwrap_or(0) != 0)
    }

    /// It hands the texels to the twins or back.
    fn hands_over(&self) -> bool {
        (self.from == Layout::Written) != (self.to == Layout::Written) && self.active_planes().next().is_some()
    }

    /// The part it is of, of a texture with twins.
    fn parts(&self) -> Range {
        let planes = 1 + u32::from(self.twins[1] != 0);
        self.range.unwrap_or(Range { mips: [0, self.of[0]], slices: [0, self.of[1]], planes: [0, planes] })
    }

    /// The barriers of the active twins for its part.
    fn of_twins(&self, from: Layout, to: Layout) -> impl Iterator<Item = D3D12_TEXTURE_BARRIER> {
        let (twins, of) = (self.twins, self.range);
        self.active_planes().map(move |plane| barrier(twins[plane as usize], from, to, of.map(|r| Range { planes: [0, 1], ..r })))
    }

    /// The barriers of the active twins with explicit copy sync/access.
    fn of_twins_raw(
        &self,
        sync_before: D3D12_BARRIER_SYNC,
        access_before: D3D12_BARRIER_ACCESS,
        layout_before: D3D12_BARRIER_LAYOUT,
        sync_after: D3D12_BARRIER_SYNC,
        access_after: D3D12_BARRIER_ACCESS,
        layout_after: D3D12_BARRIER_LAYOUT,
    ) -> impl Iterator<Item = D3D12_TEXTURE_BARRIER> {
        let (twins, of) = (self.twins, self.range);
        self.active_planes().map(move |plane| {
            raw_barrier(
                twins[plane as usize],
                sync_before,
                access_before,
                layout_before,
                sync_after,
                access_after,
                layout_after,
                of.map(|r| Range { planes: [0, 1], ..r }),
            )
        })
    }

    /// Range on the parent depth texture restricted to a single active plane.
    fn own_plane_range(&self, plane: u32) -> Range {
        let p = self.parts();
        Range { mips: p.mips, slices: p.slices, planes: [plane, 1] }
    }

    /// Whether the two have a subresource in common (of the same texture).
    fn meets(&self, other: &Change) -> bool {
        let (Some(a), Some(b)) = (self.range, other.range) else { return true };
        let runs = [(a.mips, b.mips), (a.slices, b.slices), (a.planes, b.planes)];
        runs.iter().all(|(x, y)| x[0] < y[0] + y[1] && y[0] < x[0] + x[1])
    }
}

/// Since the start (one recorder's).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Counts {
    pub(crate) emitted: u64,
    pub(crate) textures: u64,
    pub(crate) entered: u64,
    /// Parts of depth textures copied to what shaders write, or back.
    pub(crate) handed: u64,
    /// Shared-memory textures whose heap ownership was acquired (`super::shared`).
    pub(crate) given: u64,
}

/// See the module. One for each context.
#[derive(Default)]
pub(crate) struct Tracker {
    states: Map<u32, State>,
    bound: Vec<Bound>,
    /// The bound targets are in their layouts.
    settled: bool,
    pending: Pending,
    /// What was written before must be seen by what comes.
    memory: bool,
    /// Deferred `UNDEFINED+DISCARD` barriers received while no list was open (`now == false`),
    /// replayed at the start of the next `enter()` (cleared on `segment()`).
    pending_discards: Vec<(Arc<Tex>, Range, u32, bool)>,
    /// Depth+UAV texture IDs whose engine `want` includes `Layout::Written` on a plane that had no UAV view yet
    /// when the barrier arrived. Checked right before `emit()` so dynamic ring UAVs created in `arguments()`
    /// still receive their twin copy + UAV layout transition before the draw/dispatch executes.
    deferred_twins: Vec<u32>,
    /// True while a command list is open between `enter()` and `leave()`.
    open: bool,
    /// Shared-texture ownership events recorded for the current open list (`super::shared`).
    lives: Vec<Life>,
    /// Shared texture IDs displaced in this segment before being entered into `states`.
    taken: Vec<u32>,
    pub(crate) counts: Counts,
}

impl Tracker {
    fn note_deferred_twin(deferred: &mut Vec<u32>, id: u32) {
        if !deferred.contains(&id) {
            deferred.push(id);
        }
    }

    /// Changes the layout of a part: one barrier where all of it was in one layout, else one for each subresource.
    fn turn(pending: &mut Pending, memory: &mut bool, deferred: &mut Vec<u32>, state: &mut State, range: Range, to: impl Fn(usize) -> Layout) {
        let [mips, slices, _] = shape(&state.tex);
        let plane_size = (mips * slices) as usize;
        let resource = windows::core::Interface::as_raw(&state.tex.resource) as usize;
        let of = [mips, slices];
        let mut each = range.each(mips, slices);
        let Some(first) = each.next() else { return };
        let wants_twins = state.tex.wants_twins();
        let uav_mask = state.tex.uav_planes();
        let resolve = |i: usize| {
            let t = to(i);
            if wants_twins && t == Layout::Written && (uav_mask & (1u8 << (i / plane_size))) == 0 {
                Layout::Home
            } else {
                t
            }
        };
        if wants_twins && range.each(mips, slices).any(|i| to(i) == Layout::Written && (uav_mask & (1u8 << (i / plane_size))) == 0) {
            Self::note_deferred_twin(deferred, state.tex.id);
        }
        let needs_twins = wants_twins && uav_mask != 0 && range.each(mips, slices).any(|i| state.now[i] == Layout::Written || resolve(i) == Layout::Written);
        let mut twins = [0usize; 2];
        for (p, slot) in twins.iter_mut().enumerate() {
            if uav_mask & (1u8 << p) != 0 {
                let res = if needs_twins { state.tex.ensure_twin_plane(p) } else { state.tex.twin_plane_if_ready(p) };
                *slot = res.map_or(0, |t| windows::core::Interface::as_raw(t) as usize);
            }
        }
        state.wrote |= range.each(mips, slices).any(|i| resolve(i) != Layout::Home);
        let (from, target) = (state.now[first], resolve(first));
        let alike = each.all(|i| state.now[i] == from && resolve(i) == target);
        if alike {
            if from != target {
                let whole = range == Range::whole(&state.tex);
                *memory |= pending.push(Change {
                    resource,
                    twins,
                    of,
                    from,
                    to: target,
                    range: (!whole).then_some(range),
                    discard: false,
                    clear_rt: false,
                    tex_flags: state.tex.flags,
                    tex_format: state.tex.format,
                });
                range.each(mips, slices).for_each(|i| state.now[i] = target);
            }
            return;
        }
        for i in range.each(mips, slices) {
            let (from, to) = (state.now[i], resolve(i));
            if from != to {
                *memory |= pending.push(Change {
                    resource,
                    twins,
                    of,
                    from,
                    to,
                    range: Some(Range::one(i as u32, mips, slices)),
                    discard: false,
                    clear_rt: false,
                    tex_flags: state.tex.flags,
                    tex_format: state.tex.format,
                });
                state.now[i] = to;
            }
        }
    }

    fn entry(&mut self, tex: &Arc<Tex>) -> &mut State {
        if !self.states.contains_key(&tex.id) {
            tex.touch();
            // A shared texture created lazily mid-segment (after an overlapping alias was already
            // recorded into `self.states`) did not exist when that alias ran `gives_up(over)`, so
            // it is absent from `self.taken`. Checking `self.states` once on first insertion keeps
            // its initial ownership identical to pre-existing aliases.
            let displaced = self.taken.contains(&tex.id)
                || Self::shares(tex).is_some_and(|held| held.over().iter().any(|id| self.states.contains_key(id)));
            let has = if displaced { Has::Lost } else { Has::Unknown };
            let n = shape(tex).iter().product::<u32>() as usize;
            self.states.insert(
                tex.id,
                State { tex: tex.clone(), now: vec![Layout::Home; n].into(), want: vec![Layout::Home; n].into(), wrote: false, has, due: false },
            );
        }
        self.states.get_mut(&tex.id).expect("just inserted")
    }

    fn shares(tex: &Tex) -> Option<&Held> {
        tex.share.as_ref().filter(|held| held.shares())
    }

    /// True when recording a write to `tex` in the currently open command list would emit
    /// `Life::Writes(tex)` (whose `submit::in_front` `take_into_use` discard runs BEFORE the whole
    /// list, potentially clobbering an overlapping alias read earlier in the list via untracked SRV).
    /// Callers split the command list before writing so `in_front` executes strictly between prior
    /// reads (List A) and this write (List B) — without discarding textures that are already alive.
    pub(crate) fn needs_split(&self, tex: &Tex) -> bool {
        let Some(held) = Self::shares(tex).filter(|h| h.of.on()) else {
            return false;
        };
        let (in_states, has) = match self.states.get(&tex.id) {
            Some(state) => (true, state.has),
            None => {
                if self.taken.contains(&tex.id) {
                    return false;
                }
                (false, Has::Unknown)
            }
        };
        if !matches!(has, Has::Unknown | Has::Read) {
            return false;
        }
        let over = held.over();
        if over.is_empty() {
            return false;
        }
        // If an overlapping alias will already force inline `begins()` inside `entry()`/`takes()`,
        // no command-list split is required.
        !over.iter().any(|id| (!in_states && self.states.contains_key(id)) || self.lives.iter().any(|life| life.of().id == *id))
    }

    /// Records a read or write to `tex` for shared-memory ownership tracking (`super::shared`).
    pub(crate) fn takes(&mut self, tex: &Arc<Tex>, writes: bool, who: Who) {
        let Some(held) = Self::shares(tex) else { return };
        let (has, due) = {
            let state = self.entry(tex);
            (state.has, state.due)
        };
        match (has, writes) {
            (Has::Own, _) | (Has::Read, false) => {}
            (Has::Unknown, false) => {
                let over = held.over();
                self.entry(tex).has = Has::Read;
                self.lives.push(Life::Reads(tex.clone(), who));
                for id in over {
                    self.gives_up(id);
                }
            }
            (Has::Lost, false) => {
                if !matches!(self.lives.last(), Some(Life::Reads(last, _)) if last.id == tex.id) {
                    self.lives.push(Life::Reads(tex.clone(), who));
                }
            }
            (Has::Unknown | Has::Read, true) => {
                let over = held.over();
                // Defense-in-depth (e.g. after `forget()` resets `Has::Own -> Has::Unknown` and a
                // `Has::Lost` alias was read in this list): never push `Life::Writes(tex)` after
                // an overlapping alias already appears earlier in `self.lives`.
                if over.iter().any(|id| self.lives.iter().any(|life| life.of().id == *id)) {
                    held.of.unsaid();
                    self.begins(tex);
                } else {
                    self.entry(tex).has = Has::Own;
                    self.lives.push(Life::Writes(tex.clone()));
                    for id in over {
                        self.gives_up(id);
                    }
                }
            }
            (Has::Lost, true) if due => {}
            (Has::Lost, true) => {
                held.of.unsaid();
                self.begins(tex);
            }
        }
    }

    /// Engine declared `tex` contents undefined (`after == UNDEFINED` or `Said::First { lost: true }`).
    pub(crate) fn lost(&mut self, tex: &Arc<Tex>, range: Range) {
        if Self::shares(tex).is_some() && range == Range::whole(tex) {
            self.entry(tex);
            self.gives_up(tex.id);
        }
    }

    /// Engine acquired `tex` from `UNDEFINED` (`before == UNDEFINED && after != UNDEFINED`).
    pub(crate) fn given(&mut self, tex: &Arc<Tex>, range: Range) {
        if Self::shares(tex).is_none() {
            return;
        }
        match self.entry(tex).has {
            Has::Own => {}
            Has::Lost => self.begins(tex),
            _ if range == Range::whole(tex) => self.begins(tex),
            _ => self.takes(tex, true, Who::Engine),
        }
    }

    /// Returns texture `id` to `Home` and marks its shared memory displaced.
    fn gives_up(&mut self, id: u32) {
        let Some(state) = self.states.get_mut(&id) else {
            if !self.taken.contains(&id) {
                self.taken.push(id);
            }
            return;
        };
        if self.open && Self::shares(&state.tex).is_some_and(|held| held.of.on()) {
            let whole = Range::whole(&state.tex);
            Self::turn(&mut self.pending, &mut self.memory, &mut self.deferred_twins, state, whole, |_| Layout::Home);
            self.settled = false;
        }
        if Self::shares(&state.tex).is_some_and(|held| held.of.on()) {
            state.want.fill(Layout::Home);
        }
        (state.has, state.due) = (Has::Lost, false);
    }

    /// Acquires shared heap ownership for `tex`: returns overlapping aliases to `Home`, fences prior work, and emits `UNDEFINED -> COMMON` (`DISCARD`).
    fn begins(&mut self, tex: &Arc<Tex>) {
        let Some(held) = Self::shares(tex) else { return };
        let open = self.open;
        let state = self.entry(tex);
        if !open {
            (state.has, state.due) = (Has::Lost, true);
            return;
        }
        let want = state.want.clone();
        let raw = |tex: &Tex| windows::core::Interface::as_raw(&tex.resource) as usize;
        let mut these = vec![raw(tex)];
        self.gives_up(tex.id);
        for id in held.over() {
            these.extend(self.states.get(&id).map(|s| raw(&s.tex)));
            self.gives_up(id);
        }
        if held.of.on() {
            if !self.pending.fenced || self.pending.has(&these) {
                self.pending.breaks();
            }
            self.memory = true;
            let [mips, slices, _] = shape(tex);
            self.pending.push(Change {
                resource: raw(tex),
                twins: [0; 2],
                of: [mips, slices],
                from: Layout::Nothing,
                to: Layout::Home,
                range: None,
                discard: false,
                clear_rt: false,
                tex_flags: tex.flags,
                tex_format: tex.format,
            });
        }
        let state = self.states.get_mut(&tex.id).expect("just there");
        (state.has, state.due, state.want) = (Has::Own, false, want);
        self.counts.given += 1;
        self.lives.push(Life::Begins(tex.clone()));
    }

    /// Drains recorded shared-texture ownership events for submission (`submit::in_front`).
    pub(crate) fn take_lives(&mut self) -> Vec<Life> {
        std::mem::take(&mut self.lives)
    }

    /// Explicit `UNDEFINED -> after` discard barrier from the engine on a pooled texture.
    /// Mirrors `larp-src`'s `barriers::zeroes()`: clears pooled RTs only when RAGE9 itself
    /// discards from `UNDEFINED` into a Read or UAV layout (`LARP_CLEAR_POOLED_RT=1`).
    pub(crate) fn discard(&mut self, tex: &Arc<Tex>, range: Range, after_raw: u32, discard_flag: bool, now: bool) {
        if !tex.pooled {
            return;
        }
        const WRITTEN: u32 = 3;
        const RENDER_TARGET: u32 = 2;
        const DEPTH_WRITE: u32 = 4;
        const COPY_DEST: u32 = 8;
        const RESOLVE_DEST: u32 = 10;
        const DIRECT_UNORDERED_ACCESS: u32 = 20;
        const DIRECT_COPY_DEST: u32 = 23;
        const UNDEFINED: u32 = u32::MAX;
        let to = if matches!(after_raw, WRITTEN | DIRECT_UNORDERED_ACCESS) && tex.written() {
            Layout::Written
        } else {
            Layout::Home
        };
        let whole = range == Range::whole(tex);
        let clear_rt = discard_flag
            && after_raw != UNDEFINED
            && after_raw != RENDER_TARGET
            && after_raw != DEPTH_WRITE
            && after_raw != COPY_DEST
            && after_raw != DIRECT_COPY_DEST
            && after_raw != RESOLVE_DEST
            && poolheap::clear_pooled_rt_enabled()
            && poolheap::can_clear_pooled_rt(tex);
        let [mips, slices, _] = shape(tex);
        {
            let state = self.entry(tex);
            range.each(mips, slices).for_each(|i| state.want[i] = to);
        }
        if !now {
            self.pending_discards.push((tex.clone(), range, after_raw, discard_flag));
            return;
        }
        // If a depth+UAV texture currently has live subresources in `Layout::Written`,
        // return its twins to `Home` before discarding the base resource.
        if tex.wants_twins()
            && let Some(state) = self.states.get_mut(&tex.id)
            && range.each(mips, slices).any(|i| state.now[i] == Layout::Written)
        {
            Self::turn(&mut self.pending, &mut self.memory, &mut self.deferred_twins, state, range, |_| Layout::Home);
        }
        self.memory = true;
        let resource = windows::core::Interface::as_raw(&tex.resource) as usize;
        let state = self.entry(tex);
        let uav_mask = tex.uav_planes();
        let needs_twins = tex.wants_twins() && uav_mask != 0 && to == Layout::Written;
        let mut twins = [0usize; 2];
        for (p, slot) in twins.iter_mut().enumerate() {
            if uav_mask & (1u8 << p) != 0 {
                let res = if needs_twins { tex.ensure_twin_plane(p) } else { tex.twin_plane_if_ready(p) };
                *slot = res.map_or(0, |t| windows::core::Interface::as_raw(t) as usize);
            }
        }
        let plane_size = (mips * slices) as usize;
        let mut has_deferred = false;
        range.each(mips, slices).for_each(|i| {
            if tex.wants_twins() && to == Layout::Written && (uav_mask & (1u8 << (i / plane_size))) == 0 {
                state.now[i] = Layout::Home;
                has_deferred = true;
            } else {
                state.now[i] = to;
            }
        });
        if has_deferred {
            Self::note_deferred_twin(&mut self.deferred_twins, tex.id);
        }
        let effective_to = if tex.wants_twins() && to == Layout::Written && uav_mask == 0 { Layout::Home } else { to };
        self.pending.push(Change {
            resource,
            twins,
            of: [mips, slices],
            from: Layout::Home,
            to: effective_to,
            range: (!whole).then_some(range),
            discard: true,
            clear_rt,
            tex_flags: tex.flags,
            tex_format: tex.format,
        });
        if self.bound.iter().any(|b| b.tex.id == tex.id) {
            self.settled = false;
        }
    }

    /// The engine says how a part of a texture is used from here on: shaders write it, or not. `now`: the change is due (a list of ours is
    /// being recorded, and it is no target the part becomes, which binding it sees to).
    pub(crate) fn state(&mut self, tex: &Arc<Tex>, range: Range, written: bool, now: bool) {
        let to = if written && tex.written() { Layout::Written } else { Layout::Home };
        if to == Layout::Home && !self.states.contains_key(&tex.id) {
            return;
        }
        if to == Layout::Written {
            self.takes(tex, true, Who::Engine);
        }
        let [mips, slices, _] = shape(tex);
        let state = self.entry(tex);
        range.each(mips, slices).for_each(|i| state.want[i] = to);
        if now {
            Self::turn(&mut self.pending, &mut self.memory, &mut self.deferred_twins, self.states.get_mut(&tex.id).expect("just there"), range, |_| to);
        }
        if self.bound.iter().any(|b| b.tex.id == tex.id) {
            self.settled = false;
        }
    }

    /// What was written before is seen by what comes.
    pub(crate) fn memory(&mut self) {
        self.memory = true;
    }

    /// The next draw's targets. (Told again for every draw: nothing to do as long as they are the same and nothing moved them.)
    pub(crate) fn bind(&mut self, targets: &[Bound]) {
        let same = self.bound.len() == targets.len()
            && self.bound.iter().zip(targets).all(|(a, b)| a.tex.id == b.tex.id && a.range == b.range && a.layout == b.layout);
        if same && self.settled {
            return;
        }
        if !same {
            // What is no target any more goes back; what stays one keeps its layout.
            let before = std::mem::take(&mut self.bound);
            for b in before.iter().filter(|b| !targets.iter().any(|t| t.tex.id == b.tex.id && t.range == b.range)) {
                self.back(b);
            }
            self.bound = targets.to_vec();
        }
        for b in targets {
            self.takes(&b.tex, b.layout != Layout::DepthRead, Who::Engine);
            self.entry(&b.tex);
            let state = self.states.get_mut(&b.tex.id).expect("just there");
            Self::turn(&mut self.pending, &mut self.memory, &mut self.deferred_twins, state, b.range, |_| b.layout);
        }
        self.settled = true;
    }

    /// Nothing is drawn into for now: targets go back to what the engine said of them.
    #[cfg(test)]
    pub(crate) fn unbind(&mut self) {
        for b in std::mem::take(&mut self.bound) {
            self.back(&b);
        }
        self.settled = false;
    }

    fn back(&mut self, b: &Bound) {
        if let Some(state) = self.states.get_mut(&b.tex.id) {
            let want = state.want.clone();
            Self::turn(&mut self.pending, &mut self.memory, &mut self.deferred_twins, state, b.range, |i| want[i]);
        }
    }

    /// A command of ours (a copy) takes the part at home; [`Self::after_visit`] says that it is over.
    pub(crate) fn visit(&mut self, tex: &Arc<Tex>, range: Range) {
        tex.touch();
        self.takes(tex, false, Who::Engine);
        if let Some(state) = self.states.get_mut(&tex.id) {
            Self::turn(&mut self.pending, &mut self.memory, &mut self.deferred_twins, state, range, |_| Layout::Home);
        }
    }

    /// What was at home for a command goes back to what the engine said.
    pub(crate) fn after_visit(&mut self, tex: &Arc<Tex>, range: Range) {
        if let Some(state) = self.states.get_mut(&tex.id) {
            let want = state.want.clone();
            Self::turn(&mut self.pending, &mut self.memory, &mut self.deferred_twins, state, range, |i| want[i]);
        }
        if self.bound.iter().any(|b| b.tex.id == tex.id) {
            self.settled = false;
        }
    }

    /// The list being recorded copies something into the texture.
    pub(crate) fn wrote(&mut self, tex: &Arc<Tex>) {
        if tex.in_place.is_some() {
            self.entry(tex).wrote = true;
        }
    }

    /// The textures the list may have written so far (since this was last asked) that the title's processor reads in place ([`Tex::in_place`]).
    pub(crate) fn written(&mut self) -> Vec<Arc<Tex>> {
        let read = |s: &mut State| (std::mem::take(&mut s.wrote) && s.tex.in_place.is_some()).then(|| s.tex.clone());
        self.states.values_mut().filter_map(read).collect()
    }

    /// A list begins: what the engine said of textures in this segment holds for it too.
    pub(crate) fn enter(&mut self) {
        self.memory = true;
        self.settled = false;
        debug_assert!(self.pending.changes.is_empty());
        self.open = true;
        for (tex, range, after_raw, discard_flag) in std::mem::take(&mut self.pending_discards) {
            self.discard(&tex, range, after_raw, discard_flag, true);
        }
        let due: Vec<_> = self.states.values().filter(|s| s.due).map(|s| s.tex.clone()).collect();
        due.iter().for_each(|tex| self.begins(tex));
        for state in self.states.values_mut() {
            if state.want.iter().any(|w| *w != Layout::Home) {
                self.counts.entered += 1;
                let (whole, want) = (Range::whole(&state.tex), state.want.clone());
                Self::turn(&mut self.pending, &mut self.memory, &mut self.deferred_twins, state, whole, |i| want[i]);
            }
        }
    }

    /// A list ends: everything goes home. Its [`Self::written`].
    pub(crate) fn leave(&mut self) -> Vec<Arc<Tex>> {
        let written = self.written();
        self.bound.clear();
        self.settled = false;
        self.memory = true;
        self.deferred_twins.clear();
        for state in self.states.values_mut() {
            let whole = Range::whole(&state.tex);
            Self::turn(&mut self.pending, &mut self.memory, &mut self.deferred_twins, state, whole, |_| Layout::Home);
        }
        self.open = false;
        written
    }

    /// Nothing recorded in the list is worth running: it is as if it had not begun (nothing was sent, everything is at home).
    pub(crate) fn forget(&mut self) {
        self.pending = Pending::default();
        self.memory = false;
        self.deferred_twins.clear();
        for life in std::mem::take(&mut self.lives) {
            let Some(state) = self.states.get_mut(&life.of().id) else { continue };
            match (&life, state.has) {
                (Life::Begins(_), Has::Own) => (state.has, state.due) = (Has::Lost, true),
                (Life::Writes(_), Has::Own) | (Life::Reads(..), Has::Read) => state.has = Has::Unknown,
                _ => {}
            }
        }
    }

    /// The textures that left home in this segment.
    pub(crate) fn seen(&self) -> Vec<Arc<Tex>> {
        self.states.values().map(|s| s.tex.clone()).collect()
    }

    /// A segment of the engine's ended (no list is open): it says anew what it wants of a texture from here on.
    pub(crate) fn segment(&mut self) {
        debug_assert!(self.states.values().all(|s| s.now.iter().all(|l| *l == Layout::Home)));
        self.states.clear();
        self.pending_discards.clear();
        self.deferred_twins.clear();
        self.lives.clear();
        self.taken.clear();
    }

    /// Whether a texture is written by shaders as far as the engine said (for the log).
    #[cfg(test)]
    fn layout(&self, tex: &Tex, subresource: usize) -> Layout {
        self.states.get(&tex.id).map_or(Layout::Home, |s| s.now[subresource])
    }

    /// Checks whether any deferred depth+UAV texture gained a UAV view (e.g. a dynamic ring UAV created in `arguments()`)
    /// after its `Layout::Written` barrier was recorded, and promotes its newly-active plane(s) right before `emit()`.
    fn reconcile_deferred_twins(&mut self) {
        if self.deferred_twins.is_empty() {
            return;
        }
        let ids = std::mem::take(&mut self.deferred_twins);
        for id in ids {
            let Some(state) = self.states.get_mut(&id) else { continue };
            let uav_mask = state.tex.uav_planes();
            let [mips, slices, _] = shape(&state.tex);
            let plane_size = (mips * slices) as usize;
            let mut still_deferred = false;
            let mut needs_promote = false;
            for i in 0..state.want.len() {
                if state.want[i] == Layout::Written && state.now[i] != Layout::Written {
                    if (uav_mask & (1u8 << (i / plane_size))) != 0 {
                        if state.now[i] == Layout::Home {
                            needs_promote = true;
                        }
                    } else {
                        still_deferred = true;
                    }
                }
            }
            if needs_promote {
                let whole = Range::whole(&state.tex);
                let want = state.want.clone();
                let now = state.now.clone();
                Self::turn(&mut self.pending, &mut self.memory, &mut self.deferred_twins, state, whole, |i| {
                    if want[i] == Layout::Written && now[i] == Layout::Home { Layout::Written } else { now[i] }
                });
            }
            if still_deferred {
                Self::note_deferred_twin(&mut self.deferred_twins, id);
            }
        }
    }

    /// Puts the barriers that wait into the list.
    pub(crate) fn emit(&mut self, list: &ID3D12GraphicsCommandList7) {
        self.reconcile_deferred_twins();
        if self.pending.changes.is_empty() && !self.memory {
            return;
        }
        let changes = std::mem::take(&mut self.pending.changes);
        let mut starts = std::mem::take(&mut self.pending.before);
        starts.push(self.pending.batch);
        for (n, &from) in starts.iter().enumerate() {
            let of = &changes[from..starts.get(n + 1).copied().unwrap_or(changes.len())];
            // What hands texels to twins or back has the copy between two barriers: both sides at home, then where they go.
            // Pooled RTs with `clear_rt` transition UNDEFINED -> RENDER_TARGET (DISCARD), clear to zero, then transition RENDER_TARGET -> `to`.
            let (mut before, mut after) = (Vec::with_capacity(of.len()), Vec::new());
            let mut clears: Vec<&Change> = Vec::new();
            for c in of {
                if c.discard && c.clear_rt {
                    before.push(discard_barrier(c.resource, Layout::Target, c.range, c.tex_flags));
                    clears.push(c);
                    if c.to != Layout::Target {
                        after.push(barrier(c.resource, Layout::Target, c.to, c.range));
                    }
                    continue;
                }
                if c.discard {
                    if c.hands_over() && c.to == Layout::Written {
                        before.push(discard_barrier(c.resource, Layout::Home, c.range, c.tex_flags));
                        after.extend(c.of_twins(Layout::Home, Layout::Written));
                    } else {
                        before.push(discard_barrier(c.resource, c.to, c.range, c.tex_flags));
                    }
                    continue;
                }
                if !c.hands_over() {
                    before.push(if c.from == Layout::Nothing {
                        discard_barrier(c.resource, c.to, c.range, c.tex_flags)
                    } else {
                        barrier(c.resource, c.from, c.to, c.range)
                    });
                    continue;
                }
                let (written_sync, written_access) = Layout::Written.uses();
                match (c.from, c.to) {
                    (Layout::Written, to) => {
                        let (to_sync, to_access) = to.uses();
                        before.extend(c.of_twins_raw(
                            written_sync,
                            written_access,
                            D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
                            D3D12_BARRIER_SYNC_COPY,
                            D3D12_BARRIER_ACCESS_COPY_SOURCE,
                            D3D12_BARRIER_LAYOUT_COMMON,
                        ));
                        for plane in c.active_planes() {
                            let r = Some(c.own_plane_range(plane));
                            before.push(raw_barrier(
                                c.resource,
                                D3D12_BARRIER_SYNC_ALL,
                                D3D12_BARRIER_ACCESS_COMMON,
                                D3D12_BARRIER_LAYOUT_COMMON,
                                D3D12_BARRIER_SYNC_COPY,
                                D3D12_BARRIER_ACCESS_COPY_DEST,
                                D3D12_BARRIER_LAYOUT_COMMON,
                                r,
                            ));
                            after.push(raw_barrier(
                                c.resource,
                                D3D12_BARRIER_SYNC_COPY,
                                D3D12_BARRIER_ACCESS_COPY_DEST,
                                D3D12_BARRIER_LAYOUT_COMMON,
                                to_sync,
                                to_access,
                                to.api(),
                                r,
                            ));
                        }
                        after.extend(c.of_twins_raw(
                            D3D12_BARRIER_SYNC_COPY,
                            D3D12_BARRIER_ACCESS_COPY_SOURCE,
                            D3D12_BARRIER_LAYOUT_COMMON,
                            D3D12_BARRIER_SYNC_ALL,
                            D3D12_BARRIER_ACCESS_COMMON,
                            D3D12_BARRIER_LAYOUT_COMMON,
                        ));
                    }
                    (from, _) => {
                        let (from_sync, from_access) = from.uses();
                        for plane in c.active_planes() {
                            let r = Some(c.own_plane_range(plane));
                            before.push(raw_barrier(
                                c.resource,
                                from_sync,
                                from_access,
                                from.api(),
                                D3D12_BARRIER_SYNC_COPY,
                                D3D12_BARRIER_ACCESS_COPY_SOURCE,
                                D3D12_BARRIER_LAYOUT_COMMON,
                                r,
                            ));
                            after.push(raw_barrier(
                                c.resource,
                                D3D12_BARRIER_SYNC_COPY,
                                D3D12_BARRIER_ACCESS_COPY_SOURCE,
                                D3D12_BARRIER_LAYOUT_COMMON,
                                D3D12_BARRIER_SYNC_ALL,
                                D3D12_BARRIER_ACCESS_COMMON,
                                D3D12_BARRIER_LAYOUT_COMMON,
                                r,
                            ));
                        }
                        before.extend(c.of_twins_raw(
                            D3D12_BARRIER_SYNC_ALL,
                            D3D12_BARRIER_ACCESS_COMMON,
                            D3D12_BARRIER_LAYOUT_COMMON,
                            D3D12_BARRIER_SYNC_COPY,
                            D3D12_BARRIER_ACCESS_COPY_DEST,
                            D3D12_BARRIER_LAYOUT_COMMON,
                        ));
                        after.extend(c.of_twins_raw(
                            D3D12_BARRIER_SYNC_COPY,
                            D3D12_BARRIER_ACCESS_COPY_DEST,
                            D3D12_BARRIER_LAYOUT_COMMON,
                            written_sync,
                            written_access,
                            D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
                        ));
                    }
                }
            }
            let hands = of.iter().filter(|c| !(c.discard && c.clear_rt) && c.hands_over()).count() as u64;
            let has_clears = !clears.is_empty();
            self.counts.emitted += u64::from(put(list, self.memory && n == 0 || has_clears, &before));
            if has_clears {
                let mut dev: Option<ID3D12Device> = None;
                // SAFETY: plain device query on live command list.
                if unsafe { list.GetDevice(&mut dev) }.is_ok()
                    && let Some(device) = dev
                {
                    for c in &clears {
                        let raw = c.resource as *mut std::ffi::c_void;
                        // SAFETY: resource pointer kept alive in `self.states` for the list's duration.
                        if let Some(res) = unsafe { ID3D12Resource::from_raw_borrowed(&raw) } {
                            poolheap::clear_rt_on_list(&device, list, res, c.tex_format, c.range);
                        }
                    }
                }
            }
            if hands != 0 {
                of.iter().filter(|c| !(c.discard && c.clear_rt) && c.hands_over()).for_each(|c| hand_over(list, c));
                self.counts.handed += hands;
            }
            if !after.is_empty() {
                self.counts.emitted += u64::from(put(list, false, &after));
            }
        }
        self.counts.textures += changes.len() as u64;
        self.memory = false;
        self.pending.batch = 0;
        self.pending.fenced = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;
    use crate::render::textures::{DEPTH, Shape, TARGET, Textures, UNORDERED};

    fn texture(textures: &Textures, mips: u32, slices: u32, format: u32, flags: u32) -> Arc<Tex> {
        Arc::new(textures.make(Shape { dimension: 3, width: 64, height: 64, depth: slices, mips, format, samples: 1, flags }).expect("a texture"))
    }

    #[test]
    fn the_engines_short_ranges_and_barriers_name_the_same_parts() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let t = texture(&textures, 5, 3, 28, TARGET);
        let r = |mips, slices, planes| Range { mips, slices, planes };
        assert_eq!(Range::of_engine([0xffff, 0xffff, 0xffff], &t), r([0, 5], [0, 3], [0, 1]));
        // Level 2 to 3 of slice 1.
        assert_eq!(Range::of_engine([2 | 1 << 5, 2 | 1 << 5, 0x5003], &t), r([2, 2], [1, 1], [0, 1]));
        assert_eq!(Range::of_barrier([2, 2, 1, 1, 0, 1], &t), r([2, 2], [1, 1], [0, 1]));
        assert_eq!(Range::of_barrier([u32::MAX, 0, 0, 0, 0, 0], &t), Range::whole(&t));
        assert_eq!(Range::of_barrier([7, 0, 0, 0, 0, 0], &t), r([2, 1], [1, 1], [0, 1]));
        // Past the end: what there is of it.
        assert_eq!(Range::of_barrier([4, 9, 2, 9, 0, 9], &t), r([4, 1], [2, 1], [0, 1]));
        assert_eq!(r([1, 2], [1, 2], [0, 1]).each(5, 3).collect::<Vec<_>>(), [6, 7, 11, 12]);
    }

    /// Goes through what a frame does to textures; the debug layer checks every barrier against the ones before it.
    #[test]
    fn textures_leave_home_and_come_back_with_barriers_the_card_takes() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let colour = texture(&textures, 4, 2, 28, TARGET | UNORDERED);
        let other = texture(&textures, 1, 1, 10, TARGET);
        let depth = texture(&textures, 1, 1, 45, DEPTH);
        let mut t = Tracker::default();
        let target = |tex: &Arc<Tex>, range, layout| Bound { tex: tex.clone(), range, layout };
        let level = |m| Range { mips: [m, 1], slices: [0, 1], planes: [0, 1] };
        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        // (The second time level 3 is written already, so its neighbours change one by one, and level 2 in the barrier that waits for it.)
        for calls in [4, 2] {
            t.enter();
            gpu.run(|l| {
                // (A list of barriers alone is something the debug layer remarks on.)
                // SAFETY: a buffer of ours that outlives the run.
                unsafe { l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 1 }, None) };
                // Shaders write two levels, one is then drawn into and back.
                t.state(&colour, Range { mips: [1, 2], slices: [0, 2], planes: [0, 1] }, true, true);
                t.emit(l);
                assert_eq!((t.layout(&colour, 0), t.layout(&colour, 1), t.layout(&colour, 6)), (Layout::Home, Layout::Written, Layout::Written));
                let planes = |p| Range { mips: [0, 1], slices: [0, 1], planes: [p, 1] };
                let first = [target(&colour, level(1), Layout::Target), target(&depth, planes(0), Layout::DepthRead), target(&depth, planes(1), Layout::Depth)];
                t.bind(&first);
                t.emit(l);
                let before = t.counts.textures;
                t.bind(&first);
                t.emit(l);
                assert_eq!((t.counts.textures, t.layout(&colour, 1)), (before, Layout::Target), "the same targets again cost nothing");
                // The engine reads the level while it is still bound; the next draw takes it back.
                t.state(&colour, level(1), false, true);
                t.emit(l);
                assert_eq!(t.layout(&colour, 1), Layout::Home);
                t.bind(&first);
                t.emit(l);
                assert_eq!(t.layout(&colour, 1), Layout::Target);
                // Another target: the first goes to what was said last, depth stays.
                t.bind(&[target(&other, Range::whole(&other), Layout::Target), first[1].clone(), first[2].clone()]);
                t.emit(l);
                assert_eq!((t.layout(&colour, 1), t.layout(&colour, 2), t.layout(&depth, 0)), (Layout::Home, Layout::Written, Layout::DepthRead));
                t.unbind();
                t.emit(l);
                assert_eq!((t.layout(&other, 0), t.layout(&depth, 1)), (Layout::Home, Layout::Home));
                // Changed twice before a command: one barrier where it is the same part, two calls where it is not.
                let before = (t.counts.emitted, t.counts.textures);
                t.state(&colour, level(2), false, true);
                t.bind(&[target(&colour, level(2), Layout::Target)]);
                t.emit(l);
                assert_eq!((t.counts.emitted - before.0, t.counts.textures - before.1), (1, 1));
                t.unbind();
                t.state(&colour, Range { mips: [1, 3], slices: [0, 1], planes: [0, 1] }, true, true);
                t.visit(&colour, level(2));
                t.emit(l);
                assert_eq!((t.counts.emitted - before.0, t.layout(&colour, 2), t.layout(&colour, 3)), (calls, Layout::Home, Layout::Written));
                t.after_visit(&colour, level(2));
                t.emit(l);
                assert_eq!(t.layout(&colour, 2), Layout::Written);
                t.leave();
                t.emit(l);
            });
            assert!((0..8).all(|i| t.layout(&colour, i) == Layout::Home), "everything is home at the end of a list");
        }
        // The second list began with what shaders write; a new segment does not.
        assert_eq!(t.counts.entered, 1);
        t.segment();
        t.enter();
        assert!(t.pending.changes.is_empty() && t.memory);
        // Without a list only the wish is noted.
        t.state(&colour, level(3), true, false);
        assert!(t.pending.changes.is_empty());
        t.enter();
        assert_eq!(t.pending.changes.len(), 1);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// The card has no depth texture that shaders write: the texels go to another one, and come back when something else is next.
    #[test]
    fn what_shaders_write_of_a_depth_texture_goes_there_and_comes_back() {
        const ROW: u64 = 256;
        const SLICE: u64 = 64 * ROW;
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let textures = Textures::new(device).expect("textures");
        let tex = texture(&textures, 1, 3, 53, DEPTH | UNORDERED);
        assert!(tex.twin_plane_if_ready(0).is_none(), "depth twin must stay lazy before UAV/Written use");
        let twin = tex.ensure_twin_plane(0).cloned().expect("one for shaders to write");
        let bytes = crate::render::testgpu::committed(device, D3D12_HEAP_TYPE_DEFAULT, 6 * SLICE, D3D12_RESOURCE_FLAG_NONE);
        let texels: Vec<u8> = (0..3 * SLICE / 2).flat_map(|i| ((i * 37 + 11) as u16).to_le_bytes()).collect();
        gpu.write_buffer(&bytes, 0, &texels);
        let slice = |s| Range { mips: [0, 1], slices: [s, 1], planes: [0, 1] };
        let lent = |r: &ID3D12Resource| std::mem::ManuallyDrop::new(Some(r.clone()));
        let texel_side = |s: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&tex.resource),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: s },
        };
        let byte_side = |at: u64| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&bytes),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: at,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(53), Width: 64, Height: 64, Depth: 1, RowPitch: ROW as u32 },
                },
            },
        };
        // Views of what shaders write, one for each slice: where the processor finds them, and where the card does.
        // SAFETY: heaps of our own, views of a live texture.
        let (seen, plain, step) = unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 3, Flags: flags, NodeMask: 0 };
                device.CreateDescriptorHeap(&desc).expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for s in 0..3 {
                let asked = [57, 5, 0, s, 1, 0, 0, 0, 0, 0];
                let (w, _) = tex.view(Some(&asked), true).expect("a view for shaders to write");
                let w = crate::render::textures::as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&w);
                for h in [&seen, &plain] {
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + (s * step) as usize };
                    device.CreateUnorderedAccessView(tex.viewed(true, 0), None, Some(&w), at);
                }
            }
            (seen, plain, step)
        };
        let write = |l: &ID3D12GraphicsCommandList7, s: u32, value: u32| {
            // SAFETY: the views just made; the heap stays until the work is done.
            unsafe {
                l.SetDescriptorHeaps(&[Some(seen.clone())]);
                let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(s * step) };
                let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (s * step) as usize };
                l.ClearUnorderedAccessViewUint(card, here, &twin, &[value; 4], &[]);
            }
        };
        let mut t = Tracker::default();
        t.enter();
        gpu.run(|l| {
            t.emit(l);
            // SAFETY: whole slices, both sides at home.
            (0..3).for_each(|s| unsafe { l.CopyTextureRegion(&texel_side(s), 0, 0, 0, &byte_side(u64::from(s) * SLICE), None) });
            t.memory();
            // Slice 1: from home and home again.
            t.state(&tex, slice(1), true, true);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 1), t.layout(&tex, 0)), (1, Layout::Written, Layout::Home));
            write(l, 1, 0x1234);
            // Said twice before a command, there and back: nothing to do.
            t.state(&tex, slice(1), false, true);
            t.state(&tex, slice(1), true, true);
            t.memory();
            t.emit(l);
            assert_eq!(t.counts.handed, 1);
            t.state(&tex, slice(1), false, true);
            // Slice 2: a target, then written, then a target again, and home with the list's end.
            let target = [Bound { tex: tex.clone(), range: slice(2), layout: Layout::Depth }];
            t.bind(&target);
            t.emit(l);
            t.unbind();
            t.state(&tex, slice(2), true, true);
            t.emit(l);
            write(l, 2, 0x4321);
            t.state(&tex, slice(2), false, false);
            t.bind(&target);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 2)), (4, Layout::Depth));
            t.leave();
            t.emit(l);
        });
        let read_back = || {
            gpu.run(|l| {
                // SAFETY: as above.
                (0..3).for_each(|s| unsafe { l.CopyTextureRegion(&byte_side((3 + u64::from(s)) * SLICE), 0, 0, 0, &texel_side(s), None) });
            });
            let all = gpu.read_buffer(&bytes, 3 * SLICE, 3 * SLICE);
            // (Of each row what the texture has: 128 bytes.)
            move |s: u64, y: u64| all[(s * SLICE + y * ROW) as usize..][..128].to_vec()
        };
        let of = |value: u16| value.to_le_bytes().repeat(64);
        let row = read_back();
        for y in [0, 63] {
            assert_eq!(row(0, y), texels[(y * ROW) as usize..][..128], "nobody wrote the first slice");
            assert_eq!((row(1, y), row(2, y)), (of(0x1234), of(0x4321)));
        }
        // On a compute queue too.
        // SAFETY: objects of our own; the wait returns when the queue is done.
        unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, ..Default::default() }).expect("a queue");
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).expect("an allocator");
            let l: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None).expect("a list");
            t.segment();
            t.enter();
            t.state(&tex, slice(0), true, true);
            t.emit(&l);
            write(&l, 0, 0x777);
            t.leave();
            t.emit(&l);
            l.Close().expect("closed");
            queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&l).expect("a list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.Signal(&fence, 1).expect("a signal");
            fence.SetEventOnCompletion(1, Default::default()).expect("done");
        }
        let row = read_back();
        assert_eq!((row(0, 0), row(0, 63), row(1, 5), row(2, 5)), (of(0x777), of(0x777), of(0x1234), of(0x4321)));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
    /// Depth with a stencil: compute programs write each half on its own, and the other one keeps what it has.
    #[test]
    fn both_halves_of_depth_with_a_stencil_go_there_and_come_back() {
        const ROW: u64 = 256;
        const PART: u64 = 64 * ROW;
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let textures = Textures::new(device).expect("textures");
        // Two slices; the parts in the buffer as the texture numbers them: depth, depth, stencil, stencil.
        let tex = texture(&textures, 1, 2, 118, DEPTH | UNORDERED);
        let bytes = crate::render::testgpu::committed(device, D3D12_HEAP_TYPE_DEFAULT, 8 * PART, D3D12_RESOURCE_FLAG_NONE);
        let mut first = vec![0u8; 4 * PART as usize];
        for i in 0..2 * PART as usize / 4 {
            first[4 * i..][..4].copy_from_slice(&((i % 9973) as f32 / 9973.0).to_le_bytes());
        }
        for (i, b) in first[2 * PART as usize..].iter_mut().enumerate() {
            *b = if i % 256 < 64 { (i * 7 / 3) as u8 } else { 0 };
        }
        gpu.write_buffer(&bytes, 0, &first);
        let lent = |r: &ID3D12Resource| std::mem::ManuallyDrop::new(Some(r.clone()));
        let texels = |part: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&tex.resource),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part },
        };
        let place = |at: u64, part: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&bytes),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: at + u64::from(part) * PART,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(if part < 2 { 39 } else { 60 }),
                        Width: 64,
                        Height: 64,
                        Depth: 1,
                        RowPitch: ROW as u32,
                    },
                },
            },
        };
        // The views compute programs write through: 16-bit numbers and bytes, as the engine asks for them.
        // SAFETY: heaps of our own, views of a live texture.
        let (seen, plain, step) = unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 4, Flags: flags, NodeMask: 0 };
                device.CreateDescriptorHeap(&desc).expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for part in 0..4 {
                let (slice, plane) = (part % 2, part / 2);
                let (w, of) = tex.view(Some(&[[56, 62][plane as usize], 5, 0, slice, 1, plane, 0, 0, 0, 0]), true).expect("a view");
                assert_eq!(of.plane, plane);
                let w = crate::render::textures::as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&w);
                for h in [&seen, &plain] {
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + (part * step) as usize };
                    device.CreateUnorderedAccessView(tex.viewed(true, plane), None, Some(&w), at);
                }
            }
            (seen, plain, step)
        };
        // A kind of light, as the engine writes it down and compares it, and bits beside it.
        let kind = |k: u32| k as f32 * 1.525_902_2e-5;
        let write = |l: &ID3D12GraphicsCommandList7, part: u32, value: u32| {
            // SAFETY: the views just made; the heap stays until the work is done.
            unsafe {
                l.SetDescriptorHeaps(&[Some(seen.clone())]);
                let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(part * step) };
                let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (part * step) as usize };
                if part < 2 {
                    l.ClearUnorderedAccessViewFloat(card, here, tex.viewed(true, 0), &[kind(value); 4], &[]);
                } else {
                    l.ClearUnorderedAccessViewUint(card, here, tex.viewed(true, 1), &[value; 4], &[]);
                }
            }
        };
        let read_back = || {
            gpu.run(|l| {
                // SAFETY: whole parts, both sides at home.
                (0..4).for_each(|p| unsafe { l.CopyTextureRegion(&place(4 * PART, p), 0, 0, 0, &texels(p), None) });
            });
            let all = gpu.read_buffer(&bytes, 4 * PART, 4 * PART);
            // (Of each row what the part has.)
            move |part: usize, y: usize| all[part * PART as usize + y * ROW as usize..][..if part < 2 { 256 } else { 64 }].to_vec()
        };
        let before = |part: usize, y: usize| first[part * PART as usize + y * ROW as usize..][..if part < 2 { 256 } else { 64 }].to_vec();
        let depth = |k: u32| kind(k).to_le_bytes().repeat(64);
        let mut t = Tracker::default();
        t.enter();
        gpu.run(|l| {
            t.emit(l);
            // SAFETY: whole parts, both sides at home.
            (0..4).for_each(|p| unsafe { l.CopyTextureRegion(&texels(p), 0, 0, 0, &place(0, p), None) });
            t.memory();
            // The stencil of the second slice alone, then both halves of the first.
            t.state(&tex, Range { mips: [0, 1], slices: [1, 1], planes: [1, 1] }, true, true);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 3), t.layout(&tex, 1)), (1, Layout::Written, Layout::Home));
            write(l, 3, 0x85);
            t.state(&tex, Range { mips: [0, 1], slices: [0, 1], planes: [0, 2] }, true, true);
            t.emit(l);
            write(l, 0, 3);
            write(l, 2, 7);
            t.leave();
            t.emit(l);
        });
        let row = read_back();
        for y in [0, 31, 63] {
            assert_eq!((row(0, y), row(2, y)), (depth(3), vec![7; 64]), "row {y}: both halves written");
            assert_eq!((row(1, y), row(3, y)), (before(1, y), vec![0x85; 64]), "row {y}: the stencil alone");
        }
        // All of it at once, of which one part is written, on its way to be a target that is only compared.
        t.segment();
        t.enter();
        gpu.run(|l| {
            t.state(&tex, Range::whole(&tex), true, true);
            t.emit(l);
            write(l, 1, 254);
            t.state(&tex, Range::whole(&tex), false, false);
            t.bind(&[Bound { tex: tex.clone(), range: Range::whole(&tex), layout: Layout::DepthRead }]);
            t.emit(l);
            assert_eq!(t.layout(&tex, 1), Layout::DepthRead);
            t.leave();
            t.emit(l);
        });
        let row = read_back();
        for y in [0, 63] {
            assert_eq!((row(0, y), row(1, y), row(2, y), row(3, y)), (depth(3), depth(254), vec![7; 64], vec![0x85; 64]), "row {y}");
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn deferred_alias_discard_flushes_and_returns_home_cleanly() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let mut tex = texture(&textures, 1, 1, 28, TARGET | UNORDERED);
        Arc::get_mut(&mut tex).expect("unique").pooled = true;
        let mut t = Tracker::default();
        assert!(t.pending_discards.is_empty());
        // Deferred UNDEFINED+DISCARD into UAV (after_raw=3) queued while no list is open (`now=false`)
        // replays cleanly on `enter()` and returns to `Home` on `leave()`.
        t.discard(&tex, Range::whole(&tex), 3, true, false);
        assert_eq!(t.pending_discards.len(), 1);
        gpu.run(|l| {
            t.enter();
            assert!(t.pending_discards.is_empty());
            t.emit(l);
            assert_eq!(t.layout(&tex, 0), Layout::Written);
            t.leave();
            t.emit(l);
            assert_eq!(t.layout(&tex, 0), Layout::Home);
        });
        t.segment();
        assert!(t.pending_discards.is_empty());
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn stencil_only_uav_skips_depth_plane_copy_and_passes_debug_layer() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        // Depth+stencil (format 118 -> D32_FLOAT_S8X24_UINT, 2 planes): never UAV-viewed -> 0 hand-overs.
        let unused = texture(&textures, 1, 1, 118, DEPTH | UNORDERED);
        let mut t = Tracker::default();
        t.enter();
        gpu.run(|l| {
            t.state(&unused, Range::whole(&unused), true, true);
            t.emit(l);
            assert_eq!(t.counts.handed, 0, "unviewed depth+UAV must not allocate twins or copy");
            assert!(unused.twin_plane_if_ready(0).is_none());
            t.leave();
            t.emit(l);
        });
        // Bind UAV view on stencil plane 1 ONLY -> plane 0 stays Home, plane 1 enters Written & hands over cleanly.
        let tex = texture(&textures, 1, 1, 118, DEPTH | UNORDERED);
        let _ = tex.viewed(true, 1);
        assert_eq!(tex.uav_planes(), 0b10);
        t.segment();
        t.enter();
        gpu.run(|l| {
            t.state(&tex, Range::whole(&tex), true, true);
            t.emit(l);
            assert_eq!(t.layout(&tex, 0), Layout::Home, "depth plane 0 has no UAV view and must stay Home");
            assert_eq!(t.layout(&tex, 1), Layout::Written, "stencil plane 1 must enter Written");
            assert_eq!(t.counts.handed, 1);
            t.leave();
            t.emit(l);
            assert_eq!(t.layout(&tex, 1), Layout::Home);
            assert_eq!(t.counts.handed, 2);
        });
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// A dynamic ring UAV created after `Tracker::state(..., Written)` (e.g. inside `arguments()`) must still
    /// get its twin copy and UAV layout transition right before `emit()` runs.
    #[test]
    fn ring_uav_created_after_state_still_syncs_before_emit() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let tex = texture(&textures, 1, 1, 118, DEPTH | UNORDERED);
        let mut t = Tracker::default();
        t.enter();
        gpu.run(|l| {
            // Barrier arrives before the ring UAV descriptor is created.
            t.state(&tex, Range::whole(&tex), true, true);
            assert!(tex.twin_plane_if_ready(0).is_none(), "no eager twin allocation before UAV view");
            // Ring UAV is then bound for stencil plane 1 only, before `emit()`.
            let _ = tex.viewed(true, 1);
            t.emit(l);
            assert_eq!(t.layout(&tex, 0), Layout::Home, "depth plane 0 must stay Home");
            assert_eq!(t.layout(&tex, 1), Layout::Written, "stencil plane 1 must be promoted to Written before dispatch");
            t.leave();
            t.emit(l);
        });
        assert_eq!(t.counts.handed, 2, "stencil plane must hand over to twin and back cleanly");
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// Every depth-twin layout transition matrix (`Depth`/`DepthRead` <-> `Written` <-> `Home`) across
    /// 1-plane and 2-plane depth textures and every `uav_planes` mask must close cleanly with 0 Debug Layer errors.
    #[test]
    fn depth_twin_transition_matrix_passes_d3d12_debug_layer() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        for (format, planes, uav_plane) in [(118u32, 2u32, 1u32), (118, 2, 0), (53, 1, 0), (39, 1, 0)] {
            let tex = texture(&textures, 2, 2, format, DEPTH | UNORDERED);
            let _ = tex.viewed(true, uav_plane);
            let mut t = Tracker::default();
            t.enter();
            gpu.run(|l| {
                // Bind as Depth -> transition to Written -> bind as DepthRead -> back to Written -> leave to Home.
                let depth_range = Range { mips: [0, 1], slices: [0, 1], planes: [0, planes] };
                t.bind(&[Bound { tex: tex.clone(), range: depth_range, layout: Layout::Depth }]);
                t.emit(l);
                t.state(&tex, Range::whole(&tex), true, true);
                t.unbind();
                t.emit(l);
                t.bind(&[Bound { tex: tex.clone(), range: depth_range, layout: Layout::DepthRead }]);
                t.emit(l);
                t.unbind();
                t.emit(l);
                t.leave();
                t.emit(l);
            });
            let said = gpu.complaints();
            assert!(said.is_empty(), "format={format} uav_plane={uav_plane}: {}", said.join(" | "));
        }
    }

    /// Reproduces the `180021.log` intra-list aliasing hazard: two shared textures sharing the same physical heap
    /// slice (`t1` steps `[70, 71]`, `t2` steps `[74, 74]`) used sequentially inside ONE command list without an
    /// engine `UNDEFINED` barrier (`given`). Both `Writes->Writes` and `Reads->Writes` MUST emit an intra-list
    /// `begins()` discard barrier (`Life::Begins(t2)`), trigger 0 `shared.moves()` evictions, and pass D3D12 Debug Layer.
    #[test]
    fn intra_list_alias_handoff_without_engine_given_emits_begins_and_passes_d3d12_debug_layer() {
        let Some(gpu) = Gpu::get() else { return };
        let _one = crate::engine::pool::ONE.lock().unwrap_or_else(|e| e.into_inner());
        let shared = super::super::shared::Shared::with(&gpu.device, super::super::shared::Mode::On, false);
        let textures = Textures::sharing(&gpu.device, shared.clone()).expect("textures");

        let w1 = [3, 0, 0, 0, 1024, 0, 512, 1 | (1 << 16), 28, 1, 0, 0, TARGET | UNORDERED, 0u32];
        // R11G11B10_FLOAT (format 26) like tex465 in 180021.log
        let w2 = [3, 0, 0, 0, 1024, 0, 512, 1 | (1 << 16), 26, 1, 0, 0, TARGET | UNORDERED, 0u32];
        let make_obj = |w: [u32; 14], address: u64| {
            crate::render::resources::make(crate::render::resources::Of { desc: w, heap: [0; 5], flags: 0, address, _memory: None }, None)
        };
        let o1 = make_obj(w1, 0x7800_0000);
        let o2 = make_obj(w2, 0x7840_0000);
        crate::engine::pool::put(
            98,
            vec![
                (o1, 0x7800_0000, 4 << 20, [70, 71]),
                (o2, 0x7840_0000, 4 << 20, [74, 74]),
                (0xDEAE, 0x7900_0000, 4 << 20, [0, 100]),
            ],
        );

        let t1 = textures.of(o1, &w1).expect("t1");
        let t2 = textures.of(o2, &w2).expect("t2");
        assert!(t1.share.as_ref().is_some_and(|h| h.over().contains(&t2.id)), "t1 and t2 must share the same heap bytes");

        // Case 1: Writes(t1) -> Writes(t2) in ONE list without engine `given()`.
        let mut tracker = Tracker::default();
        tracker.enter();
        gpu.run(|l| {
            tracker.bind(&[Bound { tex: t1.clone(), range: Range::whole(&t1), layout: Layout::Target }]);
            tracker.emit(l);
            tracker.bind(&[Bound { tex: t2.clone(), range: Range::whole(&t2), layout: Layout::Target }]);
            tracker.emit(l);
            tracker.leave();
            tracker.emit(l);
        });
        let lives1 = tracker.take_lives();
        assert_eq!(lives1.len(), 2, "expected Writes(t1) then Begins(t2)");
        assert!(matches!(&lives1[0], Life::Writes(t) if t.id == t1.id));
        assert!(matches!(&lives1[1], Life::Begins(t) if t.id == t2.id));
        assert_eq!(tracker.counts.given, 1, "intra-list alias write must emit begins() discard barrier");
        let due1 = super::super::shared::goes(&lives1);
        assert_eq!(due1.iter().map(|t| t.id).collect::<Vec<_>>(), vec![t1.id], "only t1 needs in_front, never t2");
        assert!(shared.moves().is_empty(), "intra-list handoff must NOT evict t2 to committed VRAM");

        // Case 2: Reads(t1) -> Writes(t2) in ONE list without engine `given()`.
        let _ = super::super::shared::goes(&[Life::Begins(t1.clone())]);
        tracker.segment();
        tracker.enter();
        gpu.run(|l| {
            tracker.visit(&t1, Range::whole(&t1));
            tracker.after_visit(&t1, Range::whole(&t1));
            tracker.emit(l);
            tracker.bind(&[Bound { tex: t2.clone(), range: Range::whole(&t2), layout: Layout::Target }]);
            tracker.emit(l);
            tracker.leave();
            tracker.emit(l);
        });
        let lives2 = tracker.take_lives();
        assert_eq!(lives2.len(), 2, "expected Reads(t1) then Begins(t2)");
        assert!(matches!(&lives2[0], Life::Reads(t, Who::Engine) if t.id == t1.id));
        assert!(matches!(&lives2[1], Life::Begins(t) if t.id == t2.id));
        let due2 = super::super::shared::goes(&lives2);
        assert!(due2.is_empty(), "Reads(t1) -> Begins(t2) must NOT emit an in_front discard before Reads(t1)");
        assert!(shared.moves().is_empty(), "Reads(t1) -> Begins(t2) must NOT evict t2");

        crate::engine::pool::put(98, Vec::new());
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 Debug Layer must accept intra-list alias handoffs: {}", said.join(" | "));
    }

    /// Reproduces the `182456.log` mid-list lazy texture creation case (`tex218 -> tex331 -> tex436`, 19/19 identical):
    /// `t1` is recorded into an open command list BEFORE `t2`/`t3` exist in `Shared`, so `t1.held.over()` cannot add
    /// `t2`/`t3` to `self.taken`. When `t2`/`t3` are lazily created mid-list on the same heap slice and written,
    /// `entry()` + `takes()` MUST emit `Life::Begins` (0 `shared.moves()` evictions) and pass D3D12 Debug Layer.
    /// Also verifies `forget()` + `Has::Lost` read recovery and preserves same-texture read-then-write (no false discard).
    #[test]
    fn mid_list_lazy_alias_creation_and_forget_edge_emit_begins_with_zero_evictions_on_gpu() {
        let Some(gpu) = Gpu::get() else { return };
        let _one = crate::engine::pool::ONE.lock().unwrap_or_else(|e| e.into_inner());
        let shared = super::super::shared::Shared::with(&gpu.device, super::super::shared::Mode::On, false);
        let textures = Textures::sharing(&gpu.device, shared.clone()).expect("textures");

        let w1 = [3, 0, 0, 0, 1024, 0, 512, 1 | (1 << 16), 28, 1, 0, 0, TARGET | UNORDERED, 0u32];
        let w2 = [3, 0, 0, 0, 1024, 0, 512, 1 | (1 << 16), 26, 1, 0, 0, TARGET | UNORDERED, 0u32];
        let w3 = [3, 0, 0, 0, 1024, 0, 512, 1 | (1 << 16), 24, 1, 0, 0, TARGET | UNORDERED, 0u32];
        let make_obj = |w: [u32; 14], address: u64| {
            crate::render::resources::make(crate::render::resources::Of { desc: w, heap: [0; 5], flags: 0, address, _memory: None }, None)
        };
        let o1 = make_obj(w1, 0x7A00_0000);
        let o2 = make_obj(w2, 0x7A40_0000);
        let o3 = make_obj(w3, 0x7A80_0000);
        crate::engine::pool::put(
            99,
            vec![
                (o1, 0x7A00_0000, 4 << 20, [63, 67]),
                (o2, 0x7A40_0000, 4 << 20, [68, 69]),
                (o3, 0x7A80_0000, 4 << 20, [70, 81]),
                (0xDEAF, 0x7B00_0000, 4 << 20, [0, 100]),
            ],
        );

        // Create ONLY t1 before recording starts; t2 and t3 do NOT exist yet.
        let t1 = textures.of(o1, &w1).expect("t1");
        assert!(t1.share.as_ref().is_some_and(|h| h.over().is_empty()), "t1 starts with no overlapping peers yet");

        let mut tracker = Tracker::default();
        tracker.enter();
        let mut t2_out = None;
        let mut t3_out = None;
        gpu.run(|l| {
            // Step 63..67: bind/write t1 while t2/t3 do not exist.
            tracker.bind(&[Bound { tex: t1.clone(), range: Range::whole(&t1), layout: Layout::Target }]);
            tracker.emit(l);

            // Step 68..69: lazily create t2 mid-list on the same heap bytes as t1, then write t2.
            let t2 = textures.of(o2, &w2).expect("t2");
            assert!(t2.share.as_ref().is_some_and(|h| h.over().contains(&t1.id)), "t2 must alias t1");
            tracker.bind(&[Bound { tex: t2.clone(), range: Range::whole(&t2), layout: Layout::Target }]);
            tracker.emit(l);

            // Step 70..81: lazily create t3 mid-list on the same heap bytes, then write t3.
            let t3 = textures.of(o3, &w3).expect("t3");
            assert!(t3.share.as_ref().is_some_and(|h| h.over().contains(&t1.id)), "t3 must alias t1/t2");
            tracker.bind(&[Bound { tex: t3.clone(), range: Range::whole(&t3), layout: Layout::Target }]);
            tracker.emit(l);

            tracker.leave();
            tracker.emit(l);
            t2_out = Some(t2);
            t3_out = Some(t3);
        });
        let t2 = t2_out.expect("t2 created");
        let t3 = t3_out.expect("t3 created");
        let lives1 = tracker.take_lives();
        assert_eq!(lives1.len(), 3, "expected Writes(t1), Begins(t2), Begins(t3)");
        assert!(matches!(&lives1[0], Life::Writes(t) if t.id == t1.id));
        assert!(matches!(&lives1[1], Life::Begins(t) if t.id == t2.id));
        assert!(matches!(&lives1[2], Life::Begins(t) if t.id == t3.id));
        let due1 = super::super::shared::goes(&lives1);
        assert_eq!(due1.iter().map(|t| t.id).collect::<Vec<_>>(), vec![t1.id], "only t1 needs in_front");
        assert!(shared.moves().is_empty(), "mid-list lazy alias creation must trigger 0 SharedPool evictions");

        // Case 2: `forget()` resets `t1` to `Has::Unknown` while `t2` stays `Has::Lost`; next list reads `t2`
        // (`Has::Lost`) then writes `t1` -> defense-in-depth `lives` guard MUST emit `Begins(t1)`, 0 evictions.
        let _ = super::super::shared::goes(&[Life::Begins(t2.clone())]);
        tracker.segment();
        tracker.enter();
        tracker.takes(&t1, true, Who::Engine);
        tracker.leave();
        tracker.forget();
        tracker.enter();
        gpu.run(|l| {
            tracker.visit(&t2, Range::whole(&t2));
            tracker.after_visit(&t2, Range::whole(&t2));
            tracker.emit(l);
            tracker.bind(&[Bound { tex: t1.clone(), range: Range::whole(&t1), layout: Layout::Target }]);
            tracker.emit(l);
            tracker.leave();
            tracker.emit(l);
        });
        let lives2 = tracker.take_lives();
        assert_eq!(lives2.len(), 2, "expected Reads(t2) then Begins(t1) after forget()");
        assert!(matches!(&lives2[0], Life::Reads(t, Who::Engine) if t.id == t2.id));
        assert!(matches!(&lives2[1], Life::Begins(t) if t.id == t1.id));
        let due2 = super::super::shared::goes(&lives2);
        assert!(due2.is_empty(), "Reads(t2) -> Begins(t1) needs no in_front list");
        assert!(shared.moves().is_empty(), "forget() edge must trigger 0 SharedPool evictions");

        // Case 3: Negative guard — same-texture Read -> Write with NO overlapping alias touched in the segment
        // must keep `Life::Writes(t1)` and MUST NOT emit a destructive `Begins(t1)` discard.
        let _ = super::super::shared::goes(&[Life::Begins(t1.clone())]);
        tracker.segment();
        tracker.enter();
        gpu.run(|l| {
            tracker.visit(&t1, Range::whole(&t1));
            tracker.after_visit(&t1, Range::whole(&t1));
            tracker.emit(l);
            tracker.bind(&[Bound { tex: t1.clone(), range: Range::whole(&t1), layout: Layout::Target }]);
            tracker.emit(l);
            tracker.leave();
            tracker.emit(l);
        });
        let lives3 = tracker.take_lives();
        assert_eq!(lives3.len(), 2, "same-texture Read -> Write should emit Reads(t1) then Writes(t1)");
        assert!(matches!(&lives3[0], Life::Reads(t, Who::Engine) if t.id == t1.id));
        assert!(matches!(&lives3[1], Life::Writes(t) if t.id == t1.id));
        assert!(super::super::shared::goes(&lives3).is_empty(), "t1 is already alive so no in_front discard");
        assert!(shared.moves().is_empty(), "same-texture Read -> Write must trigger 0 evictions");

        crate::engine::pool::put(99, Vec::new());
        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 Debug Layer must accept mid-list lazy aliases cleanly: {}", said.join(" | "));
    }

    /// Verifies `Tracker::needs_split()` returns `true` ONLY when writing a `SharedPool` (`Mode::On`)
    /// texture would emit `Life::Writes(tex)` for a texture that actually has overlapping peers.
    #[test]
    fn needs_split_only_for_untracked_shared_write_with_overlapping_alias() {
        let Some(gpu) = Gpu::get() else { return };
        let _one = crate::engine::pool::ONE.lock().unwrap_or_else(|e| e.into_inner());
        let w = [3, 0, 0, 0, 1024, 0, 512, 1 | (1 << 16), 28, 1, 0, 0, TARGET | UNORDERED, 0u32];
        let make_obj = |address: u64| {
            crate::render::resources::make(crate::render::resources::Of { desc: w, heap: [0; 5], flags: 0, address, _memory: None }, None)
        };
        let o1 = make_obj(0x7C00_0000);
        let o2 = make_obj(0x7C40_0000);
        let o_solo = make_obj(0x7C80_0000);
        crate::engine::pool::put(
            97,
            vec![
                (o1, 0x7C00_0000, 4 << 20, [10, 20]),
                (o2, 0x7C40_0000, 4 << 20, [30, 40]),
                (o_solo, 0x7C80_0000, 4 << 20, [10, 40]),
                (0xDEB0, 0x7D00_0000, 4 << 20, [0, 100]),
            ],
        );

        // Mode::Watch must never request splits.
        let watch = super::super::shared::Shared::with(&gpu.device, super::super::shared::Mode::Watch, false);
        let watch_tex = Textures::sharing(&gpu.device, watch).expect("watch textures");
        let wt1 = watch_tex.of(o1, &w).expect("wt1");
        let _wt2 = watch_tex.of(o2, &w).expect("wt2");
        let tracker = Tracker::default();
        assert!(!tracker.needs_split(&wt1), "Mode::Watch must never split");

        // Mode::On with overlapping pair (t1, t2) and non-overlapping solo texture.
        let shared = super::super::shared::Shared::with(&gpu.device, super::super::shared::Mode::On, false);
        let textures = Textures::sharing(&gpu.device, shared).expect("shared textures");
        let plain = texture(&textures, 1, 1, 28, TARGET);
        let t1 = textures.of(o1, &w).expect("t1");
        let t2 = textures.of(o2, &w).expect("t2");
        let t_solo = textures.of(o_solo, &w).expect("t_solo");
        assert!(t1.share.as_ref().is_some_and(|h| h.over().contains(&t2.id)));
        assert!(t_solo.share.as_ref().is_some_and(|h| h.over().is_empty()));

        let mut tracker = Tracker::default();
        tracker.enter();
        assert!(!tracker.needs_split(&plain), "non-shared texture never splits");
        assert!(!tracker.needs_split(&t_solo), "shared texture without overlapping peers never splits");
        assert!(tracker.needs_split(&t1), "untracked shared texture with peer must request split");
        assert!(tracker.needs_split(&t2), "untracked shared peer must request split");

        // Once t1 is owned in this segment, t1 no longer splits, and t2 is already displaced (`taken`)
        // so t2 will emit inline `begins()` and needs no split.
        tracker.takes(&t1, true, Who::Engine);
        assert!(!tracker.needs_split(&t1), "Has::Own never splits");
        assert!(!tracker.needs_split(&t2), "displaced peer uses inline begins(), never splits");

        // After `forget()` resets t1 (in `states` -> `Has::Unknown`) with empty `lives`, `t1` would
        // emit `Life::Writes(t1)` again, so `needs_split(&t1)` must return true.
        tracker.leave();
        tracker.forget();
        tracker.enter();
        assert!(tracker.needs_split(&t1), "forgotten t1 back at Has::Unknown with empty lives must request split");

        crate::engine::pool::put(97, Vec::new());
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}
