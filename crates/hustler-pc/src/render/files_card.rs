// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The card's side of the files' textures (`docs/PC_RENDER.md`, "The files' textures"): memory for them, the textures ([`Tex`]), room in which the
//! processor lays their rows out ([`Card::lay`]), and the queue that copies those ([`Worker`]).
//!
//! Nobody writes to such a texture once it can be seen. So it lies in the layout COMMON for good: the copying queue writes it there and every
//! program reads it there, without a barrier. Its memory is a stretch of a heap, in steps of 4 KiB for small textures and of 64 KiB for all
//! others. A stretch is looked for from the first heap on, so that the last ones run empty and can go. When much of the heaps is free and none is
//! empty, the textures of the emptiest move into the others ([`Card::choose`]): a texture is the same one wherever it lies ([`Tex`], [`Made`]).
//!
//! To make a texture takes the driver a twentieth of a millisecond, and play makes up to a thousand in a second: whenever levels come or go, and at
//! every change of the pictures the title draws in memory of its own. So one that nobody has any more stays for a while where it is, and serves as the
//! next one that would be made by the same description ([`Spares`]).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use larp_formats::texture::Layout;
use windows::Win32::Foundation::{E_OUTOFMEMORY, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory4};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
use windows::core::Interface;

use super::decode::{self, family, members, pc_format, typeless};
use super::files_heat::{self as heat, Wanted};
use super::files_tiles::{self as tiles, Key, Read, Rows};
use super::limit;
use super::slow::{self, On};
use super::space::buffer_desc;
use crate::d3d::err;

/// Steps in which memory is dealt out: to textures whose finest level is small, and to all others.
const STEP: [u64; 2] = [4 << 10, 64 << 10];
/// Bytes of a heap for either. (A larger texture gets one of its own size.)
/// On tight (`<= 6,800 MiB`) cards, keep the exact 2-pool design (`[4, 16] MiB`) to cut heap slack without 4-pool fragmentation.
const HEAP: [u64; 2] = [4 << 20, 32 << 20];
const HEAP_TIGHT: [u64; 2] = [4 << 20, 16 << 20];

fn heap_bytes(kind: usize) -> u64 {
    if super::card::is_tight() { HEAP_TIGHT[kind] } else { HEAP[kind] }
}

fn short_bytes() -> u64 {
    if super::card::is_tight() { 224 << 20 } else { SHORT }
}

/// Compaction policy `(min_free_bytes, max_closing_heaps, max_used_quarters)` for `choose()`.
/// On tight 6 GB GPUs during non-OOM (`!full`) gameplay, require >= 2 heaps free and only compact
/// heaps <= 50% full (<= 1:1 copy-to-reclaim) one at a time; on actual OOM (`full`), allow <= 75% and 2 heaps.
fn compact_policy(tight: bool, short: bool, full: bool, heap_size: u64, all: u64) -> (u64, usize, u64) {
    if tight {
        let min_free = (2 * heap_size).max(all / if short { 14 } else { 10 });
        let max_closing = if full { 2 } else { 1 };
        let max_used_quarters = if full { 3 } else { 2 };
        (min_free, max_closing, max_used_quarters)
    } else {
        let min_free = (2 * heap_size).max(all / if short { 16 } else { 8 });
        let max_closing = if short { 3 } else { 1 };
        (min_free, max_closing, 3)
    }
}

/// Smaller idle spare-texture pool on 4 GB (`< 5 GiB`) cards (`+24 MiB` local VRAM headroom; 0% effect on 6 GB+).
const SPARE_4GB: u64 = 24 << 20;

fn spare_bytes_for(is_4gb: bool, is_tight: bool) -> u64 {
    if is_4gb {
        SPARE_4GB
    } else if is_tight {
        48 << 20
    } else {
        SPARE
    }
}

fn spare_bytes() -> u64 {
    spare_bytes_for(super::card::is_4gb(), super::card::is_tight())
}
/// A heap with nothing in it stays so long.
const KEPT: Duration = Duration::from_secs(5);
/// Textures that move at a time, and their bytes; the same when the card is short of memory.
const MOVES: [(usize, u64); 2] = [(48, 8 << 20), (256, 48 << 20)];
/// Moderated short-memory compaction batch for tight (`<= 6,800 MiB`) GPUs: prevents 18 GB churn & `making textures` stalls.
const MOVES_SHORT_TIGHT: (usize, u64) = (96, 16 << 20);
/// Faster over-budget drain batch on 4 GB (`< 5 GiB`) GPUs while `left < 0` so local heaps clear WDDM paging 2x faster.
const MOVES_OVER_4GB: (usize, u64) = (192, 32 << 20);
/// Minimum spares retained during soft `short` pressure on tight GPUs (only dropped to 0 on actual allocation failure `is_full()`).
const SPARE_FLOOR_TIGHT: u64 = 16 << 20;
/// A heap that is not empty after so long is used again, and left alone for a while.
const STUBBORN: Duration = Duration::from_secs(3);
const REST: Duration = Duration::from_secs(20);
/// Windows moved so much out of the card, and there is so much room for so long: file textures move into new heaps ([`Card::fetch_back`]).
const OUTSIDE: u64 = 192 << 20;
const ROOM: u64 = 384 << 20;
const STEADY: Duration = Duration::from_secs(10);
/// Textures beside the card come back when there is room for them and so much more.
const COMFORT: i64 = 512 << 20;
const COMFORT_TIGHT: i64 = 128 << 20;
/// The card is short of memory when Windows lets us have less than so much more.
const SHORT: u64 = 768 << 20;
/// Textures nobody has any more stay for the next ones of their kind: so many bytes of them, for so long. (None while the card is short.)
const SPARE: u64 = 192 << 20;
const SPARE_FOR: Duration = Duration::from_secs(5);
/// Rows are laid out in buffers of so many bytes, of which there are so many while the card is busy with some.
const CHUNK: u64 = 16 << 20;
const CHUNKS: usize = 16;
/// Buffers for rows that nobody has used for a while go, but for these.
const CHUNKS_KEPT: usize = 2;
/// Bytes of rows the card gets in one go.
const AT_ONCE: u64 = 64 << 20;
/// Maximum brand-new streamed textures picked per list when in-world pacing is active.
const UPLOADS_PER_LIST: usize = 64;
/// Opt-in default milliseconds for `LARP_PC_FILE_NEW_MS=on` (disabled by default: 4 ms/frame pacing at 30 Base FPS
/// caused up to 602 queued texture changes / 1.3 s road-texture pop-in during fast driving).
const NEW_A_FRAME_MS: u64 = 4;
/// When no frame advances for this long, the pacing window resets.
const FRAME_MOST: Duration = Duration::from_millis(250);
/// Bounds for the pressure-time compaction placement preview (`4d0edcad`).
const PLAN_HEAPS: usize = 1024;
const PLAN_HOLES: usize = 1024;
const PLAN_PLACES: usize = 128;
const PLAN_SOURCES: usize = 4;
/// Where the card wants a level's rows to begin.
const PLACEMENT: u64 = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as u64;
const PITCH: u32 = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;
/// A texture the card has no room for waits so long for some, and so many bytes of rows wait so at the most.
const PATIENCE: Duration = Duration::from_secs(10);
const WAITING: u64 = 128 << 20;
/// How long the worker sleeps when there is nothing to do, and how often it tidies up.
const NAP: Duration = Duration::from_millis(100);
const TIDY: Duration = Duration::from_millis(250);
/// Heat-based beside<->local exchange cadence, per-texture cooldown, and per-pass cap (`files_heat.rs`).
const WEIGHED: Duration = Duration::from_secs(1);
const SWAPPED: Duration = Duration::from_secs(5);
const SWAPS: usize = 64;
const NO_PLACE: &str = "no free place for heat exchange";

fn files_heat_enabled() -> bool {
    let off = |name: &str| {
        std::env::var(name)
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .is_some_and(|v| matches!(v.as_str(), "0" | "off" | "false" | "no"))
    };
    !off("LARP_FILES_HEAT") && !off("CLANCY_NATIVE_FILES_HEAT")
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Parses `LARP_PC_FILE_NEW_MS`: opt-in (`None` when unset/empty/`0`/`off`), `on`/`true`/`yes` uses [`NEW_A_FRAME_MS`],
/// or a positive number of milliseconds (`0.1..=100.0`).
fn parse_new_budget(value: Option<&str>) -> Option<Duration> {
    let raw = value?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || matches!(trimmed.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no") {
        return None;
    }
    if matches!(trimmed.to_ascii_lowercase().as_str(), "on" | "true" | "yes") {
        return Some(Duration::from_millis(NEW_A_FRAME_MS));
    }
    match trimmed.parse::<f64>() {
        Ok(0.0) => None,
        Ok(ms) if ms.is_finite() && ms > 0.0 => Some(Duration::from_secs_f64(ms.clamp(0.1, 100.0) / 1000.0)),
        _ => {
            tracing::warn!("PC renderer: LARP_PC_FILE_NEW_MS={raw:?} is invalid; keeping pacing disabled");
            None
        }
    }
}

/// What nobody has of a heap, in stretches that do not touch.
#[derive(Clone, Default)]
struct Stretches {
    free: BTreeMap<u64, u64>,
    longest: u64,
}

impl Stretches {
    fn of(bytes: u64) -> Stretches {
        Stretches { free: BTreeMap::from([(0, bytes)]), longest: bytes }
    }

    /// The shortest one that is long enough, or its beginning.
    fn take(&mut self, bytes: u64) -> Option<u64> {
        if self.longest < bytes {
            return None;
        }
        let (&at, &len) = self.free.iter().filter(|(_, len)| **len >= bytes).min_by_key(|(at, len)| (**len, **at))?;
        self.free.remove(&at);
        if len > bytes {
            self.free.insert(at + bytes, len - bytes);
        }
        if len == self.longest {
            self.longest = self.free.values().copied().max().unwrap_or(0);
        }
        Some(at)
    }

    fn give(&mut self, at: u64, bytes: u64) {
        let (mut at, mut len) = (at, bytes);
        if let Some((&before, &its)) = self.free.range(..at).next_back()
            && before + its == at
        {
            self.free.remove(&before);
            (at, len) = (before, its + len);
        }
        if let Some(its) = self.free.remove(&(at + len)) {
            len += its;
        }
        self.free.insert(at, len);
        self.longest = self.longest.max(len);
    }
}

/// What a texture is made by. One object is as good as another made by the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Like {
    dimension: i32,
    width: u64,
    height: u32,
    depth: u16,
    levels: u16,
    format: i32,
    /// Whether it may lie in the steps for small ones.
    small: bool,
}

/// Textures nobody has any more, with their memory, by what they were made by. (Each has a number: they go up in the order they came.)
struct Spares {
    all: HashMap<Like, VecDeque<(u64, ID3D12Resource)>>,
    came: BTreeMap<u64, (Like, Place, Instant)>,
    next: u64,
    bytes: u64,
    most: u64,
}

impl Spares {
    fn put(&mut self, like: Like, resource: ID3D12Resource, place: Place) {
        self.next += 1;
        self.bytes += place.bytes;
        self.came.insert(self.next, (like, place, Instant::now()));
        self.all.entry(like).or_default().push_back((self.next, resource));
    }

    fn remove(&mut self, number: u64) -> Option<(ID3D12Resource, Place)> {
        let (like, place, _) = self.came.remove(&number)?;
        self.bytes -= place.bytes;
        let its = self.all.get_mut(&like)?;
        let at = its.iter().position(|(n, _)| *n == number)?;
        let (_, resource) = its.remove(at)?;
        if its.is_empty() {
            self.all.remove(&like);
        }
        Some((resource, place))
    }

    /// The last that came of a kind, if its place is `good`.
    fn take(&mut self, like: &Like, good: impl FnOnce(&Place) -> bool) -> Option<(ID3D12Resource, Place)> {
        let number = self.all.get(like)?.back()?.0;
        good(&self.came.get(&number)?.1).then(|| self.remove(number)).flatten()
    }

    /// The oldest, if there are more than there may be.
    fn too_many(&mut self) -> Option<(ID3D12Resource, Place)> {
        let number = *self.came.first_key_value().filter(|_| self.bytes > self.most)?.0;
        self.remove(number)
    }

    /// Those that have been here for so long, and those whose place is not `good`, while keeping at least `keep_bytes` of newest good spares.
    fn over(&mut self, long: Duration, keep_bytes: u64, good: impl Fn(&Place) -> bool) -> Vec<(ID3D12Resource, Place)> {
        let mut kept = 0u64;
        let mut over = Vec::new();
        for (&n, (_, place, since)) in self.came.iter().rev() {
            if !good(place) {
                over.push(n);
            } else if since.elapsed() >= long {
                if kept < keep_bytes {
                    kept += place.bytes;
                } else {
                    over.push(n);
                }
            } else {
                kept += place.bytes;
            }
        }
        over.into_iter().filter_map(|n| self.remove(n)).collect()
    }
}

struct Heap {
    heap: ID3D12Heap,
    bytes: u64,
    used: u64,
    stretches: Stretches,
    /// What lies in it, by where it begins.
    of: BTreeMap<u64, Weak<Tex>>,
    /// Weighted GPU read heat across textures in this heap (`files_heat::reads`).
    reads: u64,
    /// Nobody has anything of it since then.
    empty: Option<Instant>,
    /// It is to become empty, since then: nothing new goes into it.
    closing: Option<Instant>,
    /// That came to nothing, then.
    rests: Option<Instant>,
    /// It is ordinary memory (`L0`), which the card reads over the bus ([`limit`]).
    beside: bool,
    born: Instant,
}

struct CompactSource {
    index: usize,
    born: Instant,
    used: u64,
    places: Option<Vec<(u64, u64)>>,
}

impl Heap {
    /// Occupied spans end where the next occupied or free span starts. Their sizes already include D3D12 alignment.
    fn places(&self) -> Vec<(u64, u64)> {
        self.of
            .keys()
            .copied()
            .map(|at| {
                let next = self.of.range((std::ops::Bound::Excluded(at), std::ops::Bound::Unbounded)).next().map(|(&n, _)| n);
                let free = self.stretches.free.range(at..).next().map(|(&n, _)| n);
                let end = next.into_iter().chain(free).min().unwrap_or(self.bytes);
                (at, end - at)
            })
            .collect()
    }
}

/// Rehearse the same first-heap, shortest-stretch placement as `Card::take` for an `OnlyFree` compaction move.
fn packs(holes: &[Option<Stretches>], source: usize, places: &[(u64, u64)]) -> bool {
    let mut holes = holes.to_vec();
    holes[source] = None;
    places.iter().all(|&(_, bytes)| holes.iter_mut().flatten().any(|h| h.take(bytes).is_some()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoveKind {
    Fragment,
    OnlyFree,
    Turn,
    ToBack,
    ToBeside,
    Recovery(Instant),
}

impl MoveKind {
    fn valid_for(self, since: Option<Instant>) -> bool {
        match self {
            MoveKind::Recovery(campaign) => since == Some(campaign),
            _ => true,
        }
    }
}

#[derive(Clone, Copy, Default)]
enum Back {
    #[default]
    No,
    Wanted(Instant),
    Moving(Instant, u64),
    Over(Instant, u64),
}

/// Whether a heap of `heap` bytes is to become empty for want of room: one on the card (`Some(false)`), or one beside it, for there is room again
/// (`Some(true)`). `left`: see [`Card::left`].
fn turns(wanted: bool, left: i64, heap: u64, comfort: i64) -> Option<bool> {
    if left == i64::MAX {
        None
    } else if left >= comfort + heap as i64 {
        Some(true)
    } else {
        (wanted && left < 0).then_some(false)
    }
}

fn finish_recovery(now: Back, campaign: Instant, at: Instant) -> Option<Back> {
    if let Back::Moving(since, outside) = now && since == campaign {
        Some(Back::Over(at, outside))
    } else {
        None
    }
}

fn live_recovery(now: Back, sample: Option<super::strayed::Sample>, at: Instant) -> Option<Instant> {
    if let Back::Moving(since, _) = now
        && sample.is_some_and(|s| s.fresh(at) && s.valid_since <= since)
    {
        Some(since)
    } else {
        None
    }
}

fn fetch_back_step(
    now: Back,
    stayed: u64,
    sample: Option<super::strayed::Sample>,
    budget: Option<(u64, u64)>,
    beside: bool,
    left: i64,
    heap: u64,
    at: Instant,
) -> Option<(Back, u64)> {
    let Some((sample, (room, used))) = sample.filter(|s| s.fresh(at)).zip(budget) else {
        return match now {
            Back::Wanted(_) | Back::Moving(_, _) => Some((Back::No, stayed)),
            _ => None,
        };
    };
    let outside = sample.bytes;
    let has_left = !beside || left >= heap as i64;
    let wanted = |stayed: u64| outside >= stayed + OUTSIDE && used + ROOM <= room && has_left;
    let abort = used + heap > room || !has_left;
    let next = match now {
        Back::No if wanted(stayed) => (Back::Wanted(at), stayed),
        Back::No => (Back::No, stayed.min(outside)),
        Back::Wanted(_) if !wanted(stayed) => (Back::No, stayed),
        Back::Wanted(since) if sample.valid_since > since => (Back::Wanted(at), stayed),
        Back::Wanted(since) if at.saturating_duration_since(since) >= STEADY => (Back::Moving(at, outside), stayed),
        Back::Moving(since, _) if sample.valid_since > since => (Back::No, stayed),
        Back::Moving(_, _) if abort => (Back::No, outside),
        Back::Over(ended, _) if at.saturating_duration_since(ended) >= STEADY => (Back::No, outside),
        _ => return None,
    };
    Some(next)
}

/// A stretch of a heap: of which kind and number, where, and how long.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    kind: usize,
    heap: usize,
    at: u64,
    bytes: u64,
}

/// Where a texture lies. Its memory goes back when the last who holds this lets go: whoever shows the resource, or has it in a list, does.
pub(super) struct Made {
    card: Arc<Card>,
    pub(super) resource: ID3D12Resource,
    place: Place,
    like: Like,
    in_passes: Arc<AtomicBool>,
}

impl Made {
    /// Marks this texture as referenced by a shared per-frame descriptor table (kept hottest on local VRAM).
    pub(crate) fn named_by_passes(&self) {
        self.in_passes.store(true, Relaxed);
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        // (Letting go of many takes a while: the worker does.)
        lock(&self.card.graves).push((self.resource.clone(), self.place, self.like));
    }
}

enum Stand {
    /// Not made yet, or there was no memory for it: it is tried again.
    New,
    There(Arc<Made>),
    /// The card has no such texture.
    Never,
}

/// A texture of the files' on the card, with the levels from one on.
pub(super) struct Tex {
    me: Weak<Tex>,
    card: Arc<Card>,
    desc: D3D12_RESOURCE_DESC1,
    casts: Vec<DXGI_FORMAT>,
    /// Bytes of its finest level.
    finest: u64,
    /// The file's level that is its first one, the first of the file's that is filled, and how many it has.
    pub(super) base: u32,
    pub(super) held: u32,
    pub(super) levels: u32,
    made: Mutex<Stand>,
    /// What fills it was given to the card. (It has its place before that. Only the [`Worker`] says so.)
    filled: AtomicBool,
    /// The books: nothing is missing in it.
    pub(super) whole: AtomicBool,
    /// Came whole with its resource (non-streamed) rather than mip-streamed by distance.
    came_whole: AtomicBool,
    /// Currently unreferenced by any active handle (only sitting in the `Store` cache).
    nobodys: AtomicBool,
    /// Referenced by a shared per-frame pass table (`views::in_passes`).
    in_passes: Arc<AtomicBool>,
    /// Last heat-exchange timestamp in ms since `Card::began` (0 = never swapped).
    swapped: AtomicU64,
    /// Handles that have shown it. (Some do not any more.)
    pub(super) by: Mutex<Vec<u64>>,
}

impl Tex {
    /// For the levels of `key` from `first` on. The card is asked for it when somebody needs it.
    pub(super) fn new(card: &Arc<Card>, key: &Key, layout: &Layout, first: u32) -> Arc<Tex> {
        let l = &layout.desc;
        let held = first.min(l.mips - 1);
        let top = |n: u32| (n >> held).max(1);
        // (Some cards want whole blocks in the first level.)
        let broken = l.block > 1 && (!top(l.width).is_multiple_of(l.block) || !top(l.height).is_multiple_of(l.block));
        let base = if broken && !card.broken_blocks { 0 } else { held };
        let format = pc_format(key[8]);
        let casts = if typeless(format) { Vec::new() } else { members(format).filter(|&m| m != format).map(|m| DXGI_FORMAT(m as i32)).collect() };
        let depth = if tiles::volume(layout) { (l.depth >> base).max(1) } else { l.depth.max(1) };
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION(key[0] as i32),
            Width: u64::from((l.width >> base).max(1)),
            Height: (l.height >> base).max(1),
            DepthOrArraySize: depth as u16,
            MipLevels: (l.mips - base) as u16,
            Format: DXGI_FORMAT(format as i32),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        };
        let finest = Rows::of(layout, base, 1).bytes();
        Arc::new_cyclic(|me| Tex {
            me: me.clone(),
            card: card.clone(),
            desc,
            casts,
            finest,
            base,
            held,
            levels: l.mips - base,
            made: Mutex::new(Stand::New),
            filled: AtomicBool::new(false),
            whole: AtomicBool::new(false),
            came_whole: AtomicBool::new(false),
            nobodys: AtomicBool::new(false),
            in_passes: Arc::default(),
            swapped: AtomicU64::new(0),
            by: Mutex::default(),
        })
    }

    /// Marks this texture as loaded whole with a resource (not mip-streamed by distance).
    pub(super) fn came_whole(&self) {
        self.came_whole.store(true, Relaxed);
    }

    /// Updates whether any active handle currently owns this texture (`true` = cached-only / coldest).
    pub(super) fn set_nobodys(&self, nobodys: bool) {
        self.nobodys.store(nobodys, Relaxed);
    }

    /// Heat rank (`0` = hottest / shared-pass or near-small, [`heat::NOBODYS`] = coldest / unused).
    fn cold(&self) -> u32 {
        if self.nobodys.load(Relaxed) {
            heat::NOBODYS
        } else if self.in_passes.load(Relaxed) {
            0
        } else {
            heat::cold(if self.came_whole.load(Relaxed) { Wanted::Whole } else { Wanted::From(self.held) }, self.finest)
        }
    }

    fn place(&self) -> Option<Place> {
        if let Stand::There(m) = &*lock(&self.made) { Some(m.place) } else { None }
    }

    /// Where it lies now; it is made if it was not. `None`: the card would not (for want of memory, or [never](Tex::is_never)).
    pub(super) fn there(&self) -> Option<Arc<Made>> {
        let mut made = lock(&self.made);
        if let Stand::New = *made {
            *made = self.make(false, None, None).map_or_else(|stand| stand, Stand::There);
        }
        if let Stand::There(m) = &*made { Some(m.clone()) } else { None }
    }

    /// Whether this texture already has a GPU resource allocated.
    fn allocated(&self) -> bool {
        matches!(*lock(&self.made), Stand::There(_))
    }

    /// The card has no such texture, however much memory it has.
    pub(super) fn is_never(&self) -> bool {
        matches!(*lock(&self.made), Stand::Never)
    }

    /// Whether the card was given what fills it.
    pub(super) fn is_filled(&self) -> bool {
        self.filled.load(Relaxed)
    }

    /// Bytes of its memory (0 while it has none).
    pub(super) fn bytes(&self) -> u64 {
        if let Stand::There(m) = &*lock(&self.made) { m.place.bytes } else { 0 }
    }

    /// One in a new place, or how it stands without. `only_free`: only reuse existing local holes (for compaction).
    fn make(&self, only_free: bool, since: Option<Instant>, to: Option<MoveKind>) -> Result<Arc<Made>, Stand> {
        let began = Instant::now();
        let made = self.placed(only_free, since, to).map_err(|(stand, why)| {
            if !only_free && why != NO_PLACE {
                self.card.failed(&format!("a texture of a file's: {why}"));
            }
            stand
        });
        let c = &self.card.counts;
        c.making.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Making, began.elapsed());
        if let Ok(m) = &made {
            c.made.fetch_add(1, Relaxed);
            c.alive.fetch_add(1, Relaxed);
            c.alive_bytes.fetch_add(m.place.bytes, Relaxed);
        }
        made.map(Arc::new)
    }

    fn like(&self) -> Like {
        let d = &self.desc;
        let (dimension, format, small) = (d.Dimension.0, d.Format.0, self.finest <= STEP[1]);
        Like { dimension, width: d.Width, height: d.Height, depth: d.DepthOrArraySize, levels: d.MipLevels, format, small }
    }

    fn placed(&self, only_free: bool, since: Option<Instant>, to: Option<MoveKind>) -> Result<Made, (Stand, String)> {
        let like = self.like();
        let cold = self.cold();
        if let Some((resource, place)) = self.card.spare(&like, (&self.me, cold), only_free, since, to) {
            self.card.counts.again.fetch_add(1, Relaxed);
            return Ok(Made { card: self.card.clone(), resource, place, like, in_passes: self.in_passes.clone() });
        }
        let device = &self.card.device;
        let ask = |alignment: u64| {
            let desc = D3D12_RESOURCE_DESC1 { Alignment: alignment, ..self.desc };
            // SAFETY: a plain query.
            (unsafe { device.GetResourceAllocationInfo2(0, 1, &desc, None) }, desc)
        };
        let small = like.small.then(|| ask(STEP[0])).filter(|(i, _)| i.Alignment == STEP[0] && i.SizeInBytes < HEAP[0]);
        let kind = usize::from(small.is_none());
        let (info, desc) = small.unwrap_or_else(|| ask(0));
        if info.SizeInBytes == u64::MAX {
            return Err((Stand::Never, format!("{:?}: no texture of a card's", self.desc)));
        }
        let (heap, place) = self.card.take(kind, info.SizeInBytes, (&self.me, cold), only_free, since, to).map_err(|why| (Stand::New, why))?;
        let mut made: Option<ID3D12Resource> = None;
        let casts = (!self.casts.is_empty()).then_some(&self.casts[..]);
        // SAFETY: a stretch of a heap of ours that nobody else has; the description and the list live for the call.
        let created = unsafe { device.CreatePlacedResource2(&heap, place.at, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, casts, &mut made) };
        match (created, made) {
            (Ok(()), Some(resource)) => Ok(Made { card: self.card.clone(), resource, place, like, in_passes: self.in_passes.clone() }),
            (created, _) => {
                self.card.give(place);
                let short = created.as_ref().is_err_and(|e| e.code() == E_OUTOFMEMORY);
                self.card.full.fetch_or(short, Relaxed);
                Err((if short { Stand::New } else { Stand::Never }, format!("{:?}: {created:?}", self.desc)))
            }
        }
    }

    /// The number the card has for a level (the file's) of a slice.
    fn part(&self, level: u32, slice: u32) -> Option<u32> {
        let own = level.checked_sub(self.base).filter(|&l| l < self.levels)?;
        let slices = if self.desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(self.desc.DepthOrArraySize) };
        (slice < slices).then_some(own + slice * self.levels)
    }

    /// A view's words (`None`: of all there is) with the levels as this texture has them. `None`: the card has no such view of it.
    pub(super) fn view(&self, words: Option<&[u32; 10]>) -> Option<[u32; 10]> {
        let (dimension, depth) = (self.desc.Dimension, u32::from(self.desc.DepthOrArraySize));
        let volume = dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        let own = self.desc.Format.0 as u32;
        let mut w = words.copied().unwrap_or_else(|| {
            let mut w = [0u32; 10];
            (w[2], w[5]) = (D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, u32::MAX);
            w[1] = match dimension {
                D3D12_RESOURCE_DIMENSION_TEXTURE1D => 2,
                D3D12_RESOURCE_DIMENSION_TEXTURE3D => 8,
                _ => 4,
            };
            if depth > 1 && !volume {
                (w[1], w[7]) = (w[1] + 1, depth);
            }
            w
        });
        // (A view with other dimensions than the texture's takes the card down.)
        let clamp = match (dimension, w[1]) {
            (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 2) | (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 8) => 6,
            (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 3) => 8,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 4) => 7,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 5) => 9,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 9) if depth >= 6 => 6,
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 10) if depth >= 6 => 8,
            _ => return None,
        };
        let asked = match pc_format(w[0]) {
            0 => own,
            f => f,
        };
        w[0] = (!typeless(asked) && family(asked) == family(own)).then_some(asked)?;
        let (first, count) = (w[4], w[5]);
        let begin = first.max(self.held).saturating_sub(self.base).min(self.levels - 1);
        if count != u32::MAX {
            w[5] = first.saturating_add(count).saturating_sub(self.base).saturating_sub(begin).clamp(1, self.levels - begin);
        }
        w[4] = begin;
        w[clamp] = (f32::from_bits(w[clamp]) - self.base as f32).max(0.0).to_bits();
        decode::part(&w, false, self.levels, depth, volume)?;
        Some(w)
    }
}

/// A buffer rows are laid out in: ordinary memory the card can read.
struct Chunk {
    resource: ID3D12Resource,
    cpu: usize,
    bytes: u64,
}

#[derive(Default)]
struct Room {
    /// (Whoever has rows in one holds it: one only this list holds is free.)
    all: Vec<Arc<Chunk>>,
    /// The one rows are laid out in just now, and how much of it is taken.
    now: Option<(Arc<Chunk>, u64)>,
    used: Option<Instant>,
}

/// Rows for some levels and slices of a texture, kept until the card has copied them.
pub(super) struct Upload {
    chunk: Arc<Chunk>,
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    bytes: u64,
}

/// A texture to be filled, for a handle that shows it when it is.
pub(super) struct Job {
    pub(super) handle: u64,
    pub(super) into: Arc<Tex>,
    pub(super) uploads: Vec<Upload>,
    /// Levels it has in common with an older one: that, and the parts (its, ours).
    pub(super) kept: Option<(Arc<Tex>, Vec<(u32, u32)>)>,
    /// When its first bytes were there.
    pub(super) since: Instant,
}

struct Event(HANDLE);
// SAFETY: an event's handle, which any thread may use.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

impl Event {
    fn new() -> Result<Event, String> {
        // SAFETY: a plain creation.
        unsafe { CreateEventW(None, false, false, None) }.map(Event).map_err(err("an event"))
    }
}

#[derive(Default)]
pub(super) struct Counts {
    /// (Of these, those that are one nobody had any more.)
    made: AtomicU64,
    again: AtomicU64,
    /// Microseconds.
    making: AtomicU64,
    failed: AtomicU32,
    alive: AtomicU64,
    alive_bytes: AtomicU64,
    lists: AtomicU64,
    uploaded: AtomicU64,
    parts: AtomicU64,
    parts_kept: AtomicU64,
    /// Times somebody had to wait for room to lay rows out in.
    waits: AtomicU64,
    read_back: AtomicU64,
    /// Textures that moved, their bytes, and heaps that were to become empty: did, did not.
    moved: AtomicU64,
    moved_bytes: AtomicU64,
    emptied: AtomicU64,
    stubborn: AtomicU64,
}

/// See the module.
pub(super) struct Card {
    device: ID3D12Device10,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    /// The fence's last value. (Held while a list is sent: the values go up in the lists' order.)
    sent: Mutex<u64>,
    /// Textures in blocks may begin with a level that ends within one.
    broken_blocks: bool,
    /// (Whoever wants both takes this before the heaps.)
    spares: Mutex<Spares>,
    heaps: Mutex<[Vec<Option<Heap>>; 2]>,
    graves: Mutex<Vec<(ID3D12Resource, Place, Like)>>,
    /// Textures that are to lie elsewhere, with why they move.
    moves: Mutex<VecDeque<(Weak<Tex>, MoveKind)>>,
    /// Heat-driven beside<->local swaps queued by [`Card::weigh`] (`files_heat.rs`).
    swaps: Mutex<VecDeque<(Weak<Tex>, MoveKind)>>,
    /// Heat-aware beside placement & exchange enabled (`LARP_FILES_HEAT=0` disables).
    by_heat: AtomicBool,
    /// True while any hot (`cold <= heat::HOT`) texture currently sits in a `beside` (`L0`) heap.
    hot_beside: AtomicBool,
    /// Bytes of hot textures currently sitting beside the card (updated by `weigh`).
    beside_hot: AtomicU64,
    /// Last `weigh()` timestamp (`None` while no beside spill is active).
    weigh_at: Mutex<Option<Instant>>,
    /// Failed `ToBack` attempts per heap kind since last `weigh()`.
    missed: [AtomicU64; 2],
    /// Monotonic start instant for swap cooldown stamps.
    began: Instant,
    /// Windows lets us have little more than we have.
    short: AtomicBool,
    /// Tracks sustained VRAM over-budget (>3s) to engage automatic L0 spill-guard.
    fullness: Mutex<limit::Fullness>,
    /// What is left until file textures spill beside the card (`limit::left_for_files`), less local heaps created since last sample.
    left: AtomicI64,
    /// Recovery state for VRAM evicted by Windows ([`super::strayed`]).
    back: Mutex<(Back, u64)>,
    /// It gave us no memory for a heap: nobody asks for another before the worker says so ([`Worker::next`]).
    full: AtomicBool,
    /// How long a texture waits for memory.
    patience: Mutex<Duration>,
    /// Per-frame creation budget for brand-new streamed textures once in-world (`LARP_PC_FILE_NEW_MS`).
    new_budget: Option<Duration>,
    /// Frame counter updated by `Files::frame()` to release brand-new pacing on the very next frame.
    frames: AtomicU64,
    /// Set when the worker deferred brand-new textures for the current frame; `Card::frame()` wakes it immediately.
    new_paused: AtomicBool,
    #[cfg(test)]
    in_world_override: Option<bool>,
    /// It has no memory at all.
    #[cfg(test)]
    none: AtomicBool,
    room: Mutex<Room>,
    /// What is to be done, and how many of the first ones somebody waits for.
    jobs: Mutex<(VecDeque<Job>, usize)>,
    /// Set when there is something to do; set when the card has come so far.
    woken: [Event; 2],
    adapter: Option<IDXGIAdapter3>,
    failures: Mutex<Vec<String>>,
    pub(super) counts: Counts,
}

impl Drop for Card {
    fn drop(&mut self) {
        let sent = *lock(&self.sent);
        if sent > 0 {
            // SAFETY: our fence; without an event the call returns when it has come so far.
            let _ = unsafe { self.fence.SetEventOnCompletion(sent, HANDLE::default()) };
        }
    }
}

impl Card {
    pub(super) fn new(device: &ID3D12Device) -> Result<Arc<Card>, String> {
        // SAFETY: plain creations and queries.
        unsafe {
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, ..Default::default() };
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&desc).map_err(err("the files' queue"))?;
            let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS8::default();
            let asked = device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS8, (&raw mut o).cast(), size_of_val(&o) as u32);
            let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)).and_then(|f| f.EnumAdapterByLuid(device.GetAdapterLuid())).ok();
            Ok(Arc::new(Card {
                queue,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("the files' fence"))?,
                sent: Mutex::new(0),
                broken_blocks: asked.is_ok() && o.UnalignedBlockTexturesSupported.as_bool(),
                spares: Mutex::new(Spares { all: HashMap::new(), came: BTreeMap::new(), next: 0, bytes: 0, most: spare_bytes() }),
                heaps: Mutex::default(),
                graves: Mutex::default(),
                moves: Mutex::default(),
                swaps: Mutex::default(),
                by_heat: AtomicBool::new(files_heat_enabled()),
                hot_beside: AtomicBool::new(false),
                beside_hot: AtomicU64::new(0),
                weigh_at: Mutex::default(),
                missed: [AtomicU64::new(0), AtomicU64::new(0)],
                began: Instant::now(),
                short: AtomicBool::new(false),
                fullness: Mutex::default(),
                left: AtomicI64::new(i64::MAX),
                back: Mutex::default(),
                full: AtomicBool::new(false),
                patience: Mutex::new(PATIENCE),
                new_budget: parse_new_budget(std::env::var("LARP_PC_FILE_NEW_MS").ok().as_deref()),
                frames: AtomicU64::new(0),
                new_paused: AtomicBool::new(false),
                #[cfg(test)]
                in_world_override: None,
                #[cfg(test)]
                none: AtomicBool::new(false),
                room: Mutex::default(),
                jobs: Mutex::default(),
                woken: [Event::new()?, Event::new()?],
                adapter,
                failures: Mutex::default(),
                counts: Counts::default(),
                device: device.cast().map_err(err("the device is no ID3D12Device10"))?,
            }))
        }
    }

    /// Counts what the card would not do, and says the first few.
    fn failed(&self, why: &str) {
        self.counts.failed.fetch_add(1, Relaxed);
        let mut all = lock(&self.failures);
        if all.len() < 12 && !all.iter().any(|w| w == why) {
            tracing::warn!(why, "PC renderer: a file's texture");
            all.push(why.to_owned());
        }
    }

    /// A texture nobody has any more that was made by the same, with its place. (Not one in a heap that is to become empty or predates recovery.)
    fn spare(&self, like: &Like, (of, cold): (&Weak<Tex>, u32), only_free: bool, since: Option<Instant>, to: Option<MoveKind>) -> Option<(ID3D12Resource, Place)> {
        let mut spares = lock(&self.spares);
        let mut heaps = lock(&self.heaps);
        let (resource, place) = spares.take(like, |p| {
            heaps[p.kind].get(p.heap).is_some_and(|h| {
                h.as_ref().is_some_and(|h| {
                    let match_side = match to {
                        Some(MoveKind::ToBack) => !h.beside,
                        Some(MoveKind::ToBeside) => h.beside,
                        _ => !only_free || !h.beside,
                    };
                    h.closing.is_none() && match_side && since.is_none_or(|s| !h.beside && h.born >= s)
                })
            })
        })?;
        let h = heaps[place.kind][place.heap].as_mut()?;
        h.of.insert(place.at, of.clone());
        h.reads = h.reads.saturating_add(heat::reads(cold, place.bytes));
        Some((resource, place))
    }

    /// A texture goes for good, the resource before its place.
    fn free(&self, (resource, place): (ID3D12Resource, Place)) {
        drop(resource);
        self.give(place);
    }

    /// A stretch of a heap of this kind for a texture, and the heap.
    /// `only_free`: pressure compaction may only use existing local holes (never allocate a new heap or spill to `L0`).
    fn take(&self, kind: usize, bytes: u64, (of, cold): (&Weak<Tex>, u32), only_free: bool, since: Option<Instant>, to: Option<MoveKind>) -> Result<(ID3D12Heap, Place), String> {
        #[cfg(test)]
        if !only_free && self.none.load(Relaxed) {
            self.full.store(true, Relaxed);
            return Err("none, for a test".into());
        }
        let bytes = bytes.max(1).next_multiple_of(STEP[kind]);
        let size = heap_bytes(kind).max(bytes);
        let left = self.left.load(Relaxed);
        let by_heat = self.by_heat.load(Relaxed);
        let away = by_heat && cold >= heat::AWAY;
        let full = !only_free && since.is_none() && limit::beside() && left < size as i64;
        let over = !only_free && since.is_none() && limit::beside() && left < 0;
        let mut heaps = lock(&self.heaps);
        let take_existing = |heaps: &mut [Option<Heap>], want_beside: bool| -> Option<(ID3D12Heap, Place)> {
            for (n, h) in heaps.iter_mut().enumerate() {
                if let Some(h) = h
                    && h.beside == want_beside
                    && h.closing.is_none()
                    && since.is_none_or(|s| h.born >= s)
                    && let Some(at) = h.stretches.take(bytes)
                {
                    h.empty = None;
                    h.used += bytes;
                    h.reads = h.reads.saturating_add(heat::reads(cold, bytes));
                    h.of.insert(at, of.clone());
                    return Some((h.heap.clone(), Place { kind, heap: n, at, bytes }));
                }
            }
            None
        };
        if to == Some(MoveKind::ToBack) {
            return take_existing(&mut heaps[kind], false).ok_or_else(|| {
                self.missed[kind].fetch_add(1, Relaxed);
                NO_PLACE.into()
            });
        }
        if to == Some(MoveKind::ToBeside) {
            if let Some(found) = take_existing(&mut heaps[kind], true) {
                return Ok(found);
            }
        } else if over || (full && away && self.hot_beside.load(Relaxed)) {
            if let Some(found) = take_existing(&mut heaps[kind], true) {
                return Ok(found);
            }
            if !over && let Some(found) = take_existing(&mut heaps[kind], false) {
                return Ok(found);
            }
        } else {
            for beside in [false, true].into_iter().take(1 + usize::from(full)) {
                if let Some(found) = take_existing(&mut heaps[kind], beside) {
                    return Ok(found);
                }
            }
        }
        if only_free {
            return Err("no free stretch for compaction".into());
        }
        if self.full.load(Relaxed) {
            if to != Some(MoveKind::ToBeside)
                && over
                && let Some(found) = take_existing(&mut heaps[kind], false)
            {
                return Ok(found);
            }
            return Err(if to == Some(MoveKind::ToBeside) { NO_PLACE } else { "no memory for another heap" }.into());
        }
        let make = |properties: D3D12_HEAP_PROPERTIES| {
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: size,
                Properties: properties,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED,
                ..Default::default()
            };
            let mut heap: Option<ID3D12Heap> = None;
            // SAFETY: a plain creation.
            unsafe { self.device.CreateHeap(&desc, &mut heap) }.map(|()| heap)
        };
        let ordinary = ((full || to == Some(MoveKind::ToBeside)) && limit::ordinary_has(size)).then(|| make(limit::ordinary()).ok().flatten()).flatten();
        if ordinary.is_none()
            && to != Some(MoveKind::ToBeside)
            && over
            && let Some(found) = take_existing(&mut heaps[kind], false)
        {
            return Ok(found);
        }
        let beside = ordinary.is_some();
        let heap = match ordinary {
            Some(heap) => heap,
            None if to == Some(MoveKind::ToBeside) => return Err(NO_PLACE.into()),
            None => {
                let made = make(D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() })
                    .inspect_err(|e| {
                        self.full.store(true, Relaxed);
                        if e.code() == E_OUTOFMEMORY || e.code().0 as u32 == 0x8007_05af {
                            super::promise::refused();
                        }
                    })
                    .map_err(err("a heap for textures"))?
                    .ok_or("no heap for textures")?;
                let _ = self.left.fetch_update(Relaxed, Relaxed, |l| (l != i64::MAX).then(|| l.saturating_sub(size as i64)));
                made
            }
        };
        let mut stretches = Stretches::of(size);
        let at = stretches.take(bytes).ok_or("a heap too short")?;
        let of = BTreeMap::from([(at, of.clone())]);
        let new = Some(Heap {
            heap: heap.clone(),
            bytes: size,
            used: bytes,
            stretches,
            of,
            reads: heat::reads(cold, bytes),
            empty: None,
            closing: None,
            rests: None,
            beside,
            born: Instant::now(),
        });
        let n = match heaps[kind].iter().position(Option::is_none) {
            Some(n) => {
                heaps[kind][n] = new;
                n
            }
            None => {
                heaps[kind].push(new);
                heaps[kind].len() - 1
            }
        };
        Ok((heap, Place { kind, heap: n, at, bytes }))
    }

    fn give(&self, p: Place) {
        let mut heaps = lock(&self.heaps);
        if let Some(Some(h)) = heaps[p.kind].get_mut(p.heap) {
            h.stretches.give(p.at, p.bytes);
            h.of.remove(&p.at);
            h.used -= p.bytes;
            if h.used == 0 {
                h.empty = Some(Instant::now());
            }
        }
    }

    /// It has little room for anything, or none.
    fn is_short(&self) -> bool {
        self.short.load(Relaxed) || self.full.load(Relaxed)
    }

    /// The card has no memory for another texture from now on, or has some again; and so long one waits for it.
    #[cfg(test)]
    pub(super) fn has_none(&self, none: bool, patience: Duration) {
        self.none.store(none, Relaxed);
        *lock(&self.patience) = patience;
    }

    /// Somebody got no memory a moment ago.
    pub(super) fn is_full(&self) -> bool {
        self.full.load(Relaxed)
    }

    /// Chooses the emptiest heap of either kind to become empty: first to recover WDDM-evicted heaps ([`Self::fetch_back`]),
    /// then to spill over-budget local heaps beside the card or return them once roomy ([`turns`]), then to compact fragmentation
    /// after preflighting real destination holes outside the heaps lock (`4d0edcad`).
    fn choose(&self) {
        let short = self.is_short();
        let since = self.moving();
        let tight = super::card::is_tight();
        let comfort = if tight { COMFORT_TIGHT } else { COMFORT };
        let (mut moves, mut priority, mut busy) = (Vec::new(), Vec::new(), false);
        for kind in 0..HEAP.len() {
            let mut held = lock(&self.heaps);
            let heaps = &mut held[kind];
            let (mut all, mut free, mut closing) = (0, 0, 0);
            for h in heaps.iter_mut().flatten() {
                if h.closing.is_some_and(|c| c.elapsed() >= STUBBORN) {
                    (h.closing, h.rests) = (None, Some(Instant::now()));
                    self.counts.stubborn.fetch_add(1, Relaxed);
                }
                closing += usize::from(h.closing.is_some());
                if !h.beside {
                    all += h.bytes;
                    if h.closing.is_none() {
                        free += h.bytes - h.used;
                    }
                }
            }
            let rested = |h: &Heap| h.closing.is_none() && h.used > 0 && h.rests.is_none_or(|r| r.elapsed() >= REST);
            if let Some(since) = since {
                if closing == 0
                    && let Some(h) = heaps.iter_mut().flatten().filter(|h| !h.beside && h.born < since && rested(h)).min_by_key(|h| h.born)
                {
                    h.closing = Some(Instant::now());
                    closing = 1;
                    moves.extend(h.of.values().map(|t| (t.clone(), MoveKind::Recovery(since))));
                }
                busy |= closing > 0;
                continue;
            }
            let heap_sz = heap_bytes(kind);
            let left = self.left.load(Relaxed);
            let over = limit::beside() && left < 0;
            if let Some(from) = turns(limit::beside(), left, heap_sz, comfort)
                && (from || limit::ordinary_has(heap_sz))
            {
                let turn_cap = if !from && over && super::card::is_4gb() { 2 } else { 1 };
                let mut turned = false;
                while closing < turn_cap {
                    let Some(h) = heaps
                        .iter_mut()
                        .flatten()
                        .filter(|h| h.beside == from && rested(h) && h.bytes == heap_sz)
                        .min_by_key(|h| self.turn_of(h, over))
                    else {
                        break;
                    };
                    h.closing = Some(Instant::now());
                    closing += 1;
                    turned = true;
                    priority.extend(h.of.values().map(|t| (t.clone(), MoveKind::Turn)));
                }
                if turned {
                    continue;
                }
            }
            let full = self.full.load(Relaxed);
            let (min_free, max_closing, max_used_quarters) = compact_policy(tight, short, full, heap_sz, all);
            if closing >= max_closing || free < min_free {
                continue;
            }
            let only_free = tight || short || full;
            // (Some is lost where the others have it in short stretches.)
            let fits = |h: &Heap| h.used <= h.bytes / 4 * max_used_quarters && h.used + h.used / 4 <= free.saturating_sub(h.bytes - h.used);
            if !only_free {
                if let Some(h) = heaps.iter_mut().flatten().filter(|h| !h.beside && rested(h) && fits(h)).min_by_key(|h| h.used) {
                    h.closing = Some(Instant::now());
                    moves.extend(h.of.values().map(|t| (t.clone(), MoveKind::Fragment)));
                }
                continue;
            }

            let available = |h: &Heap| !h.beside && h.closing.is_none();
            let hole_count: usize = heaps.iter().flatten().filter(|h| available(h)).map(|h| h.stretches.free.len()).sum();
            // Large plans retain the direct policy; preview is an optimization, not a new allocation restriction.
            if heaps.len() > PLAN_HEAPS || hole_count > PLAN_HOLES {
                if let Some(h) = heaps.iter_mut().flatten().filter(|h| !h.beside && rested(h) && fits(h)).min_by_key(|h| h.used) {
                    h.closing = Some(Instant::now());
                    moves.extend(h.of.values().map(|t| (t.clone(), MoveKind::OnlyFree)));
                }
                continue;
            }
            let mut order: Vec<_> = heaps
                .iter()
                .enumerate()
                .filter_map(|(n, h)| h.as_ref().filter(|h| !h.beside && rested(h) && fits(h)).map(|h| (h.used, n)))
                .collect();
            order.sort_unstable();
            if order.is_empty() {
                continue;
            }
            let holes: Vec<_> = heaps.iter().map(|h| h.as_ref().filter(|h| available(h)).map(|h| h.stretches.clone())).collect();
            let sources: Vec<_> = order
                .into_iter()
                .take(PLAN_SOURCES + 1)
                .enumerate()
                .map(|(i, (used, index))| {
                    let h = heaps[index].as_ref().expect("the candidate heap");
                    let places = (i < PLAN_SOURCES && h.of.len() <= PLAN_PLACES).then(|| h.places());
                    CompactSource { index, born: h.born, used, places }
                })
                .collect();

            // Neither creating textures nor returning their places has to wait for this preview.
            drop(held);
            let Some(source) = sources.into_iter().find(|s| s.places.as_ref().is_none_or(|p| packs(&holes, s.index, p))) else {
                continue;
            };
            if self.moving().is_some() {
                continue;
            }
            let mut held = lock(&self.heaps);
            let heaps = &mut held[kind];
            let closing = heaps.iter().flatten().filter(|h| h.closing.is_some()).count();
            let (all, free) = heaps.iter().flatten().filter(|h| !h.beside).fold((0u64, 0u64), |(all, free), h| {
                (all + h.bytes, free + if h.closing.is_none() { h.bytes - h.used } else { 0 })
            });
            let short = self.is_short();
            let full = self.full.load(Relaxed);
            let (min_free, max_closing, max_used_quarters) = compact_policy(tight, short, full, heap_sz, all);
            if closing >= max_closing || free < min_free {
                continue;
            }
            let Some(Some(h)) = heaps.get_mut(source.index) else { continue };
            if h.beside
                || !rested(h)
                || h.born != source.born
                || h.used != source.used
                || h.used > h.bytes / 4 * max_used_quarters
                || h.used + h.used / 4 > free.saturating_sub(h.bytes - h.used)
                || source.places.is_some_and(|p| h.of.len() > PLAN_PLACES || h.places() != p)
            {
                continue;
            }
            // New allocations may have consumed a hole. Worker::moves will still reopen the heap on a miss.
            h.closing = Some(Instant::now());
            moves.extend(h.of.values().map(|t| (t.clone(), MoveKind::OnlyFree)));
        }
        let mut queued = lock(&self.moves);
        for item in priority.into_iter().rev() {
            queued.push_front(item);
        }
        queued.extend(moves);
        drop(queued);
        if let Some(campaign) = since && !busy && self.moving() == Some(campaign) {
            let mut back = lock(&self.back);
            if let Some(done) = finish_recovery(back.0, campaign, Instant::now()) {
                back.0 = done;
            }
        }
    }

    /// Heap selection key for beside<->local turns.
    /// While actively over budget (`over && !h.beside`), always drain the lightest local heap (`h.used`) first so
    /// whole heaps return to Windows immediately instead of trapping free holes behind hot textures.
    fn turn_of(&self, h: &Heap, over: bool) -> u64 {
        if over && !h.beside {
            return h.used;
        }
        match (self.by_heat.load(Relaxed), h.beside) {
            (false, _) => h.used,
            (true, false) => h.reads,
            (true, true) => u64::MAX - h.reads,
        }
    }

    /// Recomputes heap read-heat and schedules anti-ping-pong `files_heat::exchange` swaps whenever textures
    /// are spilling beside the card (`0` work on cards with headroom).
    /// Pauses individual heat swaps while `left < 0` so emergency over-budget draining evacuates whole heaps
    /// cleanly instead of punching Swiss-cheese free holes across local VRAM heaps.
    fn weigh(&self) {
        let left = self.left.load(Relaxed);
        let needed = self.memory_beside().0 > 0 || (limit::beside() && left < 0);
        {
            let mut at = lock(&self.weigh_at);
            if !self.by_heat.load(Relaxed) || !needed {
                if at.is_some() {
                    *at = None;
                    self.hot_beside.store(false, Relaxed);
                    self.beside_hot.store(0, Relaxed);
                }
                return;
            }
            if left < 0 {
                lock(&self.swaps).clear();
            }
            if at.is_some_and(|l| l.elapsed() < WEIGHED) {
                return;
            }
            *at = Some(Instant::now());
        }
        let tight = super::card::is_tight();
        let comfort = if tight { COMFORT_TIGHT } else { COMFORT };
        let swap = limit::beside() && left >= 0 && left < comfort && self.moving().is_none() && lock(&self.swaps).is_empty();
        let now = self.began.elapsed().as_millis() as u64;
        let mut hot = 0u64;
        for kind in 0..HEAP.len() {
            let heap_sz = heap_bytes(kind);
            let (mut out, mut here, mut free) = (Vec::new(), Vec::new(), 0u64);
            let count = lock(&self.heaps)[kind].len();
            for n in 0..count {
                let look = |h: &Heap| {
                    (
                        h.beside,
                        h.born,
                        h.closing.is_none() && h.bytes == heap_sz,
                        h.bytes - h.used,
                        h.of.iter().map(|(&at, t)| (at, t.clone())).collect::<Vec<_>>(),
                    )
                };
                let Some((beside, born, usual, empty, of)) = lock(&self.heaps)[kind].get(n).and_then(Option::as_ref).map(look) else { continue };
                if usual && !beside {
                    free += empty;
                }
                let mut reads = 0u64;
                for (at, t) in of {
                    let Some(t) = t.upgrade() else { continue };
                    let Some(place) = t.place().filter(|p| (p.kind, p.heap, p.at) == (kind, n, at)) else { continue };
                    let cold = t.cold();
                    reads = reads.saturating_add(heat::reads(cold, place.bytes));
                    if beside && cold <= heat::HOT {
                        hot += place.bytes;
                    }
                    let swapped = t.swapped.load(Relaxed);
                    if swap && usual && (swapped == 0 || now >= swapped + SWAPPED.as_millis() as u64) {
                        if beside { &mut out } else { &mut here }.push((cold, place.bytes, t));
                    }
                }
                if let Some(h) = lock(&self.heaps)[kind].get_mut(n).and_then(Option::as_mut).filter(|h| h.born == born) {
                    h.reads = reads;
                }
            }
            if !swap {
                continue;
            }
            let missed = self.missed[kind].swap(0, Relaxed) > 0;
            if missed && free > heap_sz {
                continue;
            }
            let [back, leave] = heat::exchange(out, here, if missed || left < 0 { 0 } else { free }, (SWAPS, heap_sz));
            let go = |all: Vec<Arc<Tex>>, kind: MoveKind| all.into_iter().map(move |t| (Arc::downgrade(&t), kind));
            lock(&self.swaps).extend(go(back, MoveKind::ToBack).chain(go(leave, MoveKind::ToBeside)));
        }
        self.hot_beside.store(hot > 0, Relaxed);
        self.beside_hot.store(hot, Relaxed);
    }

    /// Since when textures move out of old local heaps that Windows may have evicted (only while samples are fresh & continuous).
    fn moving(&self) -> Option<Instant> {
        let (state @ Back::Moving(_, _), _) = *lock(&self.back) else { return None };
        live_recovery(state, super::strayed::sample(), Instant::now())
    }

    /// Moves file textures into fresh local heaps once Windows has left enough VRAM evicted and headroom has been steady.
    pub(super) fn fetch_back(&self, budget: Option<(u64, u64)>) {
        if super::strayed::on_wine() {
            return;
        }
        let sample = super::strayed::sample();
        let at = Instant::now();
        let mut back = lock(&self.back);
        let beside = limit::beside();
        let left = budget.map_or(0, |(room, used)| limit::left_for_files([used, room]));
        let (now, stayed) = *back;
        if let Some(next) = fetch_back_step(now, stayed, sample, budget, beside, left, heap_bytes(1), at) {
            match (next.0, now, sample, budget) {
                (Back::Moving(_, _), Back::Wanted(_), Some(s), _) => {
                    tracing::info!("PC renderer: Windows moved {} MiB of the card's memory out, and there is room again: the files' textures move into new memory", s.bytes >> 20);
                }
                (Back::No, Back::Over(_, before), Some(s), _) => {
                    tracing::info!("PC renderer: of {} MiB outside the card {} are left", before >> 20, s.bytes >> 20);
                }
                (Back::No, Back::Moving(since, _), Some(s), Some((room, used))) if s.fresh(at) && s.valid_since <= since => {
                    tracing::info!("PC renderer: stopping evicted texture recovery because VRAM headroom dropped ({} of {} MiB used)", used >> 20, room >> 20);
                }
                (Back::No, Back::Moving(_, _), _, _) => {
                    tracing::info!("PC renderer: stopping evicted texture recovery until memory readings are steady again");
                }
                _ => {}
            }
            *back = next;
        }
    }

    /// Which card it is.
    pub(super) fn luid(&self) -> windows::Win32::Foundation::LUID {
        // SAFETY: a plain question.
        unsafe { self.device.GetAdapterLuid() }
    }

    /// Some of the textures that are to move (heap evacuations first, then heat-driven swaps).
    fn next_moves(&self) -> Vec<(Arc<Tex>, MoveKind)> {
        let short = self.is_short();
        let over_4gb = super::card::is_4gb() && limit::beside() && self.left.load(Relaxed) < 0;
        let (most, mut bytes) = if over_4gb {
            MOVES_OVER_4GB
        } else if short && super::card::is_tight() {
            MOVES_SHORT_TIGHT
        } else {
            MOVES[usize::from(short)]
        };
        let (mut moves, mut swaps) = (lock(&self.moves), lock(&self.swaps));
        let mut some = Vec::new();
        for queue in [&mut *moves, &mut *swaps] {
            while some.len() < most
                && bytes > 0
                && let Some((t, kind)) = queue.pop_front()
            {
                if let Some(t) = t.upgrade() {
                    bytes = bytes.saturating_sub(t.bytes());
                    some.push((t, kind));
                }
            }
        }
        some
    }

    /// Bytes of the local heaps on the card, and how many of them nobody has.
    pub(super) fn memory(&self) -> (u64, u64) {
        self.memory_of(false)
    }

    /// The same of heaps placed beside the card in ordinary `L0` memory.
    pub(super) fn memory_beside(&self) -> (u64, u64) {
        self.memory_of(true)
    }

    fn memory_of(&self, beside: bool) -> (u64, u64) {
        let spares = lock(&self.spares);
        let heaps = lock(&self.heaps);
        let spare_bytes: u64 = spares
            .came
            .values()
            .filter(|(_, p, _)| heaps[p.kind].get(p.heap).is_some_and(|h| h.as_ref().is_some_and(|h| h.beside == beside)))
            .map(|(_, p, _)| p.bytes)
            .sum();
        heaps
            .iter()
            .flatten()
            .flatten()
            .filter(|h| h.beside == beside)
            .fold((0, spare_bytes), |(all, free), h| (all + h.bytes, free + h.bytes - h.used))
    }

    /// What Windows lets us have of the card's memory, and what we have.
    pub(super) fn budget(&self) -> Option<(u64, u64)> {
        let budget = self.adapter.as_ref().and_then(|adapter| {
            let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            // SAFETY: a plain query into our own structure.
            unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.ok()?;
            Some((info.Budget, info.CurrentUsage))
        });
        let eff = budget.map(|(room, used)| {
            let [eff_used, eff_room] = super::governor::effective_memory([used, room]);
            (eff_room, eff_used)
        });
        if let Some((room, used)) = eff {
            self.short.store(used + short_bytes() > room, Relaxed);
            lock(&self.fullness).look([used, room]);
            self.left.store(limit::left_for_files([used, room]), Relaxed);
        }
        self.fetch_back(eff);
        eff
    }

    fn chunk(&self, bytes: u64) -> Result<Arc<Chunk>, String> {
        // (Ordinary memory in the processor's caches: rows are laid out in no order the other kinds would like.)
        let props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        let mut cpu = std::ptr::null_mut();
        // SAFETY: a plain creation, mapped for as long as it lives.
        unsafe {
            let desc = buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE);
            self.device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made).map_err(err("room for rows"))?;
            let resource = made.ok_or("no room for rows")?;
            resource.Map(0, None, Some(&mut cpu)).map_err(err("its mapping"))?;
            Ok(Arc::new(Chunk { resource, cpu: cpu as usize, bytes }))
        }
    }

    /// Room for rows: a buffer and where in it. `patient`: if there is none, it is waited for until the card has done some of its work. (Not by
    /// whoever has something the worker needs for that.)
    fn room(&self, bytes: u64, patient: bool) -> Result<(Arc<Chunk>, u64), String> {
        if bytes > CHUNK / 2 {
            return Ok((self.chunk(bytes)?, 0));
        }
        let mut waited = false;
        loop {
            {
                let mut room = lock(&self.room);
                room.used = Some(Instant::now());
                if let Some((chunk, taken)) = &mut room.now {
                    let at = taken.next_multiple_of(PLACEMENT);
                    if at + bytes <= chunk.bytes {
                        *taken = at + bytes;
                        return Ok((chunk.clone(), at));
                    }
                }
                room.now = None;
                let free = room.all.iter().find(|c| Arc::strong_count(c) == 1).cloned();
                // (Only for the card, and only while it has something to do.)
                let next = match free {
                    Some(c) => Some(c),
                    None if room.all.len() < CHUNKS || !patient || !self.busy() => {
                        let c = self.chunk(CHUNK)?;
                        room.all.push(c.clone());
                        Some(c)
                    }
                    None => None,
                };
                if let Some(c) = next {
                    room.now = Some((c.clone(), bytes));
                    return Ok((c, 0));
                }
            }
            if !waited {
                self.counts.waits.fetch_add(1, Relaxed);
                waited = true;
            }
            std::thread::sleep(Duration::from_micros(300));
        }
    }

    /// Whether the card, or the worker, has something of ours to do.
    fn busy(&self) -> bool {
        // SAFETY: a plain query.
        !lock(&self.jobs).0.is_empty() || unsafe { self.fence.GetCompletedValue() } < *lock(&self.sent)
    }

    /// Lays pieces (level, slice) of a read out for `to`. Also which of them could be.
    pub(super) fn lay(&self, to: &Tex, read: &Read<'_>, pieces: &[(u32, u32)]) -> Option<(Upload, Vec<(u32, u32)>)> {
        let mut bytes = 0u64;
        let rows: Vec<(u64, Rows)> = pieces
            .iter()
            .map(|&(level, _)| {
                let r = Rows::of(read.image, level - read.shift, PITCH);
                let at = bytes.next_multiple_of(PLACEMENT);
                bytes = at + r.bytes();
                (at, r)
            })
            .collect();
        let (chunk, at) = self.room(bytes, true).map_err(|why| self.failed(&why)).ok()?;
        // SAFETY: a stretch of a mapped buffer that is this call's alone.
        let memory = unsafe { std::slice::from_raw_parts_mut((chunk.cpu + at as usize) as *mut u8, bytes as usize) };
        let laid = read.lay(pieces, &rows, memory);
        let (mut parts, mut done) = (Vec::with_capacity(pieces.len()), Vec::with_capacity(pieces.len()));
        for ((&(level, slice), (from, r)), ok) in pieces.iter().zip(&rows).zip(laid) {
            if ok && let Some(part) = to.part(level, slice) {
                parts.push((part, r.footprint(to.desc.Format, at + from)));
                done.push((level, slice));
            }
        }
        Some((Upload { chunk, parts, bytes }, done))
    }

    /// Rows of nothing, for pieces whose bytes never came.
    pub(super) fn blank(&self, to: &Tex, layout: &Layout, pieces: &[(u32, u32)]) -> Option<Upload> {
        let most = pieces.iter().map(|&(level, _)| Rows::of(layout, level, PITCH).bytes()).max()?;
        let (chunk, at) = self.room(most, false).map_err(|why| self.failed(&why)).ok()?;
        // SAFETY: as in `lay`.
        unsafe { std::ptr::write_bytes((chunk.cpu + at as usize) as *mut u8, 0, most as usize) };
        let part = |&(level, slice): &(u32, u32)| Some((to.part(level, slice)?, Rows::of(layout, level, PITCH).footprint(to.desc.Format, at)));
        Some(Upload { chunk, parts: pieces.iter().filter_map(part).collect(), bytes: most })
    }

    /// The parts of two textures of one file that hold the same level of the same slice.
    pub(super) fn common(old: &Tex, new: &Tex, level: u32, slice: u32) -> Option<(u32, u32)> {
        (level >= old.held).then(|| Some((old.part(level, slice)?, new.part(level, slice)?))).flatten()
    }

    /// Asks for a texture to be filled. Those of one handle are done in the order they were asked for.
    pub(super) fn send(&self, job: Job) {
        lock(&self.jobs).0.push_back(job);
        // SAFETY: our event.
        let _ = unsafe { SetEvent(self.woken[0].0) };
    }

    /// Advances the frame counter and immediately wakes the worker if brand-new creation pacing deferred work.
    pub(super) fn frame(&self, now: u64) {
        self.frames.store(now, Relaxed);
        if self.new_paused.swap(false, Relaxed) {
            // SAFETY: our event.
            let _ = unsafe { SetEvent(self.woken[0].0) };
        }
    }

    fn in_world(&self) -> bool {
        #[cfg(test)]
        if let Some(in_world) = self.in_world_override {
            return in_world;
        }
        super::frames::world_drawn()
    }

    fn new_budget(&self) -> Option<Duration> {
        self.new_budget.filter(|_| self.in_world())
    }

    /// Whether brand-new streamed texture creation is currently paced (`in_world` and `LARP_PC_FILE_NEW_MS > 0`).
    /// When true, loader workers defer `CreatePlacedResource2` (`tex.there()`) to the paced `files_card` worker so
    /// camera flips and fast driving stay within the per-frame budget, while loading screens keep parallel creation.
    pub(super) fn paces_new(&self) -> bool {
        self.new_budget().is_some()
    }

    /// Somebody waits for those of these handles: they go before all others, and by themselves. What one of them shows or takes levels over from may
    /// have been sent for another handle and wait here, too: that goes along, with all that handle was to have before it.
    pub(super) fn first(&self, its: &mut dyn FnMut(u64) -> bool) {
        let mut jobs = lock(&self.jobs);
        let (mut handles, mut textures) = (Vec::new(), Vec::new());
        let mut first = vec![false; jobs.0.len()];
        for (j, first) in jobs.0.iter().zip(&mut first).rev() {
            *first = handles.contains(&j.handle) || textures.contains(&Arc::as_ptr(&j.into)) || its(j.handle);
            if *first {
                handles.push(j.handle);
                textures.push(Arc::as_ptr(&j.into));
                textures.extend(j.kept.iter().map(|(old, _)| Arc::as_ptr(old)));
            }
        }
        let mut first = first.into_iter();
        jobs.1 = to_the_front(&mut jobs.0, |_| first.next().unwrap_or(false));
        let urgent = jobs.1 > 0;
        drop(jobs);
        if urgent {
            // SAFETY: our event — wake worker immediately if paused on brand-new creation pacing.
            let _ = unsafe { SetEvent(self.woken[0].0) };
        }
    }

    /// Jobs for one list, plus whether they were explicitly prioritized by [`Self::first`].
    fn next(&self, pace: &NewPace) -> (Vec<Job>, bool) {
        let mut jobs = lock(&self.jobs);
        let first = std::mem::take(&mut jobs.1);
        let queue = &mut jobs.0;
        if first > 0 {
            return (queue.drain(..first).collect(), true);
        }
        if pace.budget.is_none() {
            let (mut n, mut bytes) = (0, 0);
            while n < queue.len() && bytes < AT_ONCE {
                bytes += queue[n].bytes();
                n += 1;
            }
            return (queue.drain(..n).collect(), false);
        }
        let (mut bytes, mut new_picked, mut deferred_any) = (0u64, 0usize, false);
        let mut blocked_handles: HashSet<u64> = HashSet::new();
        let mut blocked_tex: HashSet<*const Tex> = HashSet::new();
        let mut picked = Vec::new();
        let mut kept = VecDeque::with_capacity(queue.len());
        while let Some(j) = queue.pop_front() {
            let behind = blocked_handles.contains(&j.handle)
                || blocked_tex.contains(&Arc::as_ptr(&j.into))
                || j.kept.as_ref().is_some_and(|(old, _)| blocked_tex.contains(&Arc::as_ptr(old)));
            let is_new = j.is_brand_new();
            let new_blocked = is_new && (pace.full() || new_picked >= UPLOADS_PER_LIST);
            if bytes >= AT_ONCE || behind || new_blocked {
                if new_blocked {
                    deferred_any = true;
                }
                blocked_handles.insert(j.handle);
                blocked_tex.insert(Arc::as_ptr(&j.into));
                kept.push_back(j);
            } else {
                bytes += j.bytes();
                if is_new {
                    new_picked += 1;
                }
                picked.push(j);
            }
        }
        *queue = kept;
        if deferred_any {
            self.new_paused.store(true, Relaxed);
        }
        (picked, false)
    }

    /// Returns unallocated jobs deferred mid-batch back to the front of the normal queue (behind any urgent prefix),
    /// preserving strict FIFO and per-handle dependency order.
    fn put_back_front(&self, deferred: Vec<Job>) {
        if deferred.is_empty() {
            return;
        }
        let mut jobs = lock(&self.jobs);
        let urgent = jobs.1;
        let tail = jobs.0.split_off(urgent);
        jobs.0.extend(deferred);
        jobs.0.extend(tail);
        self.new_paused.store(true, Relaxed);
    }

    /// Sends a closed list, and says which value the fence has when it is done.
    fn execute(&self, list: &ID3D12GraphicsCommandList7) -> Result<u64, String> {
        let list: ID3D12CommandList = list.cast().map_err(err("a list"))?;
        let mut sent = lock(&self.sent);
        // SAFETY: a closed list of our own; whoever sends it keeps what it names until the fence has come so far.
        unsafe {
            self.queue.ExecuteCommandLists(&[Some(list)]);
            self.queue.Signal(&self.fence, *sent + 1).map_err(err("the files' signal"))?;
        }
        *sent += 1;
        self.counts.lists.fetch_add(1, Relaxed);
        Ok(*sent)
    }

    fn list(&self) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList7), String> {
        // SAFETY: plain creations.
        unsafe {
            let a: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).map_err(err("the files' allocator"))?;
            let l: ID3D12GraphicsCommandList7 = self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &a, None).map_err(err("the files' list"))?;
            Ok((a, l))
        }
    }

    /// The rows of a level (the file's) as the card has them, slice after slice without gaps. Waits for the card.
    pub(super) fn read(&self, from: &Tex, layout: &Layout, level: u32) -> Option<Vec<u8>> {
        let read = || -> Result<Vec<u8>, String> {
            let made = from.there().ok_or("no texture")?;
            let texture = &made.resource;
            let r = Rows::of(layout, level, PITCH);
            let step = r.bytes().next_multiple_of(PLACEMENT);
            let slices = tiles::slices(layout);
            let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let desc = buffer_desc(step * u64::from(slices), D3D12_RESOURCE_FLAG_NONE);
            let mut to: Option<ID3D12Resource> = None;
            // SAFETY: a buffer with room for every slice's rows, read when the list that fills it has run.
            unsafe {
                self.device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut to).map_err(err("a buffer to read"))?;
                let to = to.ok_or("no buffer to read")?;
                let (_allocator, list) = self.list()?;
                for slice in 0..slices {
                    let part = from.part(level, slice).ok_or("a level it does not have")?;
                    let rows = r.footprint(from.desc.Format, step * u64::from(slice));
                    list.CopyTextureRegion(&of_rows(&to, rows), 0, 0, 0, &of_part(texture, part), None);
                }
                list.Close().map_err(err("a list that reads"))?;
                let value = self.execute(&list)?;
                self.fence.SetEventOnCompletion(value, HANDLE::default()).map_err(err("the wait for a read"))?;
                let mut p = std::ptr::null_mut();
                to.Map(0, None, Some(&mut p)).map_err(err("the mapping of a read"))?;
                let mut all = Vec::with_capacity((u64::from(r.row) * u64::from(r.rows * r.depth * slices)) as usize);
                for slice in 0..slices as usize {
                    for row in 0..(r.rows * r.depth) as usize {
                        all.extend_from_slice(std::slice::from_raw_parts(p.cast::<u8>().add(slice * step as usize + row * r.pitch as usize), r.row as usize));
                    }
                }
                self.counts.read_back.fetch_add(1, Relaxed);
                Ok(all)
            }
        };
        read().map_err(|why| self.failed(&format!("read back: {why}"))).ok()
    }

    pub(super) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let (all, free) = self.memory();
        let (beside, _) = self.memory_beside();
        let (heaps, small) = {
            let h = lock(&self.heaps);
            (h[1].iter().flatten().count(), h[0].iter().flatten().count())
        };
        let room = lock(&self.room).all.len();
        let (spares, spare) = {
            let s = lock(&self.spares);
            (s.came.len(), s.bytes >> 20)
        };
        format!(
            "{} textures there with {} MiB in {heaps} heaps and {small} small ones ({} MiB, {} free); {} made in {:.0} ms ({} failed), {} of them out of ones nobody had any more, \
             of which there are {spares} with {spare} MiB; {} lists copied {} MiB in {} parts and {} \
             from older textures; {room} buffers for rows, {} waits for room; {} read back; {} moved with {} MiB, {} heaps emptied so, {} not; {} MiB beside, {} MiB strayed ({} MiB hot beside)",
            n(&c.alive),
            n(&c.alive_bytes) >> 20,
            all >> 20,
            free >> 20,
            n(&c.made),
            n(&c.making) as f64 / 1000.0,
            c.failed.load(Relaxed),
            n(&c.again),
            n(&c.lists),
            n(&c.uploaded) >> 20,
            n(&c.parts),
            n(&c.parts_kept),
            n(&c.waits),
            n(&c.read_back),
            n(&c.moved),
            n(&c.moved_bytes) >> 20,
            n(&c.emptied),
            n(&c.stubborn),
            beside >> 20,
            super::strayed::bytes() >> 20,
            self.beside_hot.load(Relaxed) >> 20,
        )
    }
}

/// Puts those that are `so` before all others, either in the order they were in. How many there are.
pub(super) fn to_the_front<T>(all: &mut VecDeque<T>, mut so: impl FnMut(&T) -> bool) -> usize {
    let (mut first, others): (VecDeque<T>, VecDeque<T>) = std::mem::take(all).into_iter().partition(|t| so(t));
    let n = first.len();
    first.extend(others);
    *all = first;
    n
}

fn of_part(texture: &ID3D12Resource, part: u32) -> D3D12_TEXTURE_COPY_LOCATION {
    location(texture, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part })
}
fn of_rows(buffer: &ID3D12Resource, rows: D3D12_PLACED_SUBRESOURCE_FOOTPRINT) -> D3D12_TEXTURE_COPY_LOCATION {
    location(buffer, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: rows })
}
fn location(resource: &ID3D12Resource, kind: D3D12_TEXTURE_COPY_TYPE, what: D3D12_TEXTURE_COPY_LOCATION_0) -> D3D12_TEXTURE_COPY_LOCATION {
    // SAFETY: the interface's own pointer, borrowed for a call during which the caller's lives.
    let borrowed = unsafe { std::mem::transmute::<usize, ManuallyDrop<Option<ID3D12Resource>>>(resource.as_raw() as usize) };
    D3D12_TEXTURE_COPY_LOCATION { pResource: borrowed, Type: kind, Anonymous: what }
}

/// What the card is through with.
pub(super) enum Done {
    Filled(Job),
    /// The texture lies elsewhere now: whoever shows it shows that.
    Moved(Arc<Tex>),
}

/// A list on its way: the fence's value when it is done, what it does, what it was recorded with, and all it names.
struct Flight {
    value: u64,
    jobs: Vec<Job>,
    moves: Vec<Move>,
    recorded: Recorded,
    _held: Vec<Arc<Made>>,
}

/// A texture on its way to another place.
struct Move {
    tex: Arc<Tex>,
    to: Arc<Made>,
    /// What is in it goes along, and it lies there only when the card is through with that. (Otherwise it lies there since it was sent, or by now in yet
    /// another place.)
    copied: bool,
    swapped: bool,
}

type Recorded = (ID3D12CommandAllocator, ID3D12GraphicsCommandList7);

/// Records the copies of some jobs; `held`: what lists that name it need to live.
fn fill(card: &Card, list: &ID3D12GraphicsCommandList7, jobs: &[Job], held: &mut Vec<Arc<Made>>) {
    let c = &card.counts;
    for job in jobs {
        // (What takes levels over from one that has nothing in it comes to nothing as well.)
        let hollow = job.kept.as_ref().is_some_and(|(old, _)| !old.is_filled());
        let Some(into) = job.into.there().filter(|_| !hollow) else { continue };
        if job.kept.is_some() || !job.uploads.is_empty() {
            job.into.filled.store(true, Relaxed);
        }
        // SAFETY: the list names textures and buffers the jobs and `held` hold, which are kept until it has run.
        unsafe {
            if let Some((old, parts)) = &job.kept
                && let Some(old) = old.there()
            {
                // (The older one may have been filled a moment ago, in this list.)
                let b = [D3D12_GLOBAL_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC_COPY,
                    SyncAfter: D3D12_BARRIER_SYNC_COPY,
                    AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
                    AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
                }];
                list.Barrier(&[D3D12_BARRIER_GROUP {
                    Type: D3D12_BARRIER_TYPE_GLOBAL,
                    NumBarriers: 1,
                    Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: b.as_ptr() },
                }]);
                for &(from, to) in parts {
                    list.CopyTextureRegion(&of_part(&into.resource, to), 0, 0, 0, &of_part(&old.resource, from), None);
                }
                c.parts_kept.fetch_add(parts.len() as u64, Relaxed);
                held.push(old);
            }
            for u in &job.uploads {
                for (part, rows) in &u.parts {
                    list.CopyTextureRegion(&of_part(&into.resource, *part), 0, 0, 0, &of_rows(&u.chunk.resource, *rows), None);
                }
                c.parts.fetch_add(u.parts.len() as u64, Relaxed);
                c.uploaded.fetch_add(u.bytes, Relaxed);
            }
        }
        held.push(into);
    }
}

impl Job {
    fn bytes(&self) -> u64 {
        self.uploads.iter().map(|u| u.bytes).sum()
    }

    /// Brand-new streamed texture creation (not a mip upgrade, not empty/cache-hit, not yet allocated).
    fn is_brand_new(&self) -> bool {
        self.kept.is_none() && !self.uploads.is_empty() && !self.into.allocated()
    }

    /// It has to come after this one: it is for the same handle, or for the same texture, or takes levels over from that.
    fn is_behind(&self, one: &Job) -> bool {
        self.handle == one.handle || Arc::ptr_eq(&self.into, &one.into) || self.kept.as_ref().is_some_and(|(old, _)| Arc::ptr_eq(old, &one.into))
    }
}

/// Tracks per-frame brand-new streamed texture creation time (`LARP_PC_FILE_NEW_MS`).
#[derive(Default)]
struct NewPace {
    frame: u64,
    since: Option<Instant>,
    spent: Duration,
    made: usize,
    budget: Option<Duration>,
}

impl NewPace {
    fn turn(&mut self, frame: u64, now: Instant, budget: Option<Duration>) {
        if self.frame != frame || self.since.is_none_or(|t| now.saturating_duration_since(t) >= FRAME_MOST) {
            (self.frame, self.since, self.spent, self.made) = (frame, Some(now), Duration::ZERO, 0);
        }
        self.budget = budget;
    }

    fn full(&self) -> bool {
        self.budget.is_some_and(|limit| self.made > 0 && self.spent >= limit)
    }

    fn record(&mut self, elapsed: Duration, count: usize) {
        self.spent += elapsed;
        self.made += count;
    }
}

/// The thread that sends textures to the card and says when they are there.
#[derive(Default)]
pub(super) struct Worker {
    flights: VecDeque<Flight>,
    idle: Vec<Recorded>,
    tidied: Option<Instant>,
    /// Jobs whose textures the card had no room for, since when, and those behind them; and when they were tried the last time.
    waiting: VecDeque<(Instant, Job)>,
    tried: Option<Instant>,
    pace: NewPace,
}

impl Worker {
    /// Sends what is to be sent, and gives `done` every job the card is through with, in their order. Whether it tidied up.
    pub(super) fn turn(&mut self, card: &Card, done: &mut dyn FnMut(Done)) -> bool {
        loop {
            let jobs = self.next(card);
            if jobs.is_empty() {
                break;
            }
            // (What cannot be sent is over as well: its handle must not wait for it.)
            let mut held = Vec::new();
            match self.record(card, |list| fill(card, list, &jobs, &mut held)) {
                Ok((value, recorded)) => self.flights.push_back(Flight { value, jobs, moves: Vec::new(), recorded, _held: held }),
                Err(why) => {
                    card.failed(&why);
                    self.land(card, u64::MAX, done);
                    jobs.into_iter().for_each(|j| done(Done::Filled(j)));
                }
            }
        }
        if self.flights.len() < 2 {
            self.moves(card);
        }
        // SAFETY: a plain query. (A card that is gone says it is through with everything.)
        let reached = unsafe { card.fence.GetCompletedValue() };
        self.land(card, reached, done);
        let graves = std::mem::take(&mut *lock(&card.graves));
        for (resource, place, like) in graves {
            card.counts.alive.fetch_sub(1, Relaxed);
            card.counts.alive_bytes.fetch_sub(place.bytes, Relaxed);
            lock(&card.spares).put(like, resource, place);
        }
        loop {
            let one = lock(&card.spares).too_many();
            let Some(one) = one else { break };
            card.free(one);
        }
        // (At once if somebody got no memory.)
        let tidy = self.tidied.is_none_or(|t| t.elapsed() >= TIDY) || card.is_full();
        if tidy {
            self.tidied = Some(Instant::now());
            Self::tidy(card);
        }
        tidy
    }

    /// Jobs for one list. One whose texture the card has no memory for stays here and is tried again now and then, and those that have to come behind it
    /// stay with it. (It goes all the same when that took too long, or when too many wait: then it comes to nothing.)
    fn next(&mut self, card: &Card) -> Vec<Job> {
        loop {
            self.pace.turn(card.frames.load(Relaxed), Instant::now(), card.new_budget());
            let mut jobs: Vec<(Instant, Job, bool)> = Vec::new();
            if self.tried.is_none_or(|t| t.elapsed() >= TIDY) {
                self.tried = Some(Instant::now());
                card.full.store(false, Relaxed);
                jobs.extend(self.waiting.drain(..).map(|(since, j)| (since, j, false)));
            }
            let (pulled, urgent) = card.next(&self.pace);
            jobs.extend(pulled.into_iter().map(|j| (Instant::now(), j, urgent)));
            if jobs.is_empty() {
                return Vec::new();
            }
            let patience = *lock(&card.patience);
            let mut waiting: u64 = self.waiting.iter().map(|(_, j)| j.bytes()).sum();
            let mut ready = Vec::new();
            let mut deferred: Vec<Job> = Vec::new();
            for (since, j, is_urgent) in jobs {
                // Only defer brand-new creations over budget (and jobs directly dependent on a deferred job),
                // never head-of-line block independent mip upgrades (`kept.is_some()`).
                let behind_deferred = !deferred.is_empty() && deferred.iter().any(|d| j.is_behind(d));
                if !is_urgent && (behind_deferred || (j.is_brand_new() && self.pace.full())) {
                    deferred.push(j);
                    continue;
                }
                let has_time = since.elapsed() < patience && waiting + j.bytes() <= WAITING;
                let behind_waiting = self.waiting.iter().any(|(_, w)| j.is_behind(w));
                if behind_waiting {
                    waiting += j.bytes();
                    self.waiting.push_back((since, j));
                    continue;
                }
                let is_new = j.is_brand_new();
                let began = is_new.then(Instant::now);
                let allocated = if has_time || is_new { j.into.there().is_some() } else { true };
                if let Some(began) = began {
                    self.pace.record(began.elapsed(), 1);
                }
                if has_time && !allocated && !j.into.is_never() {
                    waiting += j.bytes();
                    self.waiting.push_back((since, j));
                } else {
                    ready.push(j);
                }
            }
            if !deferred.is_empty() {
                card.put_back_front(deferred);
            }
            if !ready.is_empty() {
                return ready;
            }
            if card.new_paused.load(Relaxed) {
                return Vec::new();
            }
        }
    }

    /// Whether the card has nothing to do for us.
    #[cfg(test)]
    pub(super) fn idle(&self, card: &Card) -> bool {
        self.waiting.is_empty() && self.flights.is_empty() && lock(&card.jobs).0.is_empty() && lock(&card.moves).is_empty()
    }

    /// Sends some textures to other places.
    fn moves(&mut self, card: &Card) {
        let some = card.next_moves();
        if some.is_empty() {
            return;
        }
        let since = card.moving();
        // (Copies of whole textures nobody writes. What was in their places before is of no interest.)
        let mut prepared = Vec::with_capacity(some.len());
        for (t, kind) in some {
            let Some(old) = t.there() else { continue };
            let p = old.place;
            let only_free = kind == MoveKind::OnlyFree;
            if only_free
                && !lock(&card.heaps)[p.kind][p.heap].as_ref().is_some_and(|h| h.closing.is_some())
            {
                continue;
            }
            // Check each recovery allocation, not just the batch's initial reading.
            let placement_since = if matches!(kind, MoveKind::Recovery(_)) {
                let live = card.moving();
                if !kind.valid_for(live) {
                    continue;
                }
                live
            } else {
                since
            };
            let target = matches!(kind, MoveKind::ToBack | MoveKind::ToBeside).then_some(kind);
            match t.make(only_free, placement_since, target) {
                Ok(new) => prepared.push((kind, old, t, new)),
                Err(_) if only_free => {
                    if let Some(h) = &mut lock(&card.heaps)[p.kind][p.heap] {
                        // Do not deny incoming textures the source's holes for STUBBORN seconds when we know it cannot empty.
                        h.closing = None;
                        h.rests = Some(Instant::now());
                        card.counts.stubborn.fetch_add(1, Relaxed);
                    }
                }
                Err(_) => {}
            }
        }
        // Admit only still-current recovery copies to this list; discarded destinations were never submitted.
        let live = card.moving();
        let (mut moves, mut held, mut copies) = (Vec::with_capacity(prepared.len()), Vec::with_capacity(prepared.len()), Vec::with_capacity(prepared.len()));
        for (kind, old, t, new) in prepared {
            if !kind.valid_for(live) {
                continue;
            }
            let copied = t.filled.load(Relaxed);
            if copied {
                copies.push((new.clone(), old.clone()));
            } else {
                // There is nothing to copy yet. What fills it may come before the card is through with this, and behind the copy it would be lost in the
                // old place: so it goes to the new one from now on.
                *lock(&t.made) = Stand::There(new.clone());
            }
            held.push(old);
            moves.push(Move { tex: t, to: new, copied, swapped: matches!(kind, MoveKind::ToBack | MoveKind::ToBeside) });
        }
        if moves.is_empty() {
            return;
        }
        // SAFETY: two textures of one description each; both are held until the list has run.
        let copied = |list: &ID3D12GraphicsCommandList7| copies.iter().for_each(|(new, old)| unsafe { list.CopyResource(&new.resource, &old.resource) });
        match self.record(card, copied) {
            Ok((value, recorded)) => self.flights.push_back(Flight { value, jobs: Vec::new(), moves, recorded, _held: held }),
            Err(why) => card.failed(&why),
        }
    }

    /// Everything until the fence's value `reached` is done.
    fn land(&mut self, card: &Card, reached: u64, done: &mut dyn FnMut(Done)) {
        while let Some(f) = self.flights.front() {
            if f.value > reached {
                break;
            }
            if reached == u64::MAX {
                // SAFETY: our fence; without an event the call returns when it has come so far.
                let _ = unsafe { card.fence.SetEventOnCompletion(f.value, HANDLE::default()) };
            }
            let f = self.flights.pop_front().expect("just seen");
            f.jobs.into_iter().for_each(|j| done(Done::Filled(j)));
            for Move { tex, to, copied, swapped } in f.moves {
                card.counts.moved.fetch_add(1, Relaxed);
                card.counts.moved_bytes.fetch_add(to.place.bytes, Relaxed);
                if swapped {
                    tex.swapped.store(card.began.elapsed().as_millis().max(1) as u64, Relaxed);
                }
                if copied {
                    *lock(&tex.made) = Stand::There(to);
                }
                done(Done::Moved(tex));
            }
            self.idle.push(f.recorded);
        }
    }

    fn record(&mut self, card: &Card, what: impl FnOnce(&ID3D12GraphicsCommandList7)) -> Result<(u64, Recorded), String> {
        // SAFETY: a list of our own whose last run is over.
        unsafe {
            let (allocator, list) = match self.idle.pop() {
                Some((a, l)) => {
                    a.Reset().map_err(err("the files' allocator again"))?;
                    l.Reset(&a, None).map_err(err("the files' list again"))?;
                    (a, l)
                }
                None => card.list()?,
            };
            what(&list);
            list.Close().map_err(err("the files' list"))?;
            Ok((card.execute(&list)?, (allocator, list)))
        }
    }

    /// Gives back what nobody has used for a while.
    fn tidy(card: &Card) {
        let mut gone = Vec::new();
        let short = card.is_short();
        for h in lock(&card.heaps).iter_mut().flatten() {
            if h.as_ref().is_some_and(|h| h.empty.is_some_and(|e| short || h.closing.is_some() || e.elapsed() >= KEPT)) {
                card.counts.emptied.fetch_add(u64::from(h.as_ref().is_some_and(|h| h.closing.is_some())), Relaxed);
                gone.extend(h.take());
            }
        }
        card.weigh();
        card.choose();
        let over = {
            let mut spares = lock(&card.spares);
            let heaps = lock(&card.heaps);
            let good = |p: &Place| heaps[p.kind].get(p.heap).is_some_and(|h| h.as_ref().is_some_and(|h| h.closing.is_none()));
            let keep = if short && super::card::is_tight() && !card.is_full() { SPARE_FLOOR_TIGHT } else { 0 };
            spares.over(if short { Duration::ZERO } else { SPARE_FOR }, keep, good)
        };
        over.into_iter().for_each(|one| card.free(one));
        let chunks = {
            let mut room = lock(&card.room);
            if room.used.is_some_and(|u| u.elapsed() >= KEPT) && room.all.len() > CHUNKS_KEPT {
                room.now = None;
                let (free, held): (Vec<_>, Vec<_>) = room.all.drain(..).partition(|c| Arc::strong_count(c) == 1);
                let mut free = free.into_iter();
                room.all = held;
                room.all.extend(free.by_ref().take(CHUNKS_KEPT));
                free.collect()
            } else {
                Vec::new()
            }
        };
        // (Outside the locks: it takes a while.)
        drop((gone, chunks));
    }

    /// Sleeps until there is something to do.
    pub(super) fn wait(&self, card: &Card) {
        if let Some(f) = self.flights.front() {
            // SAFETY: our fence and event.
            let _ = unsafe { card.fence.SetEventOnCompletion(f.value, card.woken[1].0) };
        }
        // SAFETY: our events.
        unsafe { WaitForMultipleObjects(&[card.woken[0].0, card.woken[1].0], false, NAP.as_millis() as u32) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::files_tiles::tests::{described, painted};
    use super::super::testgpu::Gpu;
    use super::*;

    #[test]
    fn stretches_are_dealt_out_the_shortest_first_and_join_again() {
        let mut s = Stretches::of(100);
        assert_eq!((s.take(30), s.take(10), s.take(40), s.take(30)), (Some(0), Some(30), Some(40), None));
        s.give(0, 30);
        s.give(40, 40);
        // 0..30, 40..100: the shortest that is long enough.
        assert_eq!((s.longest, s.take(25), s.take(5)), (60, Some(0), Some(25)));
        s.give(30, 10);
        assert_eq!((s.longest, s.free.clone()), (70, BTreeMap::from([(30, 70)])));
        s.give(25, 5);
        s.give(0, 25);
        assert_eq!((s.longest, s.free.clone()), (100, BTreeMap::from([(0, 100)])));
        assert_eq!(s.take(100), Some(0));
        assert_eq!((s.longest, s.take(1)), (0, None));
    }

    fn settle(card: &Card, worker: &mut Worker) -> Vec<u64> {
        let mut done = Vec::new();
        loop {
            worker.turn(card, &mut |d| {
                if let Done::Filled(j) = d {
                    done.push(j.handle);
                }
            });
            if worker.idle(card) {
                return done;
            }
            worker.wait(card);
        }
    }

    /// Textures of the kinds there are in the files: filled by the copying queue in the layout they stay in, with levels of an older one, read back
    /// byte for byte, and their memory dealt out again; and the debug layer has nothing to say.
    #[test]
    fn textures_are_filled_and_read_back_as_they_were_painted() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        for (n, k) in [
            described(3, 512, 256, 1, 10, 98),
            described(3, 256, 256, 3, 9, 71),
            described(3, 60, 36, 1, 1, 28),
            described(3, 128, 128, 6, 8, 95),
            described(4, 64, 64, 32, 7, 28),
            described(3, 2048, 2048, 1, 12, 98),
        ]
        .into_iter()
        .enumerate()
        {
            let l = tiles::layout(&k).expect("a layout");
            let (tiled, painted) = painted(&l, 77 + n as u32);
            let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
            // The levels from 2 on by themselves (of what has as many), then all, for which those are taken over.
            let first = if l.desc.mips > 4 && !tiles::volume(&l) { 2 } else { 0 };
            let old = Tex::new(&card, &k, &l, first);
            let (upload, done) = card.lay(&old, &read, &read.pieces((first, l.desc.mips)).0).expect("room");
            assert_eq!(done.len() as u32, (l.desc.mips - first) * tiles::slices(&l));
            let now = Instant::now();
            card.send(Job { handle: 1, into: old.clone(), uploads: vec![upload], kept: None, since: now });
            let new = Tex::new(&card, &k, &l, 0);
            let kept: Vec<(u32, u32)> = (first..l.desc.mips).flat_map(|m| (0..tiles::slices(&l)).map(move |s| (m, s))).filter_map(|(m, s)| Card::common(&old, &new, m, s)).collect();
            let uploads = if first > 0 { vec![card.lay(&new, &read, &read.pieces((0, first)).0).expect("room").0] } else { Vec::new() };
            card.send(Job { handle: 2, into: new.clone(), uploads, kept: Some((old.clone(), kept)), since: now });
            assert_eq!(settle(&card, &mut worker), [1, 2]);
            for level in 0..l.desc.mips {
                let want: Vec<u8> = (0..tiles::slices(&l)).flat_map(|s| painted[&(level, s)].clone()).collect();
                assert_eq!(card.read(&new, &l, level).expect("read"), want, "level {level} of {k:?}");
                assert_eq!(card.read(&old, &l, level), (level >= first).then_some(want), "level {level} of the older one");
            }
            // Views, with the file's levels.
            let mut view = [0u32; 10];
            (view[1], view[2], view[4], view[5]) = (if tiles::volume(&l) { 8 } else { 4 }, 0x1688, 1, l.desc.mips - 1);
            if l.desc.mips > 1 {
                let w = old.view(Some(&view)).expect("a view");
                assert_eq!((w[0], w[4], w[5]), (k[8], 1u32.max(first) - first, l.desc.mips - first.max(1)));
            }
            assert!(new.view(None).is_some());
            view[1] = if tiles::volume(&l) { 4 } else { 8 };
            assert!(new.view(Some(&view)).is_none(), "other dimensions");
            view[1] = 9;
            assert_eq!(new.view(Some(&view)).is_some(), l.slices == 6 && !tiles::volume(&l), "a cube");
        }
        println!("{}", card.line());
        let (all, _) = card.memory();
        settle(&card, &mut worker);
        assert_eq!(card.memory(), (all, all), "all of it is free again");
        // (Four of the older ones were asked for the two levels they do not have.)
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 4 * 2), "{:?}", lock(&card.failures));
        println!("{:?}", card.budget());
    }

    /// A texture nobody has any more serves as the next one of its kind, and of no other; what it showed is gone then. It does not when its heap is to
    /// become empty, and goes when there are too many, or after a while.
    #[test]
    fn one_nobody_has_any_more_serves_as_the_next_of_its_kind() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        let k = described(3, 256, 128, 1, 9, 98);
        let l = tiles::layout(&k).expect("a layout");
        let mut filled = |k: &Key, seed: u32| {
            let l = tiles::layout(k).expect("a layout");
            let (tiled, pieces) = painted(&l, seed);
            let t = Tex::new(&card, k, &l, 0);
            let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
            let uploads = vec![card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0];
            card.send(Job { handle: 1, into: t.clone(), uploads, kept: None, since: Instant::now() });
            settle(&card, &mut worker);
            (t, pieces)
        };
        let at = |t: &Tex| t.there().expect("a texture").resource.as_raw() as usize;
        let again = || card.counts.again.load(Relaxed);
        let (one, _) = filled(&k, 1);
        let (two, _) = filled(&k, 2);
        let was = [at(&one), at(&two)];
        assert!(was[0] != was[1] && again() == 0);
        drop(one);
        // (Of another kind: one level fewer, and with other blocks.)
        let _others = [filled(&described(3, 256, 128, 1, 8, 98), 3), filled(&described(3, 256, 128, 1, 9, 71), 4)];
        assert_eq!(again(), 0);
        let (three, pieces) = filled(&k, 5);
        assert_eq!((at(&three), again()), (was[0], 1));
        for level in 0..l.desc.mips {
            assert!(card.read(&three, &l, level).expect("read") == pieces[&(level, 0)], "level {level}");
        }
        // In a heap that is to become empty.
        drop(two);
        settle(&card, &mut worker);
        let closing = |yes: bool| lock(&card.heaps).iter_mut().flatten().flatten().for_each(|h| h.closing = yes.then(Instant::now));
        closing(true);
        let four = Tex::new(&card, &k, &l, 0);
        assert!(at(&four) != was[1] && again() == 1);
        closing(false);
        let five = Tex::new(&card, &k, &l, 0);
        assert_eq!((at(&five), again()), (was[1], 2));
        // Too many, and for too long.
        let there = || lock(&card.spares).came.len();
        lock(&card.spares).most = 2 * five.bytes();
        drop((three, four, five));
        let _ = worker.turn(&card, &mut |_| ());
        assert_eq!(there(), 2);
        let gone = lock(&card.spares).over(Duration::ZERO, 0, |_| true);
        assert_eq!((gone.len(), there(), lock(&card.spares).bytes), (2, 0, 0));
        gone.into_iter().for_each(|one| card.free(one));
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    #[test]
    fn what_somebody_waits_for_goes_first() {
        let mut all: VecDeque<u32> = (0..8).collect();
        assert_eq!((to_the_front(&mut all, |n| n % 3 == 2), all.make_contiguous().to_vec()), (2, vec![2, 5, 0, 1, 3, 4, 6, 7]));
        assert_eq!(to_the_front(&mut all, |_| false), 0);
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let k = described(3, 64, 64, 1, 1, 28);
        let l = tiles::layout(&k).expect("a layout");
        for handle in [1, 2, 3, 2, 4] {
            card.send(Job { handle, into: Tex::new(&card, &k, &l, 0), uploads: Vec::new(), kept: None, since: Instant::now() });
        }
        card.first(&mut |handle| handle == 2);
        let pace = NewPace::default();
        let next = || card.next(&pace).0.iter().map(|j| j.handle).collect::<Vec<_>>();
        assert_eq!([next(), next(), next()], [vec![2, 2], vec![1, 3, 4], vec![]]);
    }

    /// What somebody waits for may be made of a texture that was sent for another handle and is not filled yet: that goes along, and all that goes before
    /// it.
    #[test]
    fn what_goes_first_takes_along_what_it_is_made_of() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        let k = described(3, 256, 256, 1, 9, 98);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, pieces) = painted(&l, 21);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let laid = |t: &Tex, levels: (u32, u32)| vec![card.lay(t, &read, &read.pieces(levels).0).expect("room").0];
        let send = |handle: u64, into: &Arc<Tex>, uploads: Vec<Upload>, kept: Option<(Arc<Tex>, Vec<(u32, u32)>)>| {
            card.send(Job { handle, into: into.clone(), uploads, kept, since: Instant::now() });
        };
        let of = |first: u32| Tex::new(&card, &k, &l, first);
        // Handle 1 has the coarse levels and then finer ones. Handle 2 found those on the card, and gets all; it is what somebody waits for.
        let (coarse, finer, all, other) = (of(5), of(3), of(0), of(0));
        let common = |old: &Tex, new: &Tex| (old.held..l.desc.mips).filter_map(|level| Card::common(old, new, level, 0)).collect::<Vec<_>>();
        send(3, &other, laid(&other, (0, l.desc.mips)), None);
        send(1, &coarse, laid(&coarse, (5, l.desc.mips)), None);
        send(1, &finer, laid(&finer, (3, 5)), Some((coarse.clone(), common(&coarse, &finer))));
        send(2, &finer, Vec::new(), None);
        send(2, &all, laid(&all, (0, 3)), Some((finer.clone(), common(&finer, &all))));
        send(1, &other, Vec::new(), None);
        card.first(&mut |handle| handle == 2);
        assert_eq!(settle(&card, &mut worker), [1, 1, 2, 2, 3, 1]);
        for level in 0..l.desc.mips {
            assert!(card.read(&all, &l, level).expect("read") == pieces[&(level, 0)], "level {level}");
        }
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// Many textures, most of which go again: those that are left move together, are the same as before, and the memory goes back.
    #[test]
    fn what_is_left_in_many_heaps_moves_into_few() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        lock(&card.spares).most = 0;
        let kinds = [described(3, 1024, 1024, 1, 11, 98), described(3, 128, 128, 1, 8, 28)];
        let mut all = Vec::new();
        for n in 0..960u32 {
            let k = kinds[usize::from(n >= 160)];
            let l = tiles::layout(&k).expect("a layout");
            let t = Tex::new(&card, &k, &l, 0);
            // (A few are looked into later.)
            let shown = n % 40 == 7;
            let mut painted_ = BTreeMap::new();
            let mut uploads = Vec::new();
            if shown {
                let (tiled, pieces) = painted(&l, n);
                let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
                uploads.push(card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0);
                painted_ = pieces;
            }
            card.send(Job { handle: u64::from(n), into: t.clone(), uploads, kept: None, since: Instant::now() });
            all.push((t, l, painted_));
        }
        settle(&card, &mut worker);
        let (before, _) = card.memory();
        let was: Vec<Arc<Made>> = all.iter().filter(|(.., p)| !p.is_empty()).filter_map(|(t, ..)| t.there()).collect();
        // One of eight stays, among them those that are looked into.
        let mut n = 0;
        all.retain(|(.., p)| {
            n += 1;
            n % 8 == 0 || !p.is_empty()
        });
        let began = Instant::now();
        let mut moved = 0;
        while began.elapsed() < Duration::from_secs(8) {
            worker.turn(&card, &mut |d| moved += usize::from(matches!(d, Done::Moved(_))));
            worker.wait(&card);
            // (What was shown is held for some frames in the game.)
            let (all, free) = card.memory();
            if was.is_empty() && all < before / 3 && free < all / 2 {
                break;
            }
            if began.elapsed() > Duration::from_secs(1) && !was.is_empty() {
                break;
            }
        }
        drop(was);
        while began.elapsed() < Duration::from_secs(8) && card.memory().0 >= before / 3 {
            worker.turn(&card, &mut |d| moved += usize::from(matches!(d, Done::Moved(_))));
            worker.wait(&card);
        }
        println!("{} -> {} MiB, {moved} moved: {}", before >> 20, card.memory().0 >> 20, card.line());
        assert!(moved > 20 && card.memory().0 < before / 3, "{}", card.line());
        settle(&card, &mut worker);
        for (t, l, pieces) in all.iter().filter(|(.., p)| !p.is_empty()) {
            for level in 0..l.desc.mips {
                assert!(card.read(t, l, level).expect("read") == pieces[&(level, 0)], "level {level}");
            }
        }
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// A texture has its place before the card fills it, and may have to leave that in between: what it is filled with then goes to where it lies next.
    #[test]
    fn one_that_moves_before_it_is_filled_is_filled_where_it_lies_then() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        let k = described(3, 256, 256, 1, 9, 98);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, pieces) = painted(&l, 11);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let same = |t: &Tex| (0..l.desc.mips).all(|level| card.read(t, &l, level).expect("read") == pieces[&(level, 0)]);
        for filled_before in [false, true] {
            // (As the thread that lays its rows out leaves it.)
            let t = Tex::new(&card, &k, &l, 0);
            let upload = card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
            let was = t.there().expect("a texture").place;
            let mut job = Some(Job { handle: 1, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
            if filled_before {
                card.send(job.take().expect("a job"));
                settle(&card, &mut worker);
            }
            // Its heap is to become empty, and the worker sends what lies there elsewhere; only then the rows come.
            lock(&card.heaps).iter_mut().flatten().flatten().for_each(|h| h.closing = Some(Instant::now()));
            lock(&card.moves).push_back((Arc::downgrade(&t), MoveKind::Fragment));
            worker.moves(&card);
            job.into_iter().for_each(|j| card.send(j));
            settle(&card, &mut worker);
            assert!(t.there().expect("a texture").place != was, "it lies elsewhere");
            assert!(same(&t), "filled before it moved: {filled_before}");
        }
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// ... and may have to leave the next place as well, before the card is through with the first move: only the last place counts.
    #[test]
    fn one_that_moves_twice_before_it_is_filled_is_filled_where_it_stays() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        let k = described(3, 256, 256, 1, 9, 98);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, pieces) = painted(&l, 13);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let t = Tex::new(&card, &k, &l, 0);
        let upload = card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
        let place = || t.there().expect("a texture").place;
        let mut places = vec![place()];
        for _ in 0..2 {
            lock(&card.heaps).iter_mut().flatten().flatten().for_each(|h| h.closing = Some(Instant::now()));
            lock(&card.moves).push_back((Arc::downgrade(&t), MoveKind::Fragment));
            worker.moves(&card);
            places.push(place());
        }
        assert!(places[0] != places[1] && places[1] != places[2] && worker.flights.len() == 2, "{places:?}");
        // The card is through with the first move, and what fills the texture comes before the worker hears of the second.
        let first = worker.flights[0].value;
        // SAFETY: our fence; without an event the call returns when it has come so far.
        unsafe { card.fence.SetEventOnCompletion(first, HANDLE::default()) }.expect("the first move");
        worker.land(&card, first, &mut |_| ());
        assert_eq!(place(), places[2], "it stays where it was sent last");
        card.send(Job { handle: 1, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
        settle(&card, &mut worker);
        assert_eq!(place(), places[2]);
        assert!((0..l.desc.mips).all(|level| card.read(&t, &l, level).expect("read") == pieces[&(level, 0)]));
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    /// Of an sRGB texture and one without a kind of numbers, views of every kind its bits are read as.
    #[test]
    fn a_texture_shows_as_any_of_its_family() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).expect("a card");
        for (format, views, not) in [(99, vec![98, 99, 0], 71), (70, vec![71, 72], 0), (29, vec![28, 29, 30], 24)] {
            let k = described(3, 64, 64, 1, 7, format);
            let t = Tex::new(&card, &k, &tiles::layout(&k).expect("a layout"), 1);
            let made = t.there().expect("a texture");
            let heap: ID3D12DescriptorHeap = {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, ..Default::default() };
                // SAFETY: a plain creation.
                unsafe { gpu.device.CreateDescriptorHeap(&desc) }.expect("a heap")
            };
            let view = |f: u32| t.view(Some(&[f, 4, 0x1688, 0, 0, 7, 0, 0, 0, 0]));
            for f in views {
                let w = view(f).unwrap_or_else(|| panic!("{format} as {f}"));
                assert_eq!((w[4], w[5]), (0, 6));
                let desc = super::super::textures::as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&w);
                // SAFETY: a view of a live texture in a heap of ours.
                unsafe { gpu.device.CreateShaderResourceView(&made.resource, Some(&desc), heap.GetCPUDescriptorHandleForHeapStart()) };
            }
            assert!(view(not).is_none(), "{format} as {not}");
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn compact_policy_avoids_churn_on_tight_card_unless_oom() {
        let heap = 16u64 << 20;
        let all = 300u64 << 20;
        // Tight 6 GB card under ordinary high VRAM (not OOM): calm policy (1 heap, <=50% full, >=2 heaps free).
        assert_eq!(compact_policy(true, true, false, heap, all), (heap * 2, 1, 2));
        assert_eq!(compact_policy(true, false, false, heap, all), (heap * 2, 1, 2));
        // Tight 6 GB card under genuine OOM (`full=true`): aggressive reclaim up to 75% full, 2 heaps closing.
        assert_eq!(compact_policy(true, true, true, heap, all), (heap * 2, 2, 3));
        // Spacious (>8 GB) cards keep stock ratios.
        assert_eq!(compact_policy(false, false, false, heap, all), (all / 8, 1, 3));
        assert_eq!(compact_policy(false, true, false, heap, all), (heap * 2, 3, 3));
    }

    #[test]
    fn fetch_back_respects_beside_reserve_and_aborts_when_room_drops() {
        let at = Instant::now();
        let room = 8 << 30;
        let outside = OUTSIDE + (16 << 20);
        let heap = HEAP[1];
        let sample = Some(super::super::strayed::Sample { bytes: outside, at, valid_since: at });
        // 512 MiB free passes ROOM (384 MiB) but fails limit::left >= HEAP[1] when beside is enabled.
        let tight_used = room - (512 << 20);
        let tight_left = limit::left([tight_used, room]);
        assert!(fetch_back_step(Back::No, 0, sample, Some((room, tight_used)), false, tight_left, heap, at).is_some_and(|(s, _)| matches!(s, Back::Wanted(_))));
        assert!(fetch_back_step(Back::No, 0, sample, Some((room, tight_used)), true, tight_left, heap, at).is_some_and(|(s, _)| matches!(s, Back::No)));
        let moving = Back::Moving(at, outside);
        assert!(fetch_back_step(moving, 0, sample, Some((room, tight_used)), true, tight_left, heap, at).is_some_and(|(s, left)| matches!(s, Back::No) && left == outside));
        assert!(fetch_back_step(moving, 0, sample, Some((room, room - heap + 1)), false, 0, heap, at).is_some_and(|(s, left)| matches!(s, Back::No) && left == outside));
        let roomy_used = room - (2 << 30);
        assert!(fetch_back_step(moving, 0, sample, Some((room, roomy_used)), true, limit::left([roomy_used, room]), heap, at).is_none());
    }

    #[test]
    fn stale_or_missing_readings_abort_and_restart_evicted_recovery() {
        let since = Instant::now();
        let at = since + STEADY;
        let room = 8 << 30;
        let heap = HEAP[1];
        let used = room - ROOM;
        // Stale sample cannot complete grace period.
        let stale = Some(super::super::strayed::Sample { bytes: OUTSIDE, at: since, valid_since: since });
        assert!(fetch_back_step(Back::Wanted(since), 0, stale, Some((room, used)), false, 0, heap, at).is_some_and(|(s, _)| matches!(s, Back::No)));
        // Gap restarts grace period.
        let recovered = Some(super::super::strayed::Sample { bytes: OUTSIDE, at, valid_since: at - Duration::from_secs(1) });
        assert!(fetch_back_step(Back::Wanted(since), 0, recovered, Some((room, used)), false, 0, heap, at).is_some_and(|(s, _)| matches!(s, Back::Wanted(t) if t == at)));
        // Missing DXGI budget interrupts grace period.
        let fresh = Some(super::super::strayed::Sample { bytes: OUTSIDE, at, valid_since: at });
        assert!(fetch_back_step(Back::Wanted(at), 0, fresh, None, false, 0, heap, at).is_some_and(|(s, _)| matches!(s, Back::No)));
        // Continuous valid samples start recovery after STEADY.
        let sample = |t| Some(super::super::strayed::Sample { bytes: OUTSIDE, at: t, valid_since: since });
        let before = since + STEADY - Duration::from_millis(1);
        assert!(fetch_back_step(Back::Wanted(since), 0, sample(before), Some((room, used)), false, 0, heap, before).is_none());
        assert!(fetch_back_step(Back::Wanted(since), 0, sample(at), Some((room, used)), false, 0, heap, at).is_some_and(|(s, _)| matches!(s, Back::Moving(t, _) if t == at)));
        // Old recovery items are rejected when readings fail or a newer campaign begins.
        let moving = Back::Moving(since, OUTSIDE);
        let valid = Some(super::super::strayed::Sample { bytes: OUTSIDE, at: since + Duration::from_secs(1), valid_since: since });
        assert!(MoveKind::Recovery(since).valid_for(live_recovery(moving, valid, since + Duration::from_secs(1))));
        assert!(!MoveKind::Recovery(since).valid_for(live_recovery(moving, None, since + Duration::from_secs(1))));
        assert!(!MoveKind::Recovery(since).valid_for(Some(at)));
        assert!(MoveKind::Turn.valid_for(None) && MoveKind::OnlyFree.valid_for(None) && MoveKind::Fragment.valid_for(None));
        let newer = Back::Moving(at, OUTSIDE);
        assert!(finish_recovery(newer, since, at).is_none());
        assert!(finish_recovery(newer, at, at).is_some_and(|s| matches!(s, Back::Over(t, n) if t == at && n == OUTSIDE)));
    }

    #[test]
    fn compaction_preview_uses_real_holes_and_excludes_the_source() {
        let hole = |bytes| Some(Stretches::of(bytes));
        // The source owns 12 bytes. Its own empty space cannot count as a destination.
        let holes = [hole(32), hole(8), hole(4)];
        assert!(!packs(&holes, 0, &[(0, 6), (6, 6)]));
        assert!(packs(&[hole(32), hole(6), hole(6)], 0, &[(0, 6), (6, 6)]));
        assert!(!packs(&[hole(32), None, hole(4)], 0, &[(0, 8)]));
        // take() chooses the first eligible heap and then the shortest of its holes.
        let mut first = Stretches::of(12);
        let _ = first.take(4);
        let _ = first.take(2);
        first.give(0, 4);
        assert!(packs(&[hole(32), Some(first)], 0, &[(0, 4), (4, 6)]));
    }

    #[test]
    fn impossible_only_free_compaction_is_not_queued_and_lost_holes_reopen_source() {
        let Some(gpu) = Gpu::get() else { return };
        let card = Card::new(&gpu.device).unwrap();
        let heap_sz = heap_bytes(1);
        card.short.store(true, Relaxed);
        let reserve = || card.take(1, heap_sz / 8, (&Weak::new(), 0), false, None, None).unwrap().1;
        // 16 heaps filled with 1/8 slices (128 slices total), then a single 1/4 slice in heap 16.
        let places: Vec<_> = (0..128).map(|_| reserve()).collect();
        let (_, source) = card.take(1, heap_sz / 4, (&Weak::new(), 0), false, None, None).unwrap();
        assert_eq!(source.heap, 16);
        // Free 1 slice per heap (16 × 1/8 = 2 heaps free >= min_free), while every hole is only 1/8 (< 1/4 source).
        // Each heap 0..16 stays 7/8 (87.5%) used (> 3/4 max_used_quarters) so none of them is a compaction candidate.
        places.into_iter().step_by(8).for_each(|p| card.give(p));
        card.weigh();
        card.choose();
        assert!(lock(&card.moves).is_empty(), "there is no actual destination for the move");
        assert!(lock(&card.heaps)[1][source.heap].as_ref().unwrap().closing.is_none());

        // Now test a real destination that disappears before Worker::moves runs: source reopens immediately with 0 failures.
        let card2 = Card::new(&gpu.device).unwrap();
        card2.short.store(true, Relaxed);
        let reserve2 = || card2.take(1, heap_sz / 8, (&Weak::new(), 0), false, None, None).unwrap().1;
        let p2: Vec<_> = (0..32).map(|_| reserve2()).collect();
        let key = described(3, 2048, 1024, 1, 1, 28);
        let tex = Tex::new(&card2, &key, &tiles::layout(&key).unwrap(), 0);
        let old = tex.there().unwrap();
        assert_eq!(old.place.heap, 4);
        // Free 4 contiguous 4-slice blocks (each = heap_sz / 2 >= 8 MiB) across heaps 0..4 => 2.5 heaps free >= min_free.
        for h in 0..4 {
            for k in 0..4 {
                card2.give(p2[h * 8 + k]);
            }
        }
        card2.choose();
        assert_eq!(lock(&card2.moves).len(), 1);
        // Streaming claims all four `heap_sz / 2` destination holes after choose() before Worker::moves executes.
        for _ in 0..4 {
            let (_, p) = card2.take(1, heap_sz / 2, (&Weak::new(), 0), false, None, None).unwrap();
            assert_ne!(p.heap, old.place.heap);
        }
        Worker::default().moves(&card2);
        assert!(Arc::ptr_eq(&old, &tex.there().unwrap()));
        assert_eq!(card2.counts.failed.load(Relaxed), 0);
        assert!(lock(&card2.heaps)[1][old.place.heap].as_ref().unwrap().closing.is_none());
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn parse_new_budget_and_brand_new_pacing_behaves_correctly() {
        assert_eq!(parse_new_budget(None), None);
        assert_eq!(parse_new_budget(Some("")), None);
        for off in ["0", " 0 ", "0.0", "off", "OFF", "false", "no", "bogus"] {
            assert_eq!(parse_new_budget(Some(off)), None, "{off}");
        }
        for on in ["on", "ON", "true", "yes"] {
            assert_eq!(parse_new_budget(Some(on)), Some(Duration::from_millis(NEW_A_FRAME_MS)), "{on}");
        }
        assert_eq!(parse_new_budget(Some("2.5")), Some(Duration::from_micros(2500)));

        let Some(gpu) = Gpu::get() else { return };
        let k = described(3, 64, 64, 1, 1, 28);
        let l = tiles::layout(&k).unwrap();
        let make_card = |new_budget, in_world| {
            let mut c = Arc::try_unwrap(Card::new(&gpu.device).unwrap()).ok().expect("unique");
            c.new_budget = new_budget;
            c.in_world_override = Some(in_world);
            Arc::new(c)
        };
        let queue_many = |card: &Arc<Card>, count: u64| {
            let chunk = card.room(16, true).unwrap().0;
            for h in 0..count {
                let tex = Tex::new(card, &k, &l, 0);
                card.send(Job {
                    handle: h,
                    into: tex,
                    uploads: vec![Upload { chunk: chunk.clone(), parts: vec![(0, Default::default())], bytes: 64 }],
                    kept: None,
                    since: Instant::now(),
                });
            }
        };
        // Loading screen (in_world == false): unlimited.
        let loading = make_card(Some(Duration::from_millis(1)), false);
        queue_many(&loading, UPLOADS_PER_LIST as u64 + 10);
        let mut pace = NewPace { spent: Duration::from_secs(1), made: 500, budget: loading.new_budget(), ..NewPace::default() };
        assert_eq!(loading.next(&pace).0.len(), UPLOADS_PER_LIST + 10);

        // In-world with budget: caps batch to UPLOADS_PER_LIST, pauses when spent, urgent bypasses, frame() resumes.
        let paced = make_card(Some(Duration::from_millis(1)), true);
        queue_many(&paced, UPLOADS_PER_LIST as u64 + 10);
        pace.turn(0, Instant::now(), paced.new_budget());
        let (first, urgent) = paced.next(&pace);
        assert!(!urgent && first.len() == UPLOADS_PER_LIST);
        assert_eq!(lock(&paced.jobs).0.len(), 10);
        pace.record(Duration::from_millis(2), first.len());
        assert!(paced.next(&pace).0.is_empty());
        assert!(paced.new_paused.load(Relaxed));
        // Urgent handle bypasses pacing immediately.
        paced.first(&mut |h| h == UPLOADS_PER_LIST as u64 + 5);
        let (rushed, is_urgent) = paced.next(&pace);
        assert!(is_urgent && rushed.iter().map(|j| j.handle).collect::<Vec<_>>() == vec![UPLOADS_PER_LIST as u64 + 5]);
        // Advancing frame resets pacing and wakes worker.
        paced.frame(1);
        assert!(!paced.new_paused.load(Relaxed));
        pace.turn(1, Instant::now(), paced.new_budget());
        assert_eq!(paced.next(&pace).0.len(), 9);
    }

    /// With no room left on the card textures spill beside it into ordinary L0 memory, and return when there is room again.
    #[test]
    fn what_the_card_has_no_room_for_lies_beside_it() {
        let Some(gpu) = Gpu::get() else { return };
        struct ResetBeside;
        impl Drop for ResetBeside {
            fn drop(&mut self) {
                limit::set_beside(false);
            }
        }
        let _guard = ResetBeside;
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        lock(&card.spares).most = 0;
        let k = described(3, 1024, 1024, 1, 11, 98);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, painted) = painted(&l, 5);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let mut textures = Vec::new();
        let mut fill = |worker: &mut Worker, n: u64| {
            let t = Tex::new(&card, &k, &l, 0);
            let upload = card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
            card.send(Job { handle: n, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
            settle(&card, worker);
            textures.push(t);
        };
        let heap_sz = heap_bytes(1);
        limit::set_beside(true);
        card.left.store(i64::MAX, Relaxed);
        fill(&mut worker, 0);
        assert_eq!((card.memory().0, card.memory_beside().0), (heap_sz, 0));
        // Free stretches on the card are used first; once a new heap is needed with left == 0, it spills beside.
        card.left.store(0, Relaxed);
        (1..40).for_each(|n| fill(&mut worker, n));
        assert_eq!(card.memory().0, heap_sz);
        assert!(card.memory_beside().0 >= heap_sz, "{}", card.line());
        // Over limit: what remains on the card moves beside as well.
        card.left.store(-1, Relaxed);
        let mut until = |so: &dyn Fn() -> bool| {
            let began = Instant::now();
            while !so() && began.elapsed() < Duration::from_secs(5) {
                worker.turn(&card, &mut |_| ());
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(so(), "{}", card.line());
        };
        until(&|| card.memory().0 == 0);
        for t in &textures {
            assert_eq!(card.read(t, &l, 0).expect("read"), painted[&(0, 0)]);
        }
        // Room again: spilled textures move back into local VRAM.
        card.left.store(1 << 40, Relaxed);
        until(&|| card.memory_beside().0 == 0);
        for t in &textures {
            assert_eq!(card.read(t, &l, 0).expect("read"), painted[&(0, 0)]);
        }
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0), "{:?}", lock(&card.failures));
    }

    /// Regression test: when `left < 0` (over budget) and multiple local heaps have free holes,
    /// new allocations and evictions from a closing local heap MUST spill into `beside` (`L0`) instead of bouncing
    /// into free holes inside another local VRAM heap.
    #[test]
    fn over_budget_spills_to_beside_even_when_other_local_heaps_have_free_holes() {
        let Some(gpu) = Gpu::get() else { return };
        struct ResetBeside;
        impl Drop for ResetBeside {
            fn drop(&mut self) {
                limit::set_beside(false);
            }
        }
        let _guard = ResetBeside;
        let card = Card::new(&gpu.device).expect("a card");
        let mut worker = Worker::default();
        lock(&card.spares).most = 0;
        let k = described(3, 1024, 1024, 1, 11, 98);
        let l = tiles::layout(&k).expect("a layout");
        let (tiled, _) = painted(&l, 7);
        let read = Read { bytes: &tiled, offset: 0, image: &l, shift: 0 };
        let heap_sz = heap_bytes(1);
        limit::set_beside(true);
        card.left.store(i64::MAX, Relaxed);
        // Allocate enough textures to span 2 local VRAM heaps, then free half so BOTH local heaps have big holes.
        let mut kept = Vec::new();
        let mut n = 0u64;
        while card.memory().0 < heap_sz * 2 {
            let t = Tex::new(&card, &k, &l, 0);
            let upload = card.lay(&t, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
            card.send(Job { handle: n, into: t.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
            settle(&card, &mut worker);
            if n % 2 == 0 {
                kept.push(t);
            }
            n += 1;
        }
        assert!(card.memory().0 >= heap_sz * 2 && card.memory().1 > 0 && card.memory_beside().0 == 0);
        // Now go OVER budget (`left < 0`): next allocation must spill straight to `beside` (L0), NOT local holes!
        card.left.store(-1, Relaxed);
        let spilled = Tex::new(&card, &k, &l, 0);
        let upload = card.lay(&spilled, &read, &read.pieces((0, l.desc.mips)).0).expect("room").0;
        card.send(Job { handle: n, into: spilled.clone(), uploads: vec![upload], kept: None, since: Instant::now() });
        settle(&card, &mut worker);
        assert!(card.memory_beside().0 >= heap_sz, "over-budget allocation must go to L0 beside even with local holes: {}", card.line());
        assert_eq!((gpu.complaints(), card.counts.failed.load(Relaxed)), (Vec::new(), 0));
    }

    #[test]
    fn paces_new_activates_only_in_world_with_budget() {
        let Some(gpu) = Gpu::get() else { return };
        let mut card = Card::new(&gpu.device).expect("a card");
        let c = Arc::get_mut(&mut card).expect("unique card");
        c.new_budget = Some(Duration::from_millis(NEW_A_FRAME_MS));
        c.in_world_override = Some(false);
        assert!(!c.paces_new(), "loading screens must keep parallel eager tex.there()");
        c.in_world_override = Some(true);
        assert!(c.paces_new(), "in-world must defer tex.there() to paced worker");
        c.new_budget = None;
        assert!(!c.paces_new(), "LARP_PC_FILE_NEW_MS=0 must disable deferral");
    }

    /// Regression test (`v7.0.3`): while over budget (`left < 0`), `files_card` MUST pause `files_heat::exchange`
    /// swaps and pick the lightest local heap (`h.used`) so whole heaps drain immediately without trapping free holes.
    #[test]
    fn over_budget_pauses_heat_swaps_and_drains_lightest_local_heap_first() {
        let Some(gpu) = Gpu::get() else { return };
        struct ResetBeside;
        impl Drop for ResetBeside {
            fn drop(&mut self) {
                limit::set_beside(false);
            }
        }
        let _guard = ResetBeside;
        let card = Card::new(&gpu.device).expect("a card");
        let heap_sz = heap_bytes(1);
        card.by_heat.store(true, Relaxed);
        limit::set_beside(true);
        card.left.store(i64::MAX, Relaxed);
        let k = described(3, 1024, 1024, 1, 11, 98);
        let l = tiles::layout(&k).expect("layout");
        // Fill local heap 0 mostly with cold (far-mip) textures, and local heap 1 with 1 hot texture (lightest heap).
        let mut keep_cold = Vec::new();
        while card.memory().0 < heap_sz * 2 {
            let t = Tex::new(&card, &k, &l, 3); // cold mip 3
            let _ = t.there().expect("local");
            keep_cold.push(t);
        }
        // Create 1 extra local heap (heap 2) holding only one hottest (in_passes) texture -> high `reads`, tiny `used`.
        let hot = Tex::new(&card, &k, &l, 0);
        hot.in_passes.store(true, Relaxed);
        let hot_made = hot.there().expect("hot local");
        let hot_heap = hot_made.place.heap;
        // Spill one hot texture beside the card so `weigh()` would normally schedule `heat::exchange`.
        card.left.store(-1, Relaxed);
        let hot_beside = Tex::new(&card, &k, &l, 0);
        hot_beside.in_passes.store(true, Relaxed);
        let beside_made = hot_beside.there().expect("beside");
        assert!(lock(&card.heaps)[beside_made.place.kind][beside_made.place.heap].as_ref().unwrap().beside);
        // Under over-budget (`left < 0`), `weigh()` must NOT queue heat swaps and `choose()` must close the lightest heap.
        *lock(&card.weigh_at) = None;
        card.weigh();
        assert!(lock(&card.swaps).is_empty(), "heat exchange must pause while left < 0");
        card.choose();
        let heaps = lock(&card.heaps);
        let lightest_idx = heaps[1]
            .iter()
            .enumerate()
            .filter_map(|(i, h)| h.as_ref().filter(|h| !h.beside && h.used > 0).map(|h| (h.used, i)))
            .min()
            .unwrap()
            .1;
        assert!(heaps[1][lightest_idx].as_ref().unwrap().closing.is_some(), "expected lightest local heap {lightest_idx} (hot_heap={hot_heap}) to close first");
        drop(heaps);
        drop(keep_cold);
        drop(hot_made);
        drop(beside_made);
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn four_gb_spare_cap_stays_isolated_from_six_gb_and_wide_cards() {
        assert_eq!(spare_bytes_for(true, true), 24 << 20);
        assert_eq!(spare_bytes_for(false, true), 48 << 20);
        assert_eq!(spare_bytes_for(false, false), SPARE);
    }
}
