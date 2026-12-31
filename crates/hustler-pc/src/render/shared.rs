// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) MochaMishu / LarpSandwich Native & Hustler contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Render-graph lifetime texture aliasing (`LARP_POOL_SHARE=on|off|watch`).
//!
//! Adapted from LarpSandwich Native `render/shared.rs` (GPL-3.0-or-later).
//! Reads the engine's exact `[first_step, last_step]` render-graph lifetimes via [`crate::engine::pool`] (`+0x2473E20`),
//! places non-overlapping transient render targets & depth buffers into shared `64 MiB` D3D12 heaps via `CreatePlacedResource2`,
//! enforces exact 13-texture `LATER` exclusions for DLSS / Ray Reconstruction / Frame Gen, and coordinates
//! cross-segment ownership handoffs (`Shared::goes` -> `submit::in_front` -> `layouts::take_into_use`) so
//! hardware compression metadata (DCC/HiZ) is always discarded cleanly before reuse.
//!
//! Safety guard: automatically stands aside when async compute (`LARP_PC_BESIDE=on`) or legacy opt-in `LARP_ALIAS_POOL=1` is active.
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;

use super::let_off::{LetOff, Off};
use super::resources::{self, What};
use super::textures::Tex;
use crate::engine::pool;

/// Smaller ones keep memory of their own: many tiny entries save little VRAM.
const LEAST: u64 = 1 << 20;
/// Shared heap size (unless a single texture is larger).
const HEAP: u64 = 64 << 20;
/// Finer 32 MiB shared heap granularity on 4 GB GPUs (`< 5 GiB`) to halve Map-open overshoot (`+64 -> +32 MiB` rounding).
const HEAP_4GB: u64 = 32 << 20;
/// Large-resource alignment boundary (NVIDIA 2 MiB pages).
const PAGE: u64 = 2 << 20;
const LARGE: u64 = 8 << 20;
/// Frames an empty heap stays cached before being released.
const KEPT: u64 = 600;
const KEPT_4GB: u64 = 180;

fn heap_size() -> u64 {
    if super::card::is_4gb() { HEAP_4GB } else { HEAP }
}

fn kept_frames() -> u64 {
    if super::card::is_4gb() { KEPT_4GB } else { KEPT }
}
/// Learned late-read exceptions expire after this many starts (doubling on repeat).
const STARTS: u64 = 10;
/// Maximum persisted late-read exceptions.
const MOST: usize = 16;
/// Warn if pool pictures exceed this total and less than half are shared.
const MUCH: u64 = 1 << 30;
/// Maximum unique overlap/late-read log messages per session.
const TOLD: usize = 40;

/// Stable key for an engine pool texture across runs: `(first_step, last_step, dxgi_format)`.
type Name = (u32, u32, u32);
/// Needed beyond the frame's own steps (excluded from sharing).
const FOR_GOOD: u32 = u32::MAX;

/// Textures read after their engine last-step by DLSS, Ray Reconstruction, or Frame Generation.
const LATER: [(Name, u32); 13] = [
    // G-buffer surface smoothness / normals.
    ((40, 151, 28), FOR_GOOD),
    // Solid ray-tracing hit distance, packed words, and resolved reflection hit distance.
    ((70, 84, 34), FOR_GOOD),
    ((70, 111, 42), FOR_GOOD),
    ((75, 111, 10), FOR_GOOD),
    // Glass ray-tracing buffers.
    ((109, 111, 34), FOR_GOOD),
    ((108, 121, 42), FOR_GOOD),
    // Water ray-tracing & depth buffers.
    ((103, 103, 34), FOR_GOOD),
    ((98, 103, 42), FOR_GOOD),
    ((64, 132, 39), FOR_GOOD),
    // Motion vectors read by Frame Generation at present.
    ((3, 164, 34), FOR_GOOD),
    // Primary G-buffer surfaces and diffuse lighting roughness.
    ((40, 170, 29), FOR_GOOD),
    ((40, 166, 28), FOR_GOOD),
    ((107, 166, 17), FOR_GOOD),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    /// Tracks ownership and logs late reads without aliasing heaps.
    Watch,
    On,
}

fn mode_of(said: Option<&str>, default_on: bool) -> Mode {
    match said.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => Mode::On,
        Some("watch") => Mode::Watch,
        Some("0" | "off" | "false" | "no") => Mode::Off,
        _ if default_on => Mode::On,
        _ => Mode::Off,
    }
}

/// True when the renderer's single-queue invariant holds (`LARP_PC_BESIDE=0` and legacy `poolheap` off).
#[inline]
pub(crate) fn allowed_by_queues() -> bool {
    cfg!(test) || (crate::engine::threads::async_compute_off() && !super::poolheap::enabled())
}

/// The heap slice held by one shared texture and its live ownership flags.
pub(crate) struct Share {
    id: u32,
    object: usize,
    room: u32,
    from: u64,
    to: u64,
    name: Name,
    last: AtomicU32,
    pages: Vec<u16>,
    /// True while this texture currently owns the heap bytes; false once another texture acquired them.
    alive: AtomicBool,
    /// Texture ID that last displaced this texture's heap bytes (`0`: none yet).
    by: AtomicU32,
    /// Set once evicted to committed VRAM (in `Watch` mode or moved out).
    out: AtomicBool,
}

impl Share {
    fn steps(&self) -> [u32; 2] {
        [self.name.0, self.last.load(Relaxed)]
    }

    fn over(&self, other: &Share) -> bool {
        self.room == other.room && self.from < other.to && other.from < self.to
    }
}

/// Closed step intervals overlap.
fn meet(a: [u32; 2], b: [u32; 2]) -> bool {
    a[0] <= b[1] && b[0] <= a[1]
}

/// Sorted page lists intersect.
fn common(a: &[u16], b: &[u16]) -> bool {
    let (mut i, mut k) = (0, 0);
    while i < a.len() && k < b.len() {
        match a[i].cmp(&b[k]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => k += 1,
            std::cmp::Ordering::Equal => return true,
        }
    }
    false
}

/// Lowest aligned offset for `bytes` that does not intersect any interval in `taken`.
fn spot(size: u64, taken: &mut [(u64, u64)], bytes: u64, align: u64) -> Option<u64> {
    taken.sort_unstable();
    let mut at = 0u64;
    for &(from, to) in taken.iter() {
        if from >= at + bytes {
            break;
        }
        at = at.max(to.next_multiple_of(align));
    }
    (at + bytes <= size).then_some(at)
}

struct Room {
    number: u32,
    kind: usize,
    size: u64,
    heap: Option<ID3D12Heap>,
    there: Vec<Arc<Share>>,
    empty: u64,
}

struct Book {
    rooms: Vec<Room>,
    next: u32,
    later: HashMap<Name, u32>,
    file: Option<PathBuf>,
    off: LetOff<Name>,
    start: u64,
    too_many: bool,
    moves: Vec<(usize, u32)>,
    told: Vec<(u32, String)>,
    looked: HashSet<u32>,
}

impl Default for Book {
    fn default() -> Book {
        Book {
            rooms: Vec::new(),
            next: 0,
            later: HashMap::new(),
            file: None,
            off: LetOff::new(STARTS, MOST),
            start: 0,
            too_many: false,
            moves: Vec::new(),
            told: Vec::new(),
            looked: HashSet::new(),
        }
    }
}

// SAFETY: D3D12 heap objects are free-threaded.
unsafe impl Send for Book {}

#[derive(Default)]
struct Counts {
    placed: AtomicU64,
    given: AtomicU64,
    before: AtomicU64,
    unsaid: AtomicU64,
    late: AtomicU64,
    empty: AtomicU64,
    moved: AtomicU64,
    refused: AtomicU64,
    hardly: AtomicU32,
}

/// Manages shared placed heaps for render-graph transient textures.
pub(crate) struct Shared {
    mode: Mode,
    pairs: bool,
    mixed: bool,
    book: Mutex<Book>,
    frame: AtomicU64,
    counts: Counts,
}

/// Identifies the reader of a shared texture for late-read handling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Who {
    /// Our own pass (upscaler / Ray Reconstruction / Frame Gen).
    Ours,
    /// Read-only inspection tool.
    #[allow(dead_code)]
    Looks,
    /// Engine copy or depth test.
    Engine,
}

/// Ordered ownership events recorded by a command list for shared textures.
#[derive(Clone)]
pub(crate) enum Life {
    /// Ownership acquired inside the list (`UNDEFINED -> COMMON` discard emitted).
    Begins(Arc<Tex>),
    /// Written inside the list without an explicit prior acquire; submit prepends `take_into_use` if displaced.
    Writes(Arc<Tex>),
    /// Read inside the list without owning it yet.
    Reads(Arc<Tex>, Who),
}

impl Life {
    pub(crate) fn of(&self) -> &Arc<Tex> {
        let (Life::Begins(t) | Life::Writes(t) | Life::Reads(t, _)) = self;
        t
    }
}

/// Evaluates [`Shared::goes`] for a list's recorded [`Life`] events.
pub(crate) fn goes(lives: &[Life]) -> Vec<Arc<Tex>> {
    lives.first().and_then(|life| life.of().share.as_ref()).map(|held| held.of.goes(lives)).unwrap_or_default()
}

/// Keeps a shared texture's heap slot alive until the `Tex` is dropped.
pub(crate) struct Held {
    pub(crate) share: Arc<Share>,
    pub(crate) of: Arc<Shared>,
    /// Keeps the backing heap alive at least as long as the placed resource.
    _heap: Option<ID3D12Heap>,
}

// SAFETY: D3D12 heap references are free-threaded.
unsafe impl Send for Held {}
// SAFETY: D3D12 heap references are free-threaded.
unsafe impl Sync for Held {}

impl Held {
    /// Texture IDs currently overlapping this texture's heap byte range.
    pub(crate) fn over(&self) -> Vec<u32> {
        let book = self.of.book();
        let there = book.rooms.iter().find(|r| r.number == self.share.room).map_or(&[][..], |r| &r.there);
        there.iter().filter(|o| o.id != self.share.id && o.over(&self.share)).map(|o| o.id).collect()
    }

    /// True while this texture still shares its heap (not moved out).
    pub(crate) fn shares(&self) -> bool {
        !self.share.out.load(Relaxed)
    }

    /// Virtual byte size reserved by this texture in its shared room.
    pub(crate) fn virtual_bytes(&self) -> u64 {
        self.share.to - self.share.from
    }

    /// Releases this slot in the shared room.
    pub(crate) fn leaves(&self) {
        self.of.leaves(&self.share);
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.leaves();
    }
}

/// Placement result for [`Textures::create_among_others`].
pub(crate) struct Place {
    pub(crate) held: Held,
    pub(crate) at: Option<(ID3D12Heap, u64)>,
}

impl Shared {
    pub(crate) fn new(device: &ID3D12Device) -> Arc<Shared> {
        let said = |name: &str| std::env::var(name).ok();
        let default_on = super::card::is_nvidias() && allowed_by_queues();
        let mut mode = mode_of(said("LARP_POOL_SHARE").as_deref(), default_on);
        if mode != Mode::Off && !allowed_by_queues() {
            tracing::info!(
                "PC renderer: render-graph picture sharing stood aside (requires LARP_PC_BESIDE=0 and LARP_ALIAS_POOL=0)"
            );
            mode = Mode::Off;
        }
        let how = match mode {
            Mode::On => "share memory as the engine lays them out",
            Mode::Watch => "are looked at as if they shared memory",
            Mode::Off => "have memory of their own",
        };
        tracing::info!("PC renderer: the engine's pictures {how} (LARP_POOL_SHARE)");
        Self::with(device, mode, said("LARP_POOL_SHARE_PAIRS").is_some_and(|v| v.trim() == "1"))
    }

    pub(crate) fn with(device: &ID3D12Device, mode: Mode, pairs: bool) -> Arc<Shared> {
        let mut can = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        // SAFETY: plain feature query into a properly sized struct.
        let asked = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut can).cast(), size_of_val(&can) as u32) };
        let mixed = asked.is_ok() && can.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0;
        Arc::new(Shared { mode, pairs, mixed, book: Mutex::default(), frame: AtomicU64::new(0), counts: Counts::default() })
    }

    pub(crate) fn mode(&self) -> Mode {
        self.mode
    }

    pub(crate) fn on(&self) -> bool {
        self.mode == Mode::On
    }

    fn book(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Loads and updates persisted late-read exclusions for this game build.
    pub(crate) fn learns(&self, folder: &Path) {
        let file = folder.join(format!("pictures-kept-{}.txt", &crate::title::BUILD[..8]));
        let said = std::fs::read_to_string(&file).unwrap_or_default();
        let start = said.lines().find_map(|line| line.strip_prefix("start ")?.trim().parse().ok()).unwrap_or(0u64) + 1;
        let numbers = |line: &str| -> Option<(Name, u32, u64, u32)> {
            let all: Vec<u64> = line.split_whitespace().map(|n| n.parse().ok()).collect::<Option<_>>()?;
            let [first, last, format, until, starts, times] = all[..] else { return None };
            let of = |n: u64| u32::try_from(n).ok();
            Some(((of(first)?, of(last)?, of(format)?), of(until)?, starts, of(times)?))
        };
        let mut all: Vec<(Name, u32, u64, u32)> = Vec::new();
        for one in said.lines().filter_map(numbers).filter(|one| (start..=start + 26 * STARTS).contains(&(one.2 + 10 * STARTS))) {
            all.retain(|o| o.0 != one.0);
            all.push(one);
        }
        let mut book = self.book();
        let mut known = Vec::new();
        for &(name, until, starts, times) in all.iter().rev() {
            if starts > start && known.len() >= MOST {
                continue;
            }
            book.off.knows(name, starts, times);
            if starts > start {
                known.push((name, until));
                let last = book.later.entry(name).or_default();
                *last = until.max(*last);
            }
        }
        if !known.is_empty() {
            tracing::info!("PC renderer: {} of the engine's pictures are kept for longer, as earlier runs found out: {known:?}", known.len());
        }
        let lines: String = all.iter().map(|((a, b, c), until, starts, times)| format!("{a} {b} {c} {until} {starts} {times}\n")).collect();
        if let Err(e) = std::fs::write(&file, format!("start {start}\n{lines}")) {
            tracing::warn!("PC renderer: {}: {e}", file.display());
            return;
        }
        (book.file, book.start) = (Some(file), start);
    }

    fn learn(book: &mut Book, name: Name, until: u32) -> bool {
        let had = book.later.get(&name).copied().unwrap_or(0);
        if had >= until {
            return true;
        }
        book.later.insert(name, until);
        match book.off.lets(name, book.start) {
            Off::TooMany => {
                if !std::mem::replace(&mut book.too_many, true) {
                    tracing::warn!(
                        "PC renderer: more than {MOST} of the engine's pictures are read when their memory is another's: keeping them separate for this run only"
                    );
                }
                return false;
            }
            Off::Was | Off::For(_) => {}
        }
        let (starts, times) = book.off.of(&name).unwrap_or_default();
        if let Some(file) = &book.file {
            let write = || {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(file)?
                    .write_all(format!("{} {} {} {until} {starts} {times}\n", name.0, name.1, name.2).as_bytes())
            };
            if let Err(e) = write() {
                tracing::warn!("PC renderer: {}: {e}", file.display());
                book.file = None;
            }
        }
        true
    }

    fn needed(&self, object: usize, address: u64) -> Option<(Name, Vec<u16>)> {
        if self.mode == Mode::Off || address == 0 || !allowed_by_queues() {
            return None;
        }
        pool::all().iter().find_map(|pool| {
            let it = pool.at(address).filter(|it| it.object == object && it.bytes >= LEAST)?;
            if it.steps[0] > it.steps[1] {
                return None;
            }
            let all = pool.steps();
            if it.steps[0] <= all[0] && it.steps[1] >= all[1] {
                return None;
            }
            let mut pages = if self.pairs { pool.pages_of(it).to_vec() } else { Vec::new() };
            pages.sort_unstable();
            let Some(What::Texture { desc, .. }) = resources::what(object) else { return None };
            Some(((it.steps[0], it.steps[1], desc[8]), pages))
        })
    }

    /// True if `object` at `address` qualifies for shared placement.
    pub(crate) fn wants(&self, object: usize, address: u64) -> bool {
        self.needed(object, address).is_some()
    }

    /// Allocates a non-overlapping step-interval slot in a shared heap for `(object, address, id)`.
    pub(crate) fn place(
        self: &Arc<Self>,
        device: &ID3D12Device,
        (object, address, id): (usize, u64, u32),
        (bytes, align): (u64, u64),
        target: bool,
    ) -> Option<Place> {
        let (name, pages) = self.needed(object, address)?;
        if bytes < LEAST || bytes == u64::MAX {
            return None;
        }
        let kind = usize::from(!self.mixed && !target);
        let mut book = self.book();
        let longer = LATER.iter().find(|l| l.0 == name).map(|l| l.1).max(book.later.get(&name).copied());
        let (first, last) = (name.0, longer.map_or(name.1, |l| l.max(name.1)));
        if last == FOR_GOOD {
            return None;
        }
        let align = align.max(if bytes >= LARGE { PAGE } else { 0 }).max(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT.into());
        let apart = |o: &Share| meet(o.steps(), [first, last]) || self.pairs && !common(&o.pages, &pages);
        let found = book.rooms.iter().filter(|r| r.kind == kind).find_map(|r| {
            let mut taken: Vec<_> = r.there.iter().filter(|o| apart(o)).map(|o| (o.from, o.to)).collect();
            spot(r.size, &mut taken, bytes, align).map(|at| (r.number, at))
        });
        let (room, from) = match found {
            Some(found) => found,
            None => {
                let size = bytes.next_multiple_of(PAGE).max(heap_size());
                let heap = if !self.on() { None } else { Some(self.heap(device, size, kind)?) };
                book.next += 1;
                let number = book.next;
                book.rooms.push(Room { number, kind, size, heap, there: Vec::new(), empty: 0 });
                (number, 0)
            }
        };
        let r = book.rooms.iter_mut().find(|r| r.number == room).expect("just found or made");
        let share = Arc::new(Share {
            id,
            object,
            room,
            from,
            to: from + bytes,
            name,
            last: AtomicU32::new(last),
            pages,
            alive: AtomicBool::new(false),
            by: AtomicU32::new(0),
            out: AtomicBool::new(false),
        });
        r.there.push(share.clone());
        self.counts.placed.fetch_add(1, Relaxed);
        let heap = r.heap.clone();
        Some(Place { held: Held { share, of: self.clone(), _heap: heap.clone() }, at: heap.map(|h| (h, from)) })
    }

    fn heap(&self, device: &ID3D12Device, size: u64, kind: usize) -> Option<ID3D12Heap> {
        let only = match (self.mixed, kind) {
            (true, _) => D3D12_HEAP_FLAG_NONE,
            (_, 0) => D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES,
            _ => D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
        };
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: size,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: only | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain heap creation on live device.
        match unsafe { device.CreateHeap(&desc, &mut heap) } {
            Ok(()) if heap.is_some() => heap,
            res => {
                self.refuse(&format!("there is no heap of {} MiB: {res:?}", size >> 20));
                None
            }
        }
    }

    pub(crate) fn refuse(&self, why: &str) {
        if self.counts.refused.fetch_add(1, Relaxed) == 0 {
            tracing::warn!("PC renderer: a picture of the engine's gets memory of its own, for {why} (said once)");
        }
    }

    fn leaves(&self, share: &Share) {
        if let Some(r) = self.book().rooms.iter_mut().find(|r| r.number == share.room) {
            r.there.retain(|o| o.id != share.id);
            if r.there.is_empty() {
                r.empty = self.frame.load(Relaxed);
            }
        }
    }

    pub(crate) fn last(t: &Tex) -> Option<u32> {
        t.share.as_ref().map(|h| h.share.last.load(Relaxed))
    }

    pub(crate) fn first(t: &Tex) -> Option<u32> {
        t.share.as_ref().map(|h| h.share.name.0)
    }

    /// Extends a picture's lifetime through `last` (`u32::MAX`: beyond the frame). If that creates an overlap, schedules move-out.
    pub(crate) fn until(&self, t: &Tex, last: u32) {
        let Some(share) = t.share.as_ref().filter(|h| h.shares()).map(|h| &h.share) else { return };
        if share.last.load(Relaxed) >= last {
            return;
        }
        let mut book = self.book();
        share.last.store(last, Relaxed);
        Self::learn(&mut book, share.name, last);
        let there = book.rooms.iter().find(|r| r.number == share.room).map_or(&[][..], |r| &r.there);
        if last == FOR_GOOD || there.iter().any(|o| o.id != share.id && o.over(share) && meet(o.steps(), share.steps())) {
            self.move_out(&mut book, share);
        }
    }

    fn move_out(&self, book: &mut Book, share: &Share) {
        if self.mode == Mode::Watch {
            if !share.out.swap(true, Relaxed) {
                self.counts.moved.fetch_add(1, Relaxed);
                book.rooms.iter_mut().for_each(|r| r.there.retain(|o| o.id != share.id));
            }
        } else if !book.moves.contains(&(share.object, share.id)) {
            book.moves.push((share.object, share.id));
        }
    }

    pub(crate) fn moves(&self) -> Vec<(usize, u32)> {
        if self.mode == Mode::On { self.book().moves.clone() } else { Vec::new() }
    }

    pub(crate) fn moved(&self, id: u32, anew: bool) {
        self.book().moves.retain(|m| m.1 != id);
        self.counts.moved.fetch_add(u64::from(anew), Relaxed);
    }

    /// Called at submission time in queue order: returns textures that were displaced and need a prepended `take_into_use` discard list.
    pub(crate) fn goes(&self, lives: &[Life]) -> Vec<Arc<Tex>> {
        let mut due = Vec::new();
        let mut book = self.book();
        for (n, life) in lives.iter().enumerate() {
            let t = life.of();
            let Some(share) = t.share.as_ref().filter(|h| h.shares()).map(|h| &h.share) else { continue };
            let alive = share.alive.load(Relaxed);
            match life {
                Life::Reads(_, who) if !alive && share.by.load(Relaxed) != 0 => self.late(&mut book, t, share, who),
                Life::Reads(..) => {}
                Life::Writes(_) if alive => {}
                Life::Begins(_) | Life::Writes(_) => {
                    if matches!(life, Life::Writes(_)) {
                        self.counts.before.fetch_add(1, Relaxed);
                        due.push(t.clone());
                        let mut before = lives[..n].iter().filter_map(|l| l.of().share.as_ref()).map(|h| &h.share);
                        if let Some(o) = before.find(|o| o.id != share.id && o.over(share)) {
                            self.counts.late.fetch_add(1, Relaxed);
                            Self::tell(
                                &mut book,
                                t,
                                share,
                                o.id,
                                "a list, without a word of the engine's, writes",
                                "was used there; it has memory of its own from now on",
                                true,
                            );
                            self.for_good(&mut book, share);
                        }
                    } else {
                        self.counts.given.fetch_add(1, Relaxed);
                    }
                    share.alive.store(true, Relaxed);
                    let there = book.rooms.iter().find(|r| r.number == share.room).map_or(&[][..], |r| &r.there);
                    for o in there.iter().filter(|o| o.id != share.id && o.over(share)) {
                        o.alive.store(false, Relaxed);
                        o.by.store(share.id, Relaxed);
                    }
                }
            }
        }
        due
    }

    fn late(&self, book: &mut Book, t: &Tex, share: &Share, who: &Who) {
        let name = match who {
            Who::Looks => {
                book.looked.insert(t.id);
                return;
            }
            Who::Ours => "a step of ours",
            Who::Engine => "the engine (a copy, or a test of depth)",
        };
        let by = share.by.load(Relaxed);
        if *who == Who::Ours {
            self.counts.late.fetch_add(1, Relaxed);
            Self::tell(book, t, share, by, &format!("{name} reads"), "got its memory; it has memory of its own from now on", true);
            self.for_good(book, share);
        } else {
            self.counts.empty.fetch_add(1, Relaxed);
            Self::tell(book, t, share, by, &format!("{name} names"), "got its memory, and nothing has filled it since: so it is on the console", false);
        }
    }

    fn for_good(&self, book: &mut Book, share: &Share) {
        share.last.store(FOR_GOOD, Relaxed);
        Self::learn(book, share.name, FOR_GOOD);
        self.move_out(book, share);
    }

    fn tell(book: &mut Book, t: &Tex, share: &Share, by: u32, does: &str, and: &str, ours: bool) {
        if book.told.len() < TOLD && !book.told.iter().any(|(id, d)| *id == t.id && d == does) {
            let other = book.rooms.iter().flat_map(|r| &r.there).find(|o| o.id == by).map_or([0; 2], |o| o.steps());
            let what = format!(
                "{does} tex{} ({}x{}x{}, format {}, steps {:?}) after tex{by} (steps {other:?}) {and}",
                t.id,
                t.title.width,
                t.title.height,
                t.title.depth,
                t.format,
                share.steps()
            );
            if ours {
                tracing::warn!("PC renderer: {what}");
            } else {
                tracing::info!("PC renderer: {what}");
            }
            book.told.push((t.id, does.to_owned()));
        }
    }

    pub(crate) fn hardly(&self, there: u64) -> bool {
        if !self.on() || !allowed_by_queues() {
            return false;
        }
        let [_, shared] = self.bytes();
        if there < MUCH || shared >= there / 2 {
            self.counts.hardly.store(0, Relaxed);
            return false;
        }
        let hardly = self.counts.hardly.fetch_add(1, Relaxed) + 1;
        if hardly == 2 {
            let known = self.book().later.len();
            tracing::warn!(
                "PC renderer: hardly any of the engine's pictures share memory: {} of {} MiB; {known} are kept apart as they were read too late, {} were refused",
                shared >> 20,
                there >> 20,
                self.counts.refused.load(Relaxed)
            );
        }
        hardly >= 2
    }

    pub(crate) fn unsaid(&self) {
        self.counts.unsaid.fetch_add(1, Relaxed);
    }

    pub(crate) fn frame(&self) {
        if self.mode == Mode::Off {
            return;
        }
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        let kept = kept_frames();
        let gone: Vec<Room> = self.book().rooms.extract_if(.., |r| r.there.is_empty() && r.empty + kept <= now).collect();
        drop(gone);
    }

    /// `[heap_bytes, virtual_picture_bytes]`.
    pub(crate) fn bytes(&self) -> [u64; 2] {
        let book = self.book();
        [book.rooms.iter().map(|r| r.size).sum(), book.rooms.iter().flat_map(|r| &r.there).map(|o| o.to - o.from).sum()]
    }

    pub(crate) fn line(&self) -> String {
        if self.mode == Mode::Off {
            return String::new();
        }
        let ([heaps, pictures], rooms) = (self.bytes(), self.book().rooms.len());
        let (c, n) = (&self.counts, |v: &AtomicU64| v.load(Relaxed));
        let there: usize = self.book().rooms.iter().map(|r| r.there.len()).sum();
        format!(
            "; {} {there} of them with {} MiB {} {rooms} heaps of {} MiB: their memory became theirs {} times by the engine's word, {} in front of a list and {} without a word; {} reads of ours came too late, {} moved, {} were refused; {} times the engine named one that nothing had filled",
            if self.on() { "in shared memory" } else { "only looked at:" },
            pictures >> 20,
            if self.on() { "lie in" } else { "would lie in" },
            heaps >> 20,
            n(&c.given),
            n(&c.before),
            n(&c.unsaid),
            n(&c.late),
            n(&c.moved),
            n(&c.refused),
            n(&c.empty),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;
    use crate::render::textures::{TARGET, Textures, UNORDERED};

    #[test]
    fn spot_packs_disjoint_intervals_and_respects_alignment() {
        let mut taken = vec![(0, 8 << 20), (16 << 20, 24 << 20)];
        assert_eq!(spot(64 << 20, &mut taken, 8 << 20, 2 << 20), Some(8 << 20));
        let mut taken2 = vec![(0, 10 << 20)];
        assert_eq!(spot(64 << 20, &mut taken2, 4 << 20, 4 << 20), Some(12 << 20));
        let mut full = vec![(0, 60 << 20)];
        assert_eq!(spot(64 << 20, &mut full, 8 << 20, 2 << 20), None);
    }

    #[test]
    fn non_overlapping_step_pictures_alias_into_one_heap_on_gpu() {
        let Some(gpu) = Gpu::get() else { return };
        let _one = pool::ONE.lock().unwrap_or_else(PoisonError::into_inner);
        let shared = Shared::with(&gpu.device, Mode::On, false);
        let textures = Textures::sharing(&gpu.device, shared.clone()).expect("textures");
        let w = [3, 0, 0, 0, 1024, 0, 1024, 1 | (1 << 16), 10, 1, 0, 0, TARGET | UNORDERED, 0u32];
        let make_obj = |address: u64| {
            resources::make(resources::Of { desc: w, heap: [0; 5], flags: 0, address, _memory: None }, None)
        };
        let o1 = make_obj(0x7000_0000);
        let o2 = make_obj(0x7080_0000);
        let o3 = make_obj(0x7100_0000);
        // o1: steps [10..20], o2: steps [25..35] (disjoint from o1!), o3: steps [15..30] (overlaps both)
        pool::put(
            99,
            vec![
                (o1, 0x7000_0000, 8 << 20, [10, 20]),
                (o2, 0x7080_0000, 8 << 20, [25, 35]),
                (o3, 0x7100_0000, 8 << 20, [15, 30]),
                (0xDEAD, 0x7200_0000, 8 << 20, [0, 100]),
            ],
        );
        let t1 = textures.of(o1, &w).expect("t1");
        let t2 = textures.of(o2, &w).expect("t2");
        let t3 = textures.of(o3, &w).expect("t3");
        let s1 = t1.share.as_ref().expect("t1 shared");
        let s2 = t2.share.as_ref().expect("t2 shared");
        let s3 = t3.share.as_ref().expect("t3 shared");
        assert_eq!(s1.share.room, s2.share.room, "disjoint lifetimes share room");
        assert_eq!(s1.share.from, s2.share.from, "disjoint lifetimes alias exact same offset");
        assert!(s1.over().contains(&t2.id), "t1 reports t2 as overlapping alias");
        assert!(!s3.over().contains(&t1.id) && !s3.over().contains(&t2.id), "concurrent lifetime sits at non-overlapping offset");
        assert_eq!(t1.bytes, 0, "placed shared textures must not double-count in committed Tex.bytes");
        // Verify ownership handoff + GPU take_into_use barrier under D3D12 Debug Layer
        let due1 = goes(&[Life::Writes(t1.clone())]);
        assert_eq!(due1.len(), 1);
        let due2 = goes(&[Life::Writes(t2.clone())]);
        assert_eq!(due2.len(), 1);
        gpu.run(|list| {
            crate::render::layouts::take_into_use(list, due1.iter().map(|t| &**t));
            crate::render::layouts::take_into_use(list, due2.iter().map(|t| &**t));
        });
        assert_eq!(gpu.complaints(), Vec::<String>::new(), "D3D12 Debug Layer must accept shared take_into_use barriers");
        // Late read by Who::Ours schedules move-out
        let _ = goes(&[Life::Reads(t1.clone(), Who::Ours)]);
        assert!(shared.moves().contains(&(o1, t1.id)), "late read by our pass must schedule move-out");
        pool::put(99, Vec::new());
    }

    /// Verifies BOTH RT/DS (`FLAG_DISCARD`) and UAV-only non-RT/DS (`FLAG_NONE`) shared textures pass
    /// D3D12 Enhanced Barriers Debug Layer through `take_into_use` and intra-list `Tracker::given`/`begins`.
    #[test]
    fn shared_uav_only_and_rt_intra_list_handoff_passes_d3d12_debug_layer() {
        let Some(gpu) = Gpu::get() else { return };
        let _one = pool::ONE.lock().unwrap_or_else(PoisonError::into_inner);
        let shared = Shared::with(&gpu.device, Mode::On, false);
        let textures = Textures::sharing(&gpu.device, shared.clone()).expect("textures");
        let w_uav = [3, 0, 0, 0, 1024, 0, 1024, 1 | (1 << 16), 10, 1, 0, 0, UNORDERED, 0u32];
        let w_rt = [3, 0, 0, 0, 1024, 0, 1024, 1 | (1 << 16), 10, 1, 0, 0, TARGET, 0u32];
        let make_obj = |w: [u32; 14], address: u64| {
            resources::make(resources::Of { desc: w, heap: [0; 5], flags: 0, address, _memory: None }, None)
        };
        let u1 = make_obj(w_uav, 0x7400_0000);
        let u2 = make_obj(w_uav, 0x7480_0000);
        let r1 = make_obj(w_rt, 0x7500_0000);
        let r2 = make_obj(w_rt, 0x7580_0000);
        pool::put(
            100,
            vec![
                (u1, 0x7400_0000, 8 << 20, [5, 10]),
                (u2, 0x7480_0000, 8 << 20, [20, 25]),
                (r1, 0x7500_0000, 8 << 20, [5, 10]),
                (r2, 0x7580_0000, 8 << 20, [20, 25]),
                (0xDEAF, 0x7600_0000, 8 << 20, [0, 100]),
            ],
        );
        let tu1 = textures.of(u1, &w_uav).expect("tu1");
        let tu2 = textures.of(u2, &w_uav).expect("tu2");
        let tr1 = textures.of(r1, &w_rt).expect("tr1");
        let tr2 = textures.of(r2, &w_rt).expect("tr2");
        assert_eq!(tu1.share.as_ref().unwrap().share.from, tu2.share.as_ref().unwrap().share.from);
        assert_eq!(tr1.share.as_ref().unwrap().share.from, tr2.share.as_ref().unwrap().share.from);
        assert_eq!(tu1.flags & (TARGET | crate::render::textures::DEPTH), 0, "tu1 must be non-RT/non-DS UAV-only");
        // 1. Prepend `take_into_use` on BOTH UAV-only and RT textures
        let due = goes(&[Life::Writes(tu1.clone()), Life::Writes(tr1.clone())]);
        assert_eq!(due.len(), 2);
        // 2. Intra-list handoff via `Tracker::given` (`Layout::Nothing`) -> `state(Written)` / `bind(Target)` -> handoff to aliasing peer
        let mut tracker = crate::render::layouts::Tracker::default();
        let whole_u1 = crate::render::layouts::Range::whole(&tu1);
        let whole_u2 = crate::render::layouts::Range::whole(&tu2);
        let whole_r1 = crate::render::layouts::Range::whole(&tr1);
        let whole_r2 = crate::render::layouts::Range::whole(&tr2);
        gpu.run(|list| {
            crate::render::layouts::take_into_use(list, due.iter().map(|t| &**t));
            tracker.enter();
            tracker.given(&tu1, whole_u1);
            tracker.state(&tu1, whole_u1, true, true);
            tracker.given(&tr1, whole_r1);
            tracker.bind(&[crate::render::layouts::Bound {
                tex: tr1.clone(),
                range: whole_r1,
                layout: crate::render::layouts::Layout::Target,
            }]);
            tracker.emit(list);
            // Aliasing peers take over mid-list
            tracker.given(&tu2, whole_u2);
            tracker.state(&tu2, whole_u2, true, true);
            tracker.given(&tr2, whole_r2);
            tracker.bind(&[crate::render::layouts::Bound {
                tex: tr2.clone(),
                range: whole_r2,
                layout: crate::render::layouts::Layout::Target,
            }]);
            tracker.emit(list);
            tracker.leave();
            tracker.emit(list);
        });
        assert_eq!(
            gpu.complaints(),
            Vec::<String>::new(),
            "D3D12 Debug Layer must accept both UAV-only (FLAG_NONE) and RT (FLAG_DISCARD) shared barriers"
        );
        pool::put(100, Vec::new());
    }

    #[test]
    fn wrap_around_step_range_is_excluded_from_shared_pool() {
        let Some(gpu) = Gpu::get() else { return };
        let _one = pool::ONE.lock().unwrap_or_else(PoisonError::into_inner);
        let shared = Shared::with(&gpu.device, Mode::On, false);
        let w = [3, 0, 0, 0, 1024, 0, 512, 1 | (1 << 16), 28, 1, 0, 0, TARGET | UNORDERED, 0u32];
        let o_wrap = resources::make(resources::Of { desc: w, heap: [0; 5], flags: 0, address: 0x7700_0000, _memory: None }, None);
        let o_ok = resources::make(resources::Of { desc: w, heap: [0; 5], flags: 0, address: 0x7740_0000, _memory: None }, None);
        pool::put(
            101,
            vec![
                (o_wrap, 0x7700_0000, 4 << 20, [165, 10]),
                (o_ok, 0x7740_0000, 4 << 20, [20, 30]),
                (0xDEB1, 0x7780_0000, 4 << 20, [0, 170]),
            ],
        );
        assert!(!shared.wants(o_wrap, 0x7700_0000), "wrap-around steps [165, 10] must never enter SharedPool");
        assert!(shared.wants(o_ok, 0x7740_0000), "normal transient steps [20, 30] qualify for SharedPool");
        pool::put(101, Vec::new());
    }
}
