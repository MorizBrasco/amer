// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The textures the game draws into and computes, as ordinary textures of the card (`docs/PC_RENDER.md`, "Textures").
//!
//! A texture object of the title that is a target, a depth texture or one shaders write gets a texture of its own here, made from the
//! title's description when something is first done with it: it is bound as a target, copied into, or a barrier of the engine's says that
//! shaders write it next ([`Textures::of`]). The engine makes all it might ever need while it starts, 4 GB at 2560x1440, and works in half of
//! that; until then the views of it show nothing (`views.rs`). Between lists every one of them lies in the layout COMMON: shaders read it and copies take it
//! there without a barrier, on any queue (`barriers.rs` moves it out and home within a list).

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{HSTRING, Interface};

use super::decode::{self, Part, family, members, pc_format, typeless};
use super::fast::Map;
use super::resources::{self, What};
use super::shared::{Held, Mode as ShareMode, Shared};
use super::space::{Space, Wants};
use crate::d3d::err;

pub(crate) const TARGET: u32 = 1;
pub(crate) const DEPTH: u32 = 2;
pub(crate) const UNORDERED: u32 = 4;
/// `D3D12_RESOURCE_FLAGS` the PC knows of the title's.
const PC_FLAGS: u32 = 0xf;
/// Frames after which no list uses a texture that was let go.
const FRAMES: u64 = 6;
/// Of so many MiB made or given up in one frame the log hears.
const MANY: u64 = 64;
/// When so many bytes wait for their frames to pass, they go before the engine makes others ([`Textures::make_room`]).
const WAITING: u64 = 256 << 20;
/// Depth formats and the typeless ones shaders read them through.
const DEPTH_FORMATS: [(u32, u32); 4] = [(20, 19), (40, 39), (45, 44), (55, 53)];
/// Formats shaders cannot write, and the ones they write them through.
const SRGB: [(u32, u32); 3] = [(29, 28), (91, 87), (93, 88)];
/// Formats the title writes as whole numbers and reads as another family (written, read).
const CASTS: [(u32, u32); 1] = [(42, 67)];
/// Formats some cards do not both render to and let shaders write, and what stands in.
const STAND_INS: [(u32, u32); 3] = [(86, 28), (115, 28), (67, 10)];

/// The title's description of a texture, read out of `D3D12_RESOURCE_DESC`'s words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shape {
    pub(crate) dimension: u32,
    pub(crate) width: u64,
    pub(crate) height: u32,
    /// Slices, or a volume's depth.
    pub(crate) depth: u32,
    pub(crate) mips: u32,
    pub(crate) format: u32,
    pub(crate) samples: u32,
    pub(crate) flags: u32,
}

impl Shape {
    pub(crate) fn of(words: &[u32; 14]) -> Shape {
        Shape {
            dimension: words[0],
            width: u64::from(words[4]) | u64::from(words[5]) << 32,
            height: words[6],
            depth: words[7] & 0xffff,
            mips: words[7] >> 16,
            format: words[8],
            samples: words[9].max(1),
            flags: words[12] & PC_FLAGS,
        }
    }
    pub(crate) fn volume(&self) -> bool {
        self.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D.0 as u32
    }
    /// Slices a barrier or a view counts (a volume is one).
    pub(crate) fn slices(&self) -> u32 {
        if self.volume() { 1 } else { self.depth.max(1) }
    }
    /// The game draws or computes into it.
    pub(crate) fn drawn(&self) -> bool {
        self.flags & (TARGET | DEPTH | UNORDERED) != 0
    }
}

/// Where the title's processor reads a texture that the card writes: in the title's memory, row by row, as in a buffer of the card's. (On the
/// console it is the texture itself that lies there. What a frame wrote goes there at its end, `Recorder::rows_in_place`: the title looks a frame
/// or more later.)
pub(crate) struct InPlace {
    pub(crate) rows: Rows,
    /// [`InPlace::NOT_YET`], [`InPlace::SHOWN`] or [`InPlace::GIVEN_UP`].
    stage: AtomicU8,
    /// Last frame (1-based) brought in, plus bit 0 = brought behind a word (`Order::Late`).
    last: AtomicU64,
    /// Brought more than once in the same frame at some point: stay inline with its list.
    often: AtomicBool,
}

/// Rows of a texture in the title's memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rows {
    pub(crate) address: u64,
    pub(crate) bytes: u64,
    pub(crate) footprint: D3D12_SUBRESOURCE_FOOTPRINT,
}

impl InPlace {
    const NOT_YET: u8 = 0;
    const SHOWN: u8 = 1;
    const GIVEN_UP: u8 = 2;

    /// The title's memory there is shown to the card from now on, for as long as the engine has the texture. `Ok(false)`: not now, because the card
    /// has memory of its own there yet.
    pub(crate) fn show(&self, space: &Space) -> Result<bool, String> {
        if self.stage.load(Acquire) == Self::SHOWN {
            return Ok(true);
        }
        let shown = space.show(self.rows.address, self.rows.bytes, Wants::Buffer)?;
        if shown && self.stage.compare_exchange(Self::NOT_YET, Self::SHOWN, AcqRel, Acquire).is_err() {
            // (Another list was first, or it was given up meanwhile.)
            space.no_longer(self.rows.address, self.rows.bytes);
        }
        Ok(shown)
    }

    /// It is brought in `frame` (counted from 1), behind a word if that may be (`goes_late`). Returns `[stay_inline, overtaken]`.
    pub(crate) fn again(&self, frame: u64, goes_late: bool) -> [bool; 2] {
        let mut late = false;
        let first = self.last.fetch_update(AcqRel, Acquire, |was| {
            late = was == (frame << 1 | 1);
            (was >> 1 != frame).then_some(frame << 1 | u64::from(goes_late && !self.often.load(Relaxed)))
        });
        if first.is_err() {
            self.often.store(true, Relaxed);
        }
        [self.often.load(Relaxed), first.is_err() && late]
    }

    pub(crate) fn given_up(&self) -> bool {
        self.stage.load(Acquire) == Self::GIVEN_UP
    }

    /// The engine gave the texture up. Whether the memory was shown for it.
    fn give_up(&self) -> bool {
        self.stage.swap(Self::GIVEN_UP, AcqRel) == Self::SHOWN
    }
}

/// Lazily-created per-plane UAV twin textures for depth textures that shaders may write (`DEPTH | UNORDERED`).
/// Many depth targets carry the console UAV flag but are only ever used as DSV/SRV, or only bind a stencil UAV (plane 1).
/// Materializing twins per-plane avoids allocating the 4B/px depth twin when only the 1B/px stencil twin is ever written (`-80%` twin VRAM).
struct LazyTwins {
    device: ID3D12Device10,
    twins: [OnceLock<Option<ID3D12Resource>>; 2],
    bytes: AtomicU64,
    counted: AtomicBool,
    stats: Arc<[AtomicU64; 2]>,
    /// Bitmask of planes (`bit 0 = depth`, `bit 1 = stencil`) for which a UAV view was actually created.
    uav_planes: AtomicU8,
}

/// Persistent descriptor slot showing a texture of ours, kept so [`super::views::Views::again`] can rebind it if moved out of shared memory.
#[derive(Clone, Copy)]
pub(crate) struct ShownSlot {
    pub(crate) slot: u32,
    pub(crate) words: Option<[u32; 10]>,
    pub(crate) unordered: bool,
}

/// A texture of ours.
pub(crate) struct Tex {
    pub(crate) resource: ID3D12Resource,
    /// Told apart for good (an object's address is used again).
    pub(crate) id: u32,
    /// The title's description it was made from.
    pub(crate) title: Shape,
    /// The card's format, and those it may be viewed in besides.
    pub(crate) format: u32,
    pub(crate) casts: Vec<u32>,
    /// Its flags on the card.
    pub(crate) flags: u32,
    pub(crate) planes: u32,
    /// The card has no depth texture that shaders write. They write these of the same texels, one for each plane, which lie at home as well;
    /// created lazily on first UAV view or `Layout::Written` barrier (`layouts.rs`).
    lazy_twins: Option<LazyTwins>,
    /// Memory of the card behind the base resource (`0` when backed by a shared heap or legacy alias pool).
    pub(crate) bytes: u64,
    pub(crate) in_place: Option<InPlace>,
    /// How the title lays it out in its memory (`D3D12_TEXTURE_LAYOUT`, its own numbers and all).
    pub(crate) laid: u32,
    /// True when this 4K UI target was allocated at 1920x1080 (`ui_half`).
    pub(crate) halved: bool,
    /// True when this texture shares backing memory in the legacy opt-in host alias pool (`poolheap`).
    pub(crate) pooled: bool,
    /// Sorted unique guest physical pool page numbers mapped under this pooled texture.
    pub(crate) pool_pages: Arc<[u64]>,
    /// Engine API object this texture was created for (`0` in synthetic tests).
    pub(crate) object: usize,
    /// Guest virtual address in the render-target pool (`0` if dedicated or in-place).
    pub(crate) place: u64,
    /// Persistent descriptor slots currently or previously showing this texture.
    slots: Mutex<Vec<ShownSlot>>,
    /// Lock-free last-written frame & WDDM minimum-priority flag for committed targets (`stale`).
    used: super::stale::Used,
    /// Render-graph lifetime shared heap slot (`LARP_POOL_SHARE`).
    /// MUST remain the last field so `resource` drops before the backing `ID3D12Heap`.
    pub(crate) share: Option<Held>,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Tex {}
// SAFETY: as above.
unsafe impl Sync for Tex {}

/// The plain numbers shaders write in place of plane `plane` of a depth texture made in the typeless `format`.
fn twin_format(format: u32, plane: u32) -> u32 {
    match (format, plane) {
        (53, _) => 56,
        (19, 1) => 62,
        _ => 41,
    }
}

impl Tex {
    /// Committed D3D12 resources owned exclusively by this texture (never `SharedPool` or legacy alias pool).
    fn committed_resources(&self) -> Vec<&ID3D12Resource> {
        if self.bytes == 0 || self.share.is_some() || self.pooled {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(3);
        out.push(&self.resource);
        if let Some(lt) = &self.lazy_twins {
            for cell in &lt.twins {
                if let Some(Some(r)) = cell.get() {
                    out.push(r);
                }
            }
        }
        out
    }

    /// Records that this texture is active in the current frame; restores `HIGH` residency priority
    /// if a committed target was previously demoted to `MINIMUM` by [`super::stale`].
    #[inline]
    pub(crate) fn touch(&self) {
        if self.bytes != 0 && self.share.is_none() && !self.pooled && self.used.again() {
            super::stale::count(&self.committed_resources(), false);
        }
    }

    pub(crate) fn depth(&self) -> bool {
        self.flags & DEPTH != 0
    }

    /// Shaders may write it.
    pub(crate) fn written(&self) -> bool {
        self.flags & UNORDERED != 0 || self.lazy_twins.is_some()
    }

    /// Whether this depth texture can materialize UAV twins on demand.
    pub(crate) fn wants_twins(&self) -> bool {
        self.lazy_twins.is_some()
    }

    /// Bitmask of depth/stencil planes (`bit 0 = depth`, `bit 1 = stencil`) that have an actual UAV view.
    /// Zero for depth+UAV textures that are only ever used as DSV/SRV (never bound as UAV).
    pub(crate) fn uav_planes(&self) -> u8 {
        self.lazy_twins.as_ref().map_or(0, |l| l.uav_planes.load(Acquire))
    }

    /// Actual card dimensions `(width, height)` — halved when [`Self::halved`] is true.
    pub(crate) fn actual_size(&self) -> (u64, u32) {
        if self.halved { super::ui_half::HALF } else { (self.title.width, self.title.height) }
    }

    /// Total card bytes currently materialized for this texture (base + any materialized twins).
    pub(crate) fn total_bytes(&self) -> u64 {
        self.bytes + self.lazy_twins.as_ref().map_or(0, |l| l.bytes.load(Relaxed))
    }

    /// Returns the already-materialized twin for `plane` without allocating, if any.
    pub(crate) fn twin_plane_if_ready(&self, plane: usize) -> Option<&ID3D12Resource> {
        self.lazy_twins.as_ref()?.twins.get(plane)?.get()?.as_ref()
    }

    /// Materializes the UAV twin resource for a single `plane` (`0 = depth`, `1 = stencil`) on first actual UAV use.
    /// Never allocates the unused sibling plane; never evicts once created until the `Tex` itself is retired.
    pub(crate) fn ensure_twin_plane(&self, plane: usize) -> Option<&ID3D12Resource> {
        let lazy = self.lazy_twins.as_ref()?;
        if plane >= self.planes as usize || plane >= 2 {
            return None;
        }
        lazy.twins[plane]
            .get_or_init(|| {
                let fmt = family(twin_format(self.format, plane as u32));
                let (w, h) = self.actual_size();
                let d = D3D12_RESOURCE_DESC1 {
                    Dimension: D3D12_RESOURCE_DIMENSION(self.title.dimension as i32),
                    Width: w,
                    Height: h,
                    DepthOrArraySize: self.title.depth.max(1) as u16,
                    MipLevels: self.title.mips as u16,
                    Format: DXGI_FORMAT(fmt as i32),
                    SampleDesc: DXGI_SAMPLE_DESC { Count: self.title.samples, Quality: 0 },
                    Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                    Flags: D3D12_RESOURCE_FLAGS(UNORDERED as i32),
                    ..Default::default()
                };
                let mut r: Option<ID3D12Resource> = None;
                // SAFETY: plain committed resource creation matching the parent texture's geometry.
                let res = unsafe {
                    lazy.device.CreateCommittedResource3(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &d,
                        D3D12_BARRIER_LAYOUT_COMMON,
                        None,
                        None,
                        None,
                        &mut r,
                    )
                };
                match res {
                    Ok(()) => {
                        if let Some(ref tex) = r {
                            // SAFETY: plain query of a live texture's description.
                            let added = unsafe { lazy.device.GetResourceAllocationInfo2(0, 1, &d, None) }.SizeInBytes;
                            lazy.bytes.fetch_add(added, Relaxed);
                            if !lazy.counted.swap(true, Relaxed) {
                                lazy.stats[0].fetch_add(1, Relaxed);
                            }
                            lazy.stats[1].fetch_add(added, Relaxed);
                            if super::crash::watched() {
                                let name = HSTRING::from(format!("picture {} twin {plane}, {}x{}x{} format {fmt}", self.id, self.title.width, self.title.height, self.title.depth));
                                // SAFETY: a texture just made; the name is copied.
                                let _ = unsafe { tex.SetName(&name) };
                            }
                        }
                        r
                    }
                    Err(e) => {
                        tracing::warn!(id = self.id, plane, error = %e, "PC renderer: lazy depth twin could not be made");
                        None
                    }
                }
            })
            .as_ref()
    }

    /// The texture a view for shaders is of, whose plane is `plane`.
    pub(crate) fn viewed(&self, unordered: bool, plane: u32) -> &ID3D12Resource {
        if unordered
            && let Some(lazy) = &self.lazy_twins
        {
            lazy.uav_planes.fetch_or(1u8 << (plane & 1), Release);
            self.ensure_twin_plane(plane as usize).unwrap_or(&self.resource)
        } else {
            &self.resource
        }
    }

    /// Records a persistent view slot showing this texture.
    pub(crate) fn shown_in(&self, now: ShownSlot) {
        let mut all = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        match all.iter_mut().find(|s| s.slot == now.slot) {
            Some(s) => *s = now,
            None => all.push(now),
        }
    }

    /// Snapshot of persistent descriptor slots recorded for this texture.
    pub(crate) fn shown(&self) -> Vec<ShownSlot> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether it is what the title's description asks for. (The number of levels may be given as "all".)
    pub(crate) fn fits(&self, shape: &Shape) -> bool {
        Shape { mips: shape.mips, ..self.title } == *shape
    }

    /// The format a view asks for, as the card can show it of this texture; `None`: it cannot.
    fn view_format(&self, asked: u32, unordered: bool, plane: u32) -> Option<u32> {
        let mut f = pc_format(asked);
        if unordered && self.lazy_twins.is_some() {
            // (Its depth format, or none: the plain numbers. 16-bit depth beside a stencil is 32-bit here, the same number.)
            let plain = twin_format(self.format, plane);
            let own = f == 0 || f == self.format || matches!(f, 20..=22 | 40 | 55) || (self.format, plane, f) == (19, 0, 56);
            let f = if own { plain } else { f };
            return (family(f) == family(plain)).then_some(f);
        }
        if self.depth() {
            // Each plane is read in the one colour format it has.
            return Some(match (self.format, plane) {
                (19, 1) => 22,
                (44, 1) => 47,
                (19, _) if f == 22 => 22,
                (44, _) if f == 47 => 47,
                (19, _) => 21,
                (44, _) => 46,
                (39, _) => 41,
                (53, _) => 56,
                _ => return None,
            });
        }
        if f == 0 {
            f = self.format;
        }
        if unordered && let Some(&(_, plain)) = SRGB.iter().find(|&&(s, _)| s == f) {
            f = plain;
        }
        if f == self.format && !typeless(f) || self.casts.contains(&f) {
            return Some(f);
        }
        if STAND_INS.iter().any(|&(of, by)| of == f && by == self.format) {
            return Some(self.format);
        }
        // A typeless texture shows as any of its family.
        (typeless(self.format) && family(f) == self.format && f != self.format).then_some(f)
    }

    /// Whether a view of this dimension can be of it (`D3D12_SRV_DIMENSION`; those for shaders' writes and for targets have the same numbers). One
    /// that cannot takes the card down.
    fn shows_as(&self, dimension: u32) -> bool {
        let t = &self.title;
        let flat = |samples: bool| t.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32 && (t.samples > 1) == samples;
        match dimension {
            2 | 3 => t.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D.0 as u32,
            4 | 5 => flat(false),
            6 | 7 => flat(true),
            8 => t.volume(),
            9 | 10 => flat(false) && t.depth >= 6 && t.width == u64::from(t.height),
            _ => false,
        }
    }

    /// The whole texture as a shader view's words, for a view with none of its own.
    fn whole(&self, unordered: bool) -> [u32; 10] {
        let array = self.title.slices() > 1;
        let kind = match (self.title.dimension, array, self.title.samples > 1) {
            (2, false, _) => 2,
            (2, true, _) => 3,
            (4, _, _) => 8,
            (_, false, false) => 4,
            (_, true, false) => 5,
            (_, false, true) => 6,
            (_, true, true) => 7,
        };
        let mut w = [0u32; 10];
        w[1] = kind;
        if unordered {
            match kind {
                8 => w[4] = u32::MAX,
                3 | 5 => w[4] = self.title.slices(),
                7 => w[3] = self.title.slices(),
                _ => {}
            }
        } else {
            w[2] = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
            match kind {
                7 => w[5] = self.title.slices(),
                6 => {}
                3 | 5 => (w[5], w[7]) = (u32::MAX, self.title.slices()),
                _ => w[5] = u32::MAX,
            }
        }
        w
    }

    /// A shader (`unordered`: unordered access) view's words as the card takes them, and the part of the texture they name.
    pub(crate) fn view(&self, words: Option<&[u32; 10]>, unordered: bool) -> Option<([u32; 10], Part)> {
        if unordered && !self.written() {
            return None;
        }
        let mut w = words.copied().unwrap_or_else(|| self.whole(unordered));
        if !self.shows_as(w[1]) {
            return None;
        }
        let depth = if self.title.volume() { self.title.depth } else { self.title.slices() };
        let mut part = decode::part(&w, unordered, self.title.mips, depth, self.title.volume())?;
        if part.plane >= self.planes {
            return None;
        }
        // (The plane follows the format: a stencil view that names plane 0 is of plane 1.)
        let bytes = matches!(pc_format(w[0]), 60..=62);
        if self.planes == 2 && bytes {
            part.plane = 1;
        }
        w[0] = self.view_format(w[0], unordered, part.plane)?;
        if !self.depth() {
            return Some((w, part));
        }
        if unordered {
            // (What shaders write has one plane.)
            match w[1] {
                4 => w[3] = 0,
                5 => w[5] = 0,
                _ => {}
            }
        } else if matches!(w[0], 22 | 47) {
            part.plane = 1;
            match w[1] {
                4 => w[6] = 1,
                5 => w[8] = 1,
                _ => {}
            }
            if bytes {
                // The card shows a stencil in green, a view of plain bytes has it in red.
                let of = |n: u32| [1, 4, 4, 5, 4, 5, 6, 7][(w[2] >> (3 * n) & 7) as usize] << (3 * n);
                w[2] = w[2] & !0xfff | of(0) | of(1) | of(2) | of(3);
            }
        }
        Some((w, part))
    }

    /// The words of a target view (`depth`: a depth view) and the part they name.
    pub(crate) fn target_view(&self, words: Option<&[u32; 6]>, depth: bool) -> Option<([u32; 6], Part)> {
        if self.flags & if depth { DEPTH } else { TARGET } == 0 {
            return None;
        }
        let slices = self.title.slices();
        let multi = self.title.samples > 1;
        let mut w = words.copied().unwrap_or_else(|| {
            let mut w = [0u32; 6];
            if depth {
                w[1] = match (slices > 1, multi) {
                    (false, false) => 3,
                    (true, false) => 4,
                    (false, true) => 5,
                    (true, true) => 6,
                };
                match w[1] {
                    4 => w[5] = slices,
                    6 => w[4] = slices,
                    _ => {}
                }
            } else {
                w[1] = match (self.title.volume(), slices > 1, multi) {
                    (true, _, _) => 8,
                    (_, false, false) => 4,
                    (_, true, false) => 5,
                    (_, false, true) => 6,
                    (_, true, true) => 7,
                };
                match w[1] {
                    5 | 8 => w[4] = if w[1] == 8 { u32::MAX } else { slices },
                    7 => w[3] = slices,
                    _ => {}
                }
            }
            w
        });
        // (The dimensions of depth views are one behind.)
        if !self.shows_as(w[1] + u32::from(depth)) {
            return None;
        }
        let part = |mip: u32, first: u32, count: u32| -> Option<Part> {
            let count = if count == u32::MAX { slices.checked_sub(first)? } else { count };
            (mip < self.title.mips.max(1) && count > 0 && first < slices && count <= slices - first)
                .then_some(Part { first_mip: mip, mips: 1, first_slice: first, slices: count, plane: 0 })
        };
        let part = if depth {
            // (Word 2: the flags.)
            match w[1] {
                1 | 3 => part(w[3], 0, 1),
                2 | 4 => part(w[3], w[4], w[5]),
                5 => part(0, 0, 1),
                6 => part(0, w[3], w[4]),
                _ => None,
            }
        } else {
            match w[1] {
                2 | 4 | 8 => part(w[2], 0, 1),
                3 | 5 => part(w[2], w[3], w[4]),
                6 => part(0, 0, 1),
                7 => part(0, w[2], w[3]),
                _ => None,
            }
        }?;
        w[0] = if depth {
            DEPTH_FORMATS.iter().find(|&&(_, typeless)| typeless == self.format).map(|&(typed, _)| typed).unwrap_or(self.format)
        } else {
            self.view_format(w[0], false, 0)?
        };
        Some((w, part))
    }
}

/// What the card says of formats, asked once.
struct Cards {
    /// Of [`STAND_INS`]: whether the other one is needed.
    stand_in: [bool; 3],
    device: ID3D12Device10,
}

/// A texture that was given up: in which frame, whether it was to go before that has passed, and its snapshot byte count.
struct Gone {
    frame: u64,
    held: bool,
    bytes: u64,
    tex: Arc<Tex>,
}

/// Takes the textures with these numbers out of every view when no list is begun that the card is not through with. An error: it did not come to
/// that, and nothing was done; so many lists were not sent, and so many the card had.
type Room = dyn Fn(&HashSet<u32>) -> Result<(), [usize; 2]> + Send + Sync;

/// See the module.
pub(crate) struct Textures {
    cards: Cards,
    by_object: RwLock<Map<usize, Arc<Tex>>>,
    /// Objects of textures the card writes, by the address of their memory: the last that was made there.
    targets: RwLock<Map<u64, usize>>,
    /// Objects of textures that are only copied into, by the address of their memory or their handle.
    copied: RwLock<Map<u64, usize>>,
    next: AtomicU32,
    /// Those with a place in the title's memory ([`Tex::in_place`]) that the frame's lists wrote so far.
    wrote: Mutex<Vec<Arc<Tex>>>,
    pub(crate) counts: Counts,
    /// Shared counters `[materialized_twins, materialized_twin_bytes]` updated by lazy depth twin creation.
    twin_stats: Arc<[AtomicU64; 2]>,
    /// The last few creations that failed, for the report.
    failed: Mutex<Vec<String>>,
    /// Released or made anew: lists in flight may still use them. The bytes of those that are not held, and with how many they do not wait for the
    /// frames.
    gone: Mutex<VecDeque<Gone>>,
    pub(super) waiting: AtomicU64,
    pub(super) enough: AtomicU64,
    room: OnceLock<Box<Room>>,
    /// The frame in which it did not come to that. (Held by whoever makes room.)
    in_vain: Mutex<Option<u64>>,
    frame: AtomicU64,
    /// Is told the objects of textures just made.
    born: OnceLock<Box<dyn Fn(usize) + Send + Sync>>,
    /// Render-graph lifetime shared heap allocator (`LARP_POOL_SHARE`).
    pub(crate) shared: Arc<Shared>,
    /// Is told the bytes of the title's memory that were shown for a texture ([`InPlace::show`]) when it is given up.
    left: OnceLock<Box<dyn Fn(u64, u64) + Send + Sync>>,
}

#[derive(Default)]
pub(crate) struct Counts {
    pub(crate) made: AtomicU64,
    pub(crate) again: AtomicU64,
    pub(crate) failed: AtomicU64,
    pub(crate) released: AtomicU64,
    pub(crate) twins: AtomicU64,
    /// Textures of the files' kind the game copied into.
    pub(crate) taken_over: AtomicU64,
    pub(crate) bytes: AtomicU64,
    /// Textures the title's processor reads in place; copies of rows for it, and their bytes.
    pub(crate) in_place: AtomicU64,
    pub(crate) rows: AtomicU64,
    pub(crate) row_bytes: AtomicU64,
    /// Bytes given up so far.
    given_up: AtomicU64,
    /// Bytes made and given up until the frame before.
    before: [AtomicU64; 2],
}

/// Guest virtual address of a texture object (0 for synthetic/file handles).
fn placed(object: usize) -> u64 {
    match (object >= 0x1_0000).then(|| resources::what(object)).flatten() {
        Some(What::Texture { address, .. }) if !super::files::is_handle(address) => address,
        _ => 0,
    }
}

impl Textures {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Textures, String> {
        Self::sharing(device, Shared::new(device))
    }

    pub(crate) fn sharing(device: &ID3D12Device, shared: Arc<Shared>) -> Result<Textures, String> {
        let stand_in = STAND_INS.map(|(f, _)| {
            let mut s = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: DXGI_FORMAT(f as i32), ..Default::default() };
            let both = D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0 | D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0;
            // SAFETY: a plain query into our own structure.
            let r = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut s).cast(), size_of_val(&s) as u32) };
            r.is_err() || s.Support1.0 & both != both
        });
        Ok(Textures {
            cards: Cards { stand_in, device: device.cast().map_err(err("the device is no ID3D12Device10"))? },
            by_object: RwLock::default(),
            targets: RwLock::default(),
            copied: RwLock::default(),
            next: AtomicU32::new(1),
            wrote: Mutex::default(),
            counts: Counts::default(),
            twin_stats: Arc::new([AtomicU64::new(0), AtomicU64::new(0)]),
            failed: Mutex::new(Vec::new()),
            gone: Mutex::new(VecDeque::new()),
            waiting: AtomicU64::new(0),
            enough: AtomicU64::new(WAITING),
            room: OnceLock::new(),
            in_vain: Mutex::default(),
            frame: AtomicU64::new(0),
            born: OnceLock::new(),
            shared,
            left: OnceLock::new(),
        })
    }

    /// Who is told the object of each texture that is made, on the thread that needed it. (Once.)
    pub(crate) fn on_birth(&self, tell: Box<dyn Fn(usize) + Send + Sync>) {
        let _ = self.born.set(tell);
    }

    /// Who is told of memory that was shown for a texture and needs to be no longer. (Once.)
    pub(crate) fn on_leaving(&self, tell: Box<dyn Fn(u64, u64) + Send + Sync>) {
        let _ = self.left.set(tell);
    }

    /// Who makes room before many are made ([`Self::make_room`]). (Once.)
    pub(crate) fn on_want_of_room(&self, make: Box<Room>) {
        let _ = self.room.set(make);
    }

    /// The card's description of a title texture: format, castable formats, flags.
    fn plan(&self, t: &Shape) -> (u32, Vec<u32>, u32) {
        let mut flags = t.flags;
        let mut format = pc_format(t.format);
        if flags & DEPTH != 0 {
            // A PC depth texture is never written by shaders.
            flags &= !UNORDERED;
            if let Some(&(_, typeless)) = DEPTH_FORMATS.iter().find(|&&(typed, _)| typed == format) {
                format = typeless;
            }
            return (format, Vec::new(), flags);
        }
        if flags & (TARGET | UNORDERED) != 0
            && let Some(i) = STAND_INS.iter().position(|&(f, _)| f == format)
            && self.cards.stand_in[i]
        {
            format = STAND_INS[i].1;
        }
        // (An sRGB texture shaders write is made in its plain twin: the views say which is meant.)
        if flags & UNORDERED != 0 && let Some(&(_, plain)) = SRGB.iter().find(|&&(s, _)| s == format) {
            format = plain;
        }
        let mut casts: Vec<u32> = if typeless(format) { Vec::new() } else { members(format).filter(|&m| m != format).collect() };
        if flags & UNORDERED != 0 {
            casts.extend(CASTS.iter().filter(|c| c.0 == format).map(|c| c.1));
        }
        (format, casts, flags)
    }

    /// Makes a texture for a description.
    pub(crate) fn make(&self, title: Shape) -> Result<Tex, String> {
        self.make_for(title, 0, 0, false, false)
    }

    /// Makes a texture for `title`, optionally halving 4K UI dimensions (`halved`).
    pub(crate) fn make_sized(&self, title: Shape, halved: bool) -> Result<Tex, String> {
        self.make_for(title, 0, 0, false, halved)
    }

    /// Places a render-graph transient texture into a shared heap (`LARP_POOL_SHARE`) when eligible.
    /// In `Watch` mode creates a committed resource while still tracking shared lifetime ownership.
    fn create_among_others(
        &self,
        title: &Shape,
        desc: &D3D12_RESOURCE_DESC1,
        format: u32,
        flags: u32,
        casts: &[u32],
        object: usize,
        address: u64,
        id: u32,
    ) -> Option<(ID3D12Resource, Held, bool)> {
        if object < 0x1_0000 || title.samples > 1 || self.shared.mode() == ShareMode::Off {
            return None;
        }
        let list: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
        let (count, formats) = (list.len() as u32, list.as_ptr());
        // SAFETY: plain allocation query for a valid resource desc and castable format list.
        let size = unsafe {
            match self.cards.device.cast::<ID3D12Device12>() {
                Ok(device) if count != 0 => device.GetResourceAllocationInfo3(0, 1, desc, Some(&count), Some(&formats), None),
                _ => self.cards.device.GetResourceAllocationInfo2(0, 1, desc, None),
            }
        };
        let place = self.shared.place(
            &self.cards.device.clone().into(),
            (object, address, id),
            (size.SizeInBytes, size.Alignment),
            flags & (TARGET | DEPTH) != 0,
        )?;
        let Some((heap, at)) = place.at else {
            // Watch mode: committed resource with ownership tracking.
            let mut r: Option<ID3D12Resource> = None;
            // SAFETY: plain committed resource creation.
            let res = unsafe {
                self.cards.device.CreateCommittedResource3(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    desc,
                    D3D12_BARRIER_LAYOUT_COMMON,
                    None,
                    None,
                    (!list.is_empty()).then_some(list.as_slice()),
                    &mut r,
                )
            };
            return res.ok().and(r).map(|res| (res, place.held, false));
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: heap and aligned offset verified by `Shared::place`, kept alive by `place.held`.
        let created = unsafe {
            self.cards.device.CreatePlacedResource2(
                &heap,
                at,
                desc,
                D3D12_BARRIER_LAYOUT_COMMON,
                None,
                (!list.is_empty()).then_some(list.as_slice()),
                &mut made,
            )
        };
        match (created, made) {
            (Ok(()), Some(r)) => Some((r, place.held, true)),
            (err, _) => {
                self.shared.refuse(&format!("{title:?} as format {format} at {at:#x} of a heap: {err:?}"));
                None
            }
        }
    }

    /// Makes a texture for `title` at optional guest `address`, using render-graph sharing or opt-in alias pool when eligible.
    pub(crate) fn make_for(&self, title: Shape, object: usize, address: u64, own_memory: bool, halved: bool) -> Result<Tex, String> {
        let (format, mut casts, flags) = self.plan(&title);
        let id = self.next.fetch_add(1, Relaxed);
        let (width, height) = if halved { super::ui_half::HALF } else { (title.width, title.height) };
        let desc = |format: u32, flags: u32| D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION(title.dimension as i32),
            Width: width,
            Height: height,
            DepthOrArraySize: title.depth.max(1) as u16,
            MipLevels: title.mips as u16,
            Format: DXGI_FORMAT(format as i32),
            SampleDesc: DXGI_SAMPLE_DESC { Count: title.samples, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAGS(flags as i32),
            ..Default::default()
        };
        let mut share: Option<Held> = None;
        let mut in_shared_heap = false;
        let shared_made = (!own_memory && address != 0 && !super::files::is_handle(address) && !super::poolheap::enabled())
            .then(|| self.create_among_others(&title, &desc(format, flags), format, flags, &casts, object, address, id))
            .flatten();
        let in_pool = (shared_made.is_none() && !halved && !own_memory && address != 0 && !super::files::is_handle(address))
            .then(|| super::poolheap::texture(&self.cards.device, address as usize, &title, format, flags, |s| self.plan(s)))
            .flatten();
        let mut pooled = false;
        let mut pool_pages: Arc<[u64]> = Arc::from([]);
        let create_pooled = |place: &super::poolheap::Where, format: u32, flags: u32, casts: &[u32]| -> windows::core::Result<Option<ID3D12Resource>> {
            let list: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
            let casts_opt = (!list.is_empty()).then_some(list.as_slice());
            let d = desc(format, flags);
            let mut r: Option<ID3D12Resource> = None;
            match place {
                super::poolheap::Where::Placed(heap, offset, _) => {
                    // SAFETY: live device & heap; layout verified by poolheap.
                    unsafe {
                        self.cards.device.CreatePlacedResource2(
                            heap,
                            *offset,
                            &d,
                            D3D12_BARRIER_LAYOUT_COMMON,
                            None,
                            casts_opt,
                            &mut r,
                        )?;
                    }
                    if let Some(ref res) = r
                        && super::poolheap::hold(res, heap)
                    {
                        return Ok(r);
                    }
                    Ok(None)
                }
                super::poolheap::Where::Tiled(heap, tiles, _) => {
                    let rd = super::poolheap::reserved_desc(&d);
                    // SAFETY: live device; tile mappings queued via poolheap::map ahead of submission.
                    unsafe {
                        self.cards.device.CreateReservedResource2(
                            &rd,
                            D3D12_BARRIER_LAYOUT_COMMON,
                            None,
                            None,
                            casts_opt,
                            &mut r,
                        )?;
                    }
                    if let Some(ref res) = r
                        && super::poolheap::map(&self.cards.device, res, heap, tiles)
                    {
                        return Ok(r);
                    }
                    Ok(None)
                }
            }
        };
        let create = |format: u32, flags: u32, casts: &[u32]| -> windows::core::Result<Option<ID3D12Resource>> {
            let list: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
            let mut r: Option<ID3D12Resource> = None;
            // SAFETY: a plain creation; the descriptions and the list live for the call.
            unsafe {
                self.cards.device.CreateCommittedResource3(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc(format, flags),
                    D3D12_BARRIER_LAYOUT_COMMON,
                    None,
                    None,
                    if list.is_empty() { None } else { Some(&list) },
                    &mut r,
                )?;
            }
            Ok(r)
        };
        let mut used = format;
        let mut made = if let Some((res, held, placed_in_heap)) = shared_made {
            share = Some(held);
            in_shared_heap = placed_in_heap;
            Ok(Some(res))
        } else if let Some(ref place) = in_pool {
            let first = create_pooled(place, format, flags, &casts);
            if matches!(first, Ok(Some(_))) {
                pooled = true;
                first
            } else if !casts.is_empty() {
                let mut retry_casts = Vec::new();
                std::mem::swap(&mut casts, &mut retry_casts);
                let fam = family(format);
                let second = create_pooled(place, fam, flags, &[]);
                if matches!(second, Ok(Some(_))) {
                    used = fam;
                    pooled = true;
                    second
                } else {
                    casts = retry_casts;
                    super::poolheap::refused();
                    create(format, flags, &casts)
                }
            } else {
                super::poolheap::refused();
                create(format, flags, &casts)
            }
        } else {
            create(format, flags, &casts)
        };
        if !pooled && !in_shared_heap && !matches!(made, Ok(Some(_))) && !casts.is_empty() {
            // Typeless shows as all of its family; only what other families read is lost.
            casts.clear();
            used = family(format);
            made = create(used, flags, &[]);
        }
        let resource = match made {
            Ok(Some(r)) => r,
            Ok(None) => return Err(format!("{title:?}: nothing came back")),
            Err(e) => return Err(format!("{title:?} as format {used}: {e}")),
        };
        if pooled
            && let Some(place) = in_pool
        {
            pool_pages = match place {
                super::poolheap::Where::Placed(_, _, pages) | super::poolheap::Where::Tiled(_, _, pages) => pages,
            };
        }
        // SAFETY: a plain query of a live texture's description.
        let bytes = |format: u32, flags: u32| unsafe { self.cards.device.GetResourceAllocationInfo2(0, 1, &desc(format, flags), None) }.SizeInBytes;
        let all = if pooled || in_shared_heap { 0 } else { bytes(used, flags) };
        let planes = if matches!(used, 19 | 44) { 2 } else { 1 };
        // (24-bit depth is copied to and from nothing else; the console has none.)
        let wants_twins = title.flags & (DEPTH | UNORDERED) == DEPTH | UNORDERED && matches!(used, 19 | 39 | 53) && title.samples == 1;
        let lazy_twins = wants_twins.then(|| LazyTwins {
            device: self.cards.device.clone(),
            twins: [OnceLock::new(), OnceLock::new()],
            bytes: AtomicU64::new(0),
            counted: AtomicBool::new(false),
            stats: self.twin_stats.clone(),
            uav_planes: AtomicU8::new(0),
        });
        // (All levels: the title may leave their number to the API.)
        // SAFETY: as above.
        let mips = unsafe { resource.GetDesc() }.MipLevels.into();
        self.counts.bytes.fetch_add(all, Relaxed);
        super::listing::made(id, title.width, title.height, format);
        if super::crash::watched() {
            let name = HSTRING::from(format!("picture {id}, {}x{}x{} format {format}", title.width, title.height, title.depth));
            // SAFETY: a texture just made; the name is copied.
            let _ = unsafe { resource.SetName(&name) };
        }
        if halved {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::info!(
                    "PC renderer: interface targets made 1920x1080 for <=1080p output on <=8 GB card (set LARP_UI_HALF=0 to disable)"
                );
            });
        }
        Ok(Tex {
            resource,
            id,
            title: Shape { mips, ..title },
            format: used,
            casts,
            flags,
            planes,
            lazy_twins,
            bytes: all,
            in_place: None,
            laid: 0,
            halved,
            pooled,
            pool_pages,
            object: 0,
            place: 0,
            slots: Mutex::default(),
            used: super::stale::Used::now(),
            share,
        })
    }

    /// Whether the title's processor reads the texture in place, and where: the title lays those out in plain rows (which begin on 256 bytes, as a
    /// copy's into a buffer do), and nothing else that the card writes.
    fn in_place(&self, t: &Tex, object: usize, words: &[u32; 14]) -> Option<InPlace> {
        /// `D3D12_TEXTURE_LAYOUT_ROW_MAJOR`, and the console's own word for it.
        const PLAIN: [u32; 2] = [1, 0x100];
        let simple = t.title.mips == 1 && t.title.depth <= 1 && t.title.samples == 1 && !t.depth() && family(t.format) == family(pc_format(t.title.format));
        if !PLAIN.contains(&words[11]) || !simple {
            return None;
        }
        let Some(What::Texture { address, .. }) = resources::what(object) else { return None };
        if address == 0 || super::files::is_handle(address) || super::files::word(address).is_none() {
            return None;
        }
        let (mut at, mut rows) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0);
        // SAFETY: plain questions about a live texture.
        unsafe { self.cards.device.GetCopyableFootprints(&t.resource.GetDesc(), 0, 1, 0, Some(&mut at), Some(&mut rows), None, None) };
        let bytes = u64::from(at.Footprint.RowPitch) * u64::from(rows);
        Some(InPlace {
            rows: Rows { address, bytes, footprint: at.Footprint },
            stage: AtomicU8::new(InPlace::NOT_YET),
            last: AtomicU64::new(0),
            often: AtomicBool::new(false),
        })
    }

    /// The texture of the title's object at `object`, if something was done with it already. (One of another object that had the address
    /// before goes.)
    pub(crate) fn fitting(&self, object: usize, words: &[u32; 14]) -> Option<Arc<Tex>> {
        let t = self.get(object)?;
        if t.fits(&Shape::of(words)) {
            return Some(t);
        }
        self.counts.again.fetch_add(1, Relaxed);
        self.released(object, t.id);
        None
    }

    /// The same for whoever draws, computes or copies into it: made now if it is not there.
    ///
    /// It is made outside the lock: that takes 0.05 to 0.5 ms, and every draw of every other list looks textures up meanwhile. When two lists want
    /// the same one at the same time, the one that is there first stays.
    pub(crate) fn of(&self, object: usize, words: &[u32; 14]) -> Option<Arc<Tex>> {
        let shape = Shape::of(words);
        let there = |all: &Map<usize, Arc<Tex>>| all.get(&object).filter(|t| t.fits(&shape)).cloned();
        let known = there(&self.by_object.read().unwrap_or_else(|e| e.into_inner()));
        if known.is_some() {
            return known;
        }
        let own = resources::own_memory(object);
        let address = if object >= 0x1_0000 {
            match resources::what(object) {
                Some(What::Texture { address, .. }) => address,
                _ => 0,
            }
        } else {
            0
        };
        let halved = (shape.width, shape.height) == super::ui_half::FULL
            && super::ui_half::should_halve(&shape, own, object, address);
        match self.make_for(shape, object, address, own, halved) {
            Ok(mut t) => {
                (t.laid, t.in_place) = (words[11], self.in_place(&t, object, words));
                (t.object, t.place) = (object, if t.in_place.is_none() { placed(object) } else { 0 });
                let t = Arc::new(t);
                #[cfg(test)]
                tests::MEANWHILE.take().into_iter().for_each(|f| f());
                let before = {
                    let mut all = self.by_object.write().unwrap_or_else(|e| e.into_inner());
                    if let Some(first) = there(&all) {
                        drop(all);
                        if let Some(held) = &t.share {
                            held.leaves();
                        }
                        // (Nobody has seen this one; keep pooled tiled resources alive until pending UpdateTileMappings completes.)
                        if t.pooled {
                            self.retire(t);
                        } else {
                            self.counts.given_up.fetch_add(t.bytes, Relaxed);
                        }
                        return Some(first);
                    }
                    all.insert(object, t.clone())
                };
                self.counts.made.fetch_add(1, Relaxed);
                self.counts.in_place.fetch_add(t.in_place.is_some().into(), Relaxed);
                if let Some(before) = before {
                    self.counts.again.fetch_add(1, Relaxed);
                    self.retire(before);
                }
                if let Some(tell) = self.born.get() {
                    tell(object);
                }
                Some(t)
            }
            Err(why) => {
                self.counts.failed.fetch_add(1, Relaxed);
                let mut f = self.failed.lock().unwrap_or_else(|e| e.into_inner());
                if f.len() < 16 && !f.contains(&why) {
                    tracing::warn!(why, "PC renderer: a texture could not be made");
                    f.push(why);
                }
                None
            }
        }
    }

    /// The engine made an object for a texture the card writes, whose memory begins at `address`.
    pub(crate) fn made_at(&self, address: u64, object: usize) {
        if address != 0 {
            self.targets.write().unwrap_or_else(|e| e.into_inner()).insert(address, object);
        }
    }
    /// The last one it made there, for a view that names it by the address.
    pub(crate) fn target_at(&self, address: u64) -> Option<usize> {
        self.targets.read().unwrap_or_else(|e| e.into_inner()).get(&address).copied()
    }

    /// The engine gave up an object, whose memory is at `address`: its texture goes when the last list and view that hold it are done, and no view
    /// finds it by the address.
    pub(crate) fn let_go(&self, object: usize, address: u64) {
        for book in [&self.targets, &self.copied] {
            // (Most stand in neither.)
            let its = |all: &Map<u64, usize>| all.get(&address) == Some(&object);
            if its(&book.read().unwrap_or_else(|e| e.into_inner())) {
                let mut all = book.write().unwrap_or_else(|e| e.into_inner());
                if its(&all) {
                    all.remove(&address);
                }
            }
        }
        if let Some(id) = self.get(object).map(|t| t.id) {
            self.released(object, id);
        }
    }

    /// Texture `id` is an object's no longer: it goes as said above. (The object may have another by now.)
    fn released(&self, object: usize, id: u32) {
        let mut all = self.by_object.write().unwrap_or_else(|e| e.into_inner());
        if all.get(&object).is_some_and(|t| t.id == id)
            && let Some(t) = all.remove(&object)
        {
            drop(all);
            self.counts.released.fetch_add(1, Relaxed);
            self.retire(t);
        }
    }

    /// A list wrote these, which the title's processor reads in place.
    pub(crate) fn wrote(&self, these: Vec<Arc<Tex>>) {
        if !these.is_empty() {
            let mut all = self.wrote.lock().unwrap_or_else(|e| e.into_inner());
            for t in these {
                // (The last that was written goes last: two may lie in the same memory.)
                all.retain(|o| o.id != t.id);
                all.push(t);
            }
        }
    }

    /// All of those since the last time it was asked.
    pub(crate) fn written(&self) -> Vec<Arc<Tex>> {
        std::mem::take(&mut *self.wrote.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Moves a texture out of shared memory (into committed VRAM on next use) when only `holders` persistent view slots reference it.
    pub(crate) fn moves_out(&self, object: usize, id: u32, holders: usize) -> Option<Arc<Tex>> {
        let t = {
            let mut all = self.by_object.write().unwrap_or_else(|e| e.into_inner());
            if !all.get(&object).is_some_and(|t| t.id == id && Arc::strong_count(t) == 1 + holders) {
                return None;
            }
            all.remove(&object)?
        };
        self.retire(t.clone());
        self.shared.moved(id, true);
        Some(t)
    }

    /// True if `object` qualifies for render-graph shared placement (`LARP_POOL_SHARE=on`).
    pub(crate) fn would_share(&self, object: usize) -> bool {
        self.shared.on() && self.shared.wants(object, placed(object))
    }

    /// Returns `object`'s texture if its ID matches `id`.
    pub(crate) fn known(&self, object: usize, id: u32) -> Option<Arc<Tex>> {
        self.by_object.read().unwrap_or_else(|e| e.into_inner()).get(&object).filter(|t| t.id == id).cloned()
    }

    /// True if `object`'s current texture has ID `id`.
    pub(crate) fn is_of(&self, object: usize, id: u32) -> bool {
        self.by_object.read().unwrap_or_else(|e| e.into_inner()).get(&object).is_some_and(|t| t.id == id)
    }

    fn retire(&self, t: Arc<Tex>) {
        if let Some(held) = &t.share {
            held.leaves();
            self.shared.moved(t.id, false);
        }
        if let Some(p) = &t.in_place {
            // (Nobody reads it there any more, and by the frame's end the memory may be somebody else's.)
            self.wrote.lock().unwrap_or_else(|e| e.into_inner()).retain(|o| o.id != t.id);
            if p.give_up()
                && let Some(tell) = self.left.get()
            {
                tell(p.rows.address, p.rows.bytes);
            }
        }
        let bytes = t.total_bytes();
        self.counts.given_up.fetch_add(bytes, Relaxed);
        self.waiting.fetch_add(bytes, Relaxed);
        let mut gone = self.gone.lock().unwrap_or_else(|e| e.into_inner());
        gone.push_back(Gone { frame: self.frame.load(Relaxed), held: false, bytes, tex: t });
    }

    /// How many bytes were given up and are not gone yet.
    pub(crate) fn given_up(&self) -> u64 {
        self.gone.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|g| g.bytes).sum()
    }

    /// The engine is about to make a texture the card writes. If much was given up and waits for its frames to pass, that goes first: when a setting
    /// wants other pictures it gives up 2 GB and makes as much in one frame, more than a card has beside the rest; and whoever goes through such a
    /// setting's values in a menu would have one set more with each of them, until there is no memory at all.
    ///
    /// The engine puts the new ones into the memory of the old, so at this moment nobody uses them any more, neither the card nor who records for it.
    /// (Later, when lists are begun again, there is no such moment: they may look at places that still show an old one.)
    pub(crate) fn make_room(&self) {
        let much = || self.waiting.load(Relaxed) >= self.enough.load(Relaxed);
        if !much() {
            return;
        }
        let Some(room) = self.room.get() else { return };
        let mut in_vain = self.in_vain.lock().unwrap_or_else(|e| e.into_inner());
        let frame = Some(self.frame.load(Relaxed));
        // (Another thread may have made room meanwhile, or waited in vain.)
        if !much() || *in_vain == frame {
            return;
        }
        let these: HashSet<u32> = self.gone.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|g| g.tex.id).collect();
        let began = Instant::now();
        let still = room(&these);
        let after = began.elapsed().as_secs_f32() * 1e3;
        if let Err([unsent, sent]) = still {
            *in_vain = frame;
            tracing::warn!(
                "PC renderer: pictures anew: {} given up wait for their frames: {unsent} lists were not sent, the card had {sent}, after {after:.1} ms",
                these.len()
            );
            return;
        }
        let (mut went, mut held) = (Vec::new(), 0);
        {
            let mut gone = self.gone.lock().unwrap_or_else(|e| e.into_inner());
            for mut g in std::mem::take(&mut *gone) {
                // Who still has one may begin a list with it: that waits as before. (Nobody comes to have one any more.)
                if these.contains(&g.tex.id) && !g.held {
                    self.waiting.fetch_sub(g.bytes, Relaxed);
                    g.held = Arc::strong_count(&g.tex) > 1;
                    held += if g.held { g.bytes } else { 0 };
                }
                if these.contains(&g.tex.id) && Arc::strong_count(&g.tex) == 1 { went.push((g.bytes, g.tex)) } else { gone.push_back(g) }
            }
        }
        let (count, bytes) = (went.len(), went.iter().map(|(b, _)| *b).sum::<u64>());
        // (Released outside the lock.)
        drop(went);
        tracing::info!(
            "PC renderer: pictures anew: {count} given up went before others are made, {} MiB (and {} are held), after {after:.1} + {:.1} ms",
            bytes >> 20,
            held >> 20,
            began.elapsed().as_secs_f32() * 1e3 - after
        );
    }

    /// The texture of an object, if it has one.
    #[inline]
    pub(crate) fn get(&self, object: usize) -> Option<Arc<Tex>> {
        self.by_object.read().unwrap_or_else(|e| e.into_inner()).get(&object).cloned()
    }

    /// A texture in memory at `address` is ours because something is copied into it.
    pub(crate) fn copied(&self, address: u64, object: usize) {
        if address != 0 {
            self.copied.write().unwrap_or_else(|e| e.into_inner()).insert(address, object);
        }
    }
    /// Its object, for a view that names it by the address.
    pub(crate) fn copied_at(&self, address: u64) -> Option<usize> {
        let object = *self.copied.read().unwrap_or_else(|e| e.into_inner()).get(&address)?;
        self.get(object).map(|_| object)
    }

    /// A frame ended: what was released [`FRAMES`] ago is used by no list.
    pub(crate) fn frame(&self) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        let mut done = Vec::new();
        {
            let mut gone = self.gone.lock().unwrap_or_else(|e| e.into_inner());
            while gone.front().is_some_and(|g| g.frame + FRAMES <= now) {
                done.extend(gone.pop_front());
            }
        }
        self.waiting.fetch_sub(done.iter().filter(|g| !g.held).map(|g| g.bytes).sum(), Relaxed);
        self.tell_of_many(done.iter().map(|g| g.bytes).sum());
        // (Freed outside the lock.)
        drop(done);
        self.shared.frame();
        self.mark_stale();
    }

    /// Demotes provably stale committed render/depth targets to `D3D12_RESIDENCY_PRIORITY_MINIMUM`
    /// without calling `Evict()` or replacing handles, and never touches `SharedPool` allocations.
    fn mark_stale(&self) {
        let Some(now) = super::stale::frame() else { return };
        let committed: Vec<Arc<Tex>> = self
            .by_object
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|t| t.bytes != 0 && t.share.is_none() && !t.pooled)
            .cloned()
            .collect();
        if committed.is_empty() {
            return;
        }
        let lies: Vec<super::stale::Lies> = committed
            .iter()
            .map(|t| super::stale::Lies {
                at: t.place,
                bytes: t.bytes,
                size: [u64::from(t.title.width), u64::from(t.title.height)],
                last: t.used.last(),
            })
            .collect();
        let over = super::stale::over_with(&lies, now);
        let newly_stale: Vec<&Arc<Tex>> = committed
            .iter()
            .zip(&over)
            .filter(|(t, is_over)| **is_over && t.used.goes_first())
            .map(|(t, _)| t)
            .collect();
        if newly_stale.is_empty() {
            return;
        }
        let resources: Vec<&ID3D12Resource> = newly_stale.iter().flat_map(|t| t.committed_resources()).collect();
        super::stale::count(&resources, true);
        // If another thread touched one while priority was being lowered, restore HIGH immediately.
        for t in &newly_stale {
            if now.saturating_sub(t.used.last()) < super::stale::OLD_PICTURE && t.used.is_least() && t.used.again() {
                super::stale::count(&t.committed_resources(), false);
            }
        }
        let bytes: u64 = newly_stale.iter().map(|t| t.total_bytes()).sum();
        tracing::info!(
            "PC renderer: stale committed targets demoted to MINIMUM residency priority: {} targets ({} MiB)",
            newly_stale.len(),
            bytes >> 20,
        );
    }

    /// The log hears of a frame in which the game made its pictures anew (after some of its settings changed): both the old and the new ones take
    /// memory of the card for a while.
    fn tell_of_many(&self, freed: u64) {
        let c = &self.counts;
        let [made, given_up] = [&c.bytes, &c.given_up].map(|n| n.load(Relaxed));
        let [made, given_up] = [made - c.before[0].swap(made, Relaxed), given_up - c.before[1].swap(given_up, Relaxed)].map(|n| n >> 20);
        let freed = freed >> 20;
        if made.max(given_up).max(freed) >= MANY {
            let memory = super::card::memory().map(super::card::memory_line).unwrap_or_default();
            tracing::info!("PC renderer: pictures anew in frame {}: {made} MiB made, {given_up} given up, {freed} freed; {memory}", self.frame.load(Relaxed));
        }
    }

    /// Every texture there is, for the debug view.
    pub(crate) fn all(&self) -> Vec<(usize, Arc<Tex>)> {
        self.by_object.read().unwrap_or_else(|e| e.into_inner()).iter().map(|(&o, t)| (o, t.clone())).collect()
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let (there, bytes) = self.by_object.read().unwrap_or_else(|e| e.into_inner()).values().fold((0, 0), |(n, all), t| (n + 1, all + t.total_bytes()));
        let twins = c.twins.load(Relaxed) + self.twin_stats[0].load(Relaxed);
        let asked_bytes = c.bytes.load(Relaxed) + self.twin_stats[1].load(Relaxed);
        let mut out = format!(
            "textures: {there} there with {} MiB; {} made ({} at a used address, {} released, {} failed, {} depth ones with another for shaders to write, {} in place of a file's), {} MiB asked for in all; {} the title's processor \
             reads, for which {} copies carried {} MiB",
            bytes >> 20,
            c.made.load(Relaxed),
            c.again.load(Relaxed),
            c.released.load(Relaxed),
            c.failed.load(Relaxed),
            twins,
            c.taken_over.load(Relaxed),
            asked_bytes >> 20,
            c.in_place.load(Relaxed),
            c.rows.load(Relaxed),
            c.row_bytes.load(Relaxed) >> 20
        );
        if let Some(pool) = super::poolheap::summary() {
            out.push_str("; ");
            out.push_str(&pool);
        }
        out.push_str(&self.of_the_pool());
        out
    }

    /// Summarizes engine render-target pool utilization and render-graph shared heap residency (`LARP_POOL_SHARE`).
    fn of_the_pool(&self) -> String {
        let pools = crate::engine::pool::all();
        let all = self.by_object.read().unwrap_or_else(|e| e.into_inner());
        let mut there = 0u64;
        let mut out = String::new();
        for pool in &pools {
            let ours = all.values().filter(|t| t.place != 0 && pool.at(t.place).is_some_and(|it| it.object == t.object));
            let (n, virt, twins) = ours.fold((0usize, 0u64, 0u64), |(n, v, tw), t| {
                let base_v = if t.bytes != 0 { t.bytes } else { t.share.as_ref().map_or(0, Held::virtual_bytes) };
                (n + 1, v + base_v, tw + t.total_bytes().saturating_sub(t.bytes))
            });
            there += virt;
            out.push_str(&format!(
                "; {n} of the {} in the engine's pool, whose pages are {} MiB, take {} MiB, and {} for shaders to write",
                pool.all.len(),
                pool.pages >> 4,
                virt >> 20,
                twins >> 20
            ));
        }
        self.shared.hardly(there);
        out.push_str(&self.shared.line());
        out
    }
}

/// A view description from its words.
pub(crate) fn as_desc<T, const N: usize>(words: &[u32; N]) -> T {
    assert!(size_of::<T>() <= size_of::<[u32; N]>());
    // SAFETY: the D3D12 view descriptions are plain words in this order (`decode`'s test holds the layout to it).
    unsafe { words.as_ptr().cast::<T>().read_unaligned() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    thread_local! {
        /// What another thread does while a texture is made and not known yet ([`Textures::of`]).
        pub(super) static MEANWHILE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    fn words(dimension: u32, width: u32, height: u32, depth: u32, mips: u32, format: u32, samples: u32, flags: u32) -> [u32; 14] {
        [dimension, 0, 0, 0, width, 0, height, depth | mips << 16, format, samples, 0, 0, flags, 0]
    }

    #[test]
    fn a_description_reads_as_the_api_lays_it_out() {
        let d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            Alignment: 65536,
            Width: 64,
            Height: 32,
            DepthOrArraySize: 16,
            MipLevels: 3,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        // SAFETY: 56 bytes of plain data.
        let w: [u32; 14] = unsafe { std::mem::transmute(d) };
        let s = Shape::of(&w);
        assert_eq!((s.dimension, s.width, s.height, s.depth, s.mips, s.format, s.samples, s.flags), (4, 64, 32, 16, 3, 10, 1, 4));
        assert!(s.volume() && s.slices() == 1 && s.drawn());
    }

    /// While one thread makes a texture others find theirs, and the same one if they want it: the first in stays.
    #[test]
    fn nobody_waits_while_a_texture_is_made() {
        let Some(gpu) = Gpu::get() else { return };
        let all = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let born = Arc::new(Mutex::new(Vec::new()));
        let told = born.clone();
        all.on_birth(Box::new(move |object| told.lock().unwrap().push(object)));
        let shape = words(3, 64, 64, 1, 1, 10, 1, TARGET);
        let other = all.of(0x1000, &shape).unwrap();
        // (A lock held here would stop this thread for good.)
        let (find, seen) = (all.clone(), Arc::new(Mutex::new(None)));
        let first = seen.clone();
        MEANWHILE.set(Some(Box::new(move || {
            assert_eq!(find.get(0x1000).map(|t| t.id), Some(other.id));
            assert!(find.get(0x2000).is_none());
            *first.lock().unwrap() = find.of(0x2000, &shape);
        })));
        let mine = all.of(0x2000, &shape).unwrap();
        let first = seen.lock().unwrap().take().expect("made meanwhile");
        assert!(Arc::ptr_eq(&mine, &first) && Arc::ptr_eq(&mine, &all.get(0x2000).unwrap()));
        assert_eq!(*born.lock().unwrap(), [0x1000, 0x2000]);
        let c = &all.counts;
        assert_eq!([&c.made, &c.again, &c.released].map(|n| n.load(Relaxed)), [2, 0, 0]);
        // One of another shape is put in its place, and the one before goes with the frames.
        let next = all.of(0x2000, &words(3, 128, 64, 1, 1, 10, 1, TARGET)).unwrap();
        assert!(next.id != first.id && all.given_up() == first.bytes);
        assert_eq!([&c.made, &c.again].map(|n| n.load(Relaxed)), [3, 1]);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// Every kind of texture the game draws into, made on the card, with views of every kind made of it: the debug layer has no word
    /// against any (`HUSTLER_D3D_DEBUG=1`), and formats turn out as the views need them.
    #[test]
    fn textures_and_their_views_are_what_the_card_takes() {
        let Some(gpu) = Gpu::get() else { return };
        let all = Textures::new(&gpu.device).expect("textures");
        // SAFETY: heaps of our own; views of live textures.
        unsafe {
            let heap = |ty| -> D3D12_CPU_DESCRIPTOR_HANDLE {
                let h: ID3D12DescriptorHeap =
                    gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: ty, NumDescriptors: 1, ..Default::default() }).expect("heap");
                let at = h.GetCPUDescriptorHandleForHeapStart();
                std::mem::forget(h);
                at
            };
            let (views, targets, depths) = (heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV), heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV), heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV));
            let cases = [
                (words(3, 256, 256, 1, 1, 10, 1, TARGET | UNORDERED), "a half-float target shaders write"),
                (words(3, 256, 256, 1, 9, 29, 1, TARGET | UNORDERED), "an sRGB target shaders write"),
                (words(3, 256, 256, 1, 1, 91, 1, TARGET), "a BGRA sRGB target"),
                (words(3, 256, 256, 4, 1, 40, 1, DEPTH), "a depth array"),
                (words(3, 256, 256, 1, 1, 20, 1, DEPTH | UNORDERED), "depth with a stencil plane the title says shaders write"),
                (words(3, 256, 256, 1, 1, 55, 1, DEPTH), "16-bit depth"),
                (words(3, 128, 128, 6, 1, 53, 1, DEPTH | UNORDERED), "16-bit depth shaders write"),
                (words(3, 128, 128, 1, 1, 40, 1, DEPTH | UNORDERED), "32-bit depth shaders write"),
                (words(3, 256, 128, 1, 1, 118, 1, DEPTH | UNORDERED), "16-bit depth with stencil shaders write"),
                (words(3, 256, 256, 1, 1, 42, 1, UNORDERED), "whole numbers read as shared exponents"),
                (words(3, 256, 256, 1, 1, 67, 1, TARGET), "shared exponents rendered to"),
                (words(4, 64, 64, 64, 4, 10, 1, UNORDERED), "a volume"),
                (words(3, 256, 256, 6, 3, 26, 1, TARGET | UNORDERED), "a cube"),
                (words(3, 256, 256, 1, 1, 27, 1, TARGET | UNORDERED), "a typeless one"),
                (words(2, 256, 1, 1, 1, 41, 1, UNORDERED), "one dimension"),
                (words(3, 256, 256, 1, 1, 61, 1, TARGET | UNORDERED), "one channel of eight bits"),
                (words(3, 256, 256, 1, 1, 24, 1, TARGET | UNORDERED), "ten bits a channel"),
                (words(3, 256, 256, 1, 1, 10, 4, TARGET), "four samples"),
            ];
            for (n, (w, name)) in cases.iter().enumerate() {
                let t = all.of(0x1000 + n, w).unwrap_or_else(|| panic!("{name}: not made: {:?} {:?}", all.failed.lock().unwrap(), gpu.complaints()));
                assert!(Arc::ptr_eq(&t, &all.of(0x1000 + n, w).unwrap()), "{name}: made twice");
                // A view of everything needs a format where the texture has none itself.
                let typed = |w: &mut Option<[u32; 10]>, unordered: bool| {
                    if typeless(t.format) && !t.depth() {
                        let mut all = t.whole(unordered);
                        all[0] = 28;
                        *w = Some(all);
                    }
                };
                let mut asked = None;
                typed(&mut asked, false);
                let (d, _) = t.view(asked.as_ref(), false).unwrap_or_else(|| panic!("{name}: no shader view"));
                gpu.device.CreateShaderResourceView(&t.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&d)), views);
                for cast in t.casts.iter().copied() {
                    let mut asked = t.whole(false);
                    asked[0] = cast;
                    let (d, _) = t.view(Some(&asked), false).unwrap_or_else(|| panic!("{name}: no view as {cast}"));
                    gpu.device.CreateShaderResourceView(&t.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&d)), views);
                }
                if t.written() {
                    let mut asked = None;
                    typed(&mut asked, true);
                    let (d, _) = t.view(asked.as_ref(), true).unwrap_or_else(|| panic!("{name}: no unordered view"));
                    gpu.device.CreateUnorderedAccessView(t.viewed(true, 0), None, Some(&as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&d)), views);
                } else {
                    assert!(t.view(None, true).is_none(), "{name}");
                }
                if t.flags & TARGET != 0 {
                    let mut asked = None;
                    if t.format == 27 {
                        asked = Some([28, 4, 0, 0, 0, 0]);
                    }
                    let (d, _) = t.target_view(asked.as_ref(), false).unwrap_or_else(|| panic!("{name}: no target view"));
                    gpu.device.CreateRenderTargetView(&t.resource, Some(&as_desc::<D3D12_RENDER_TARGET_VIEW_DESC, 6>(&d)), targets);
                }
                if t.flags & DEPTH != 0 {
                    let (d, _) = t.target_view(None, true).unwrap_or_else(|| panic!("{name}: no depth view"));
                    gpu.device.CreateDepthStencilView(&t.resource, Some(&as_desc::<D3D12_DEPTH_STENCIL_VIEW_DESC, 6>(&d)), depths);
                }
                let said = gpu.complaints();
                assert!(said.is_empty(), "{name}: {:?} casts {:?}: {}", t.format, t.casts, said.join(" | "));
            }
            // The stencil plane, named by its format alone.
            let t = all.of(0x1004, &cases[4].0).unwrap();
            let mut stencil = t.whole(false);
            stencil[0] = 22;
            let (d, part) = t.view(Some(&stencil), false).expect("the stencil plane");
            assert_eq!((d[0], d[6], part.plane, t.planes), (22, 1, 1, 2));
            gpu.device.CreateShaderResourceView(&t.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&d)), views);
            // The engine's 16-bit depth with stencil: compute programs write its halves as 16-bit numbers and as bytes, others read the
            // stencil as bytes, in red.
            let (n, _) = cases.iter().enumerate().find(|(_, c)| c.0[8] == 118).expect("a case");
            let t = all.of(0x1000 + n, &cases[n].0).unwrap();
            for (asked, plane, is, dimension) in [(56, 0, 41, 4), (62, 1, 62, 4), (62, 0, 62, 4), (62, 1, 62, 5)] {
                let asked = if dimension == 4 { [asked, 4, 0, plane, 0, 0, 0, 0, 0, 0] } else { [asked, 5, 0, 0, 1, plane, 0, 0, 0, 0] };
                let (d, part) = t.view(Some(&asked), true).expect("a half shaders write");
                assert_eq!((d[0], part.plane, d[if dimension == 4 { 3 } else { 5 }]), (is, u32::from(is == 62), 0));
                let of = t.viewed(true, part.plane);
                gpu.device.CreateUnorderedAccessView(of, None, Some(&as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&d)), views);
            }
            let mut asked = t.whole(false);
            (asked[0], asked[6]) = (62, 1);
            let (d, part) = t.view(Some(&asked), false).expect("the stencil as bytes");
            assert_eq!((d[0], d[2] & 0xfff, d[6], part.plane), (22, 0o5441, 1, 1));
            gpu.device.CreateShaderResourceView(&t.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&d)), views);
            let said = gpu.complaints();
            assert!(said.is_empty(), "{}", said.join(" | "));
            gpu.device.GetDeviceRemovedReason().expect("every view was one the card takes");
        }
        // An address used again with another shape is another texture; a released one goes.
        let first = all.of(0x1000, &cases_first()).unwrap();
        let other = all.of(0x1000, &words(3, 128, 128, 1, 1, 10, 1, TARGET)).unwrap();
        assert_ne!(first.id, other.id);
        // (Word of the first one that comes late does not take the second away.)
        all.released(0x1000, first.id);
        assert_eq!(all.get(0x1000).map(|t| t.id), Some(other.id));
        all.released(0x1000, other.id);
        assert!(all.get(0x1000).is_none());
        assert_eq!((all.counts.again.load(Relaxed), all.counts.released.load(Relaxed), all.counts.failed.load(Relaxed)), (1, 1, 0));
        println!("{}", all.line());
    }

    fn cases_first() -> [u32; 14] {
        words(3, 256, 256, 1, 1, 10, 1, TARGET | UNORDERED)
    }

    #[test]
    fn lazy_depth_twins_stay_unallocated_until_uav_use() {
        let Some(gpu) = Gpu::get() else { return };
        let all = Textures::new(&gpu.device).expect("textures");
        let t = all.of(0x2000, &words(3, 256, 256, 1, 1, 19, 1, DEPTH | UNORDERED)).expect("depth+uav");
        assert!(t.wants_twins() && t.written());
        assert!(t.twin_plane_if_ready(0).is_none() && t.twin_plane_if_ready(1).is_none());
        assert_eq!(all.twin_stats[0].load(Relaxed), 0);
        let base_bytes = t.total_bytes();
        // SRV view does NOT materialize twins.
        let srv = t.viewed(false, 0);
        assert_eq!(windows::core::Interface::as_raw(srv), windows::core::Interface::as_raw(&t.resource));
        assert!(t.twin_plane_if_ready(0).is_none() && t.twin_plane_if_ready(1).is_none());
        // Stencil-only UAV (plane 1) materializes ONLY plane 1, leaving plane 0 unallocated (`-80%` twin VRAM).
        let uav1 = t.viewed(true, 1);
        assert_ne!(windows::core::Interface::as_raw(uav1), windows::core::Interface::as_raw(&t.resource));
        assert!(t.twin_plane_if_ready(0).is_none() && t.twin_plane_if_ready(1).is_some());
        assert_eq!(all.twin_stats[0].load(Relaxed), 1);
        let after_stencil = t.total_bytes();
        assert!(after_stencil > base_bytes);
        // Plane-0 UAV then materializes plane 0 cleanly without double-counting `twin_stats[0]`.
        let uav0 = t.viewed(true, 0);
        assert_ne!(windows::core::Interface::as_raw(uav0), windows::core::Interface::as_raw(&t.resource));
        assert!(t.twin_plane_if_ready(0).is_some() && t.twin_plane_if_ready(1).is_some());
        assert_eq!(all.twin_stats[0].load(Relaxed), 1);
        assert!(t.total_bytes() > after_stencil);
        // Retiring snapshots total_bytes cleanly.
        let total = t.total_bytes();
        all.let_go(0x2000, 0);
        assert_eq!(all.waiting.load(Relaxed), total);
        for _ in 0..FRAMES {
            all.frame();
        }
        assert_eq!(all.waiting.load(Relaxed), 0);
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn ui_half_allocates_1080p_and_fits_4k_title_shape() {
        let Some(gpu) = Gpu::get() else { return };
        let all = Textures::new(&gpu.device).expect("textures");
        let w4k = words(3, 3840, 2160, 1, 1, 28, 1, TARGET | UNORDERED);
        let full = all.make_sized(Shape::of(&w4k), false).expect("full 4K");
        let half = all.make_sized(Shape::of(&w4k), true).expect("half 1080p");
        assert!(!full.halved && half.halved);
        assert_eq!(half.actual_size(), super::super::ui_half::HALF);
        assert!(half.fits(&Shape::of(&w4k)), "halved texture must still match 4K title shape");
        // SAFETY: plain GetDesc on live D3D12 resource.
        let desc = unsafe { half.resource.GetDesc() };
        assert_eq!((desc.Width, desc.Height), super::super::ui_half::HALF);
        assert!(half.bytes * 3 < full.bytes, "1080p copy should be ~1/4 the VRAM of 4K (got {} vs {})", half.bytes, full.bytes);
        assert!(gpu.complaints().is_empty());
    }
}
