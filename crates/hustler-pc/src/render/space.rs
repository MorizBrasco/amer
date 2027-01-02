// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The title's address space on the card (`docs/PC_RENDER.md`, "Memory").
//!
//! The engine keeps one kind of address for the processor and the graphics chip, does arithmetic on it and stores it in views, tables and
//! root arguments. So the card gets the same space: reserved buffers ("windows") over every address the title can have ([`SPAN`]). A window
//! begins every [`STEP`] and is twice as long, so whatever begins in one and is no longer than a step ends in it; the byte at title address
//! `a` is byte `a % STEP` of window `a / STEP`. Turning an address into the card's is one table entry and one addition.
//!
//! (One buffer over all of it would do without the table, and shaders and address writes take it, but the driver of the card this was
//! written on cuts the offsets of copy commands to 32 bits: a copy from 5 GiB read what lies at 1 GiB. No offset here passes 32 bits.)
//!
//! Card memory stands behind the parts that hold buffers, [`GRANULE`] by granule (the pages the engine's streaming allocator works in),
//! from the first time a buffer lies there ([`Space::hold`]) to a few frames after the last one there went ([`Space::let_go`]). It is
//! memory of the card that the processor writes in place (an upload heap on the card, "resizable BAR"), in heaps of [`HEAP`] bytes that go
//! back to the card some seconds after the last buffer in them went (a thread makes them ahead and lets them go, [`Space::work`]): what the
//! engine writes for the
//! card is copied there once, at the end of its write window, with no staging, no copy list and no order between queues to keep. That is
//! right for the reason it was right on the console: the engine never writes what a list in flight still reads. The engine's block for a
//! frame's small things is that memory itself as far as the engine only writes there ([`Space::arena`]): nothing of it is copied. What it
//! reads there too is ordinary memory, with a copy on the card ([`super::cached`]).
//!
//! What processor and card both use at any time (results the processor reads, memory it writes with no window around it) is the title's own
//! memory on the card too: a buffer of ours lies over it in place ([`Space::show`]), so both see each other's writes as on the console. The
//! card reaches it over the bus, which is for small things. (The driver takes such memory for buffers of their own and not for the windows'
//! tiles; so an address in it leads to the buffer over it.) The title's heaps are sections of Windows', which are opened whole and by their
//! handles: opening memory by its address loses what others write there meanwhile ([`crate::system::pieces`]). But only the granules somebody
//! asked for are the title's from then on, and who asked is kept ([`Wants`]): where nobody needs that memory (any more), a buffer that does not
//! either gets the card's instead ([`Space::hold`]). Else the engine's largest buffers would end up behind the bus, one after the other.
//!
//! The finished programs name constants by a short address, below 2 GiB ([`SHORT`]). Constants that lie higher get a second address there
//! that shows the same memory ([`Space::short`]): addresses nobody else is given, because we take them from the process first. What is
//! shown in place has none, however low it lies: constants there (the engine writes a draw's into heaps of the frame's in its own memory) are
//! copied into memory of ours that has ([`Space::near`]).
//!
//! The card counts a typed view's texels from its buffer's beginning. Texels of three floats begin on any four bytes of the game's buffers,
//! and a window's beginning is no multiple of 12. So the windows can begin one or two granules earlier as well ([`Space::on_twelve`]): a
//! granule is 4 bytes more than a multiple of 12, and one of the three fits.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Memory::*;
use windows::core::{HSTRING, Interface};

use super::cached::Cached;
use super::card;
use super::files;
use super::mapper::{Mapper, Row};
use super::slow::{self, On};
use super::views::Mapped;
use crate::d3d::err;
use crate::system::pieces;

#[path = "space_turns.rs"]
mod turns;
#[path = "space_compact.rs"]
mod compact;

/// Title addresses lie below this, as all of a program's do. (The title's own heaps lie where Windows puts them: terabytes up.)
pub(crate) const SPAN: u64 = 1 << 47;
/// How far apart the windows begin, and the longest thing that surely lies in one.
pub(crate) const STEP: u64 = 2 << 30;
/// How much is given memory at a time: a tile of the card's.
pub(crate) const GRANULE: u64 = 64 << 10;
/// How many bytes of a granule have one bit in [`Part::by_card`].
const BIT: u64 = GRANULE / 64;
/// Granules between the beginnings of two windows.
const PER: u64 = STEP / GRANULE;
/// The size of a heap whose granules are dealt out one by one. Small: one granule in use keeps all of it. And it costs no more: memory of the
/// card that the processor sees takes 0.35 ms to make for each MiB and 0.25 ms to give back, in heaps of whatever size.
/// Gate 4 RTX 4050 silicon bench + 4 GB live verification: `2 MiB` on `<= 6,800 MiB` cards (both 4 GB & 6 GB)
/// cuts empty-tile slack `-19.2%` & enables empty-heap return (`heaps_gone`) for only `+0.02 ms/frame` (+0.37 us/map),
/// whereas `1 MiB` regresses mapping overhead +3.85x (`166 us/map`) and heap churn +4.7x (`469 went back`) on 4 GB.
const HEAP: u64 = 4 << 20;
const HEAP_TIGHT: u64 = 2 << 20;
/// Frames such a heap stays with nothing in it (Ducky Build VRAM Optimizer: 120 frames ≈ 2-3s; 60 on 4/6 GB cards).
const KEPT: u64 = 120;
const KEPT_TIGHT: u64 = 60;
/// With fewer free granules than this, heaps are made ahead of need ...
/// On tight cards, `LOW_TIGHT` (`8 MiB` = `4 * HEAP_TIGHT`) matches `SPARE_TIGHT` (`4` heaps) so idle heaps never ping-pong.
const LOW: usize = (32 << 20) / GRANULE as usize;
const LOW_TIGHT: usize = (8 << 20) / GRANULE as usize;
/// ... and so many heaps with nothing in them stay for good (8 heaps = 32 MiB; 4 heaps = 8 MiB on 4/6 GB cards).
const SPARE: usize = 8;
const SPARE_TIGHT: usize = 4;
/// The most blocks of the title's memory that the card is shown.
const SHOWS: usize = 4096;
/// How much is taken at the most until two kinds of memory lie in a row.
const TRIED: u64 = 3 << 30;
/// Frames after which no list reads what was let go any more.
const FRAMES: u64 = 6;
/// In [`Part::shown_at`]: nobody needs the title's own memory there (any more).
const LOOSE: u16 = 1 << 15;
/// Likewise: nobody but those who had an address alone ([`Wants::Always`]). A buffer of the card's may take the place of either.
const NAMED: u16 = 1 << 14;
/// What is left of it is the block's number and one.
const BLOCK: u16 = NAMED - 1;
/// Addresses below this have the short form.
pub(crate) const SHORT: u64 = 0x7fff_0000;
/// `MEM_TOP_DOWN`: from the highest free addresses on (low ones are what the title gets for its own 32-bit requests).
const MEM_TOP_DOWN: u32 = 0x10_0000;
/// How much of them we ask for, the first that is to be had.
const SECOND: [u64; 5] = [1 << 30, 768 << 20, 512 << 20, 256 << 20, 128 << 20];

/// Memory of the card that the processor writes in place.
const UPLOAD: D3D12_HEAP_PROPERTIES = D3D12_HEAP_PROPERTIES {
    Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
    CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
    MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
    CreationNodeMask: 0,
    VisibleNodeMask: 0,
};

struct Heap {
    heap: ID3D12Heap,
    /// Kept: its mapping is where the processor writes.
    _whole: ID3D12Resource,
    cpu: usize,
    /// True only for cold-spilled system RAM (`D3D12_MEMORY_POOL_L0`) heaps, tracked separately from VRAM `counts.heaps`.
    l0: bool,
}

/// A heap by its number.
struct Tiles {
    /// (Gone when nothing was in it for a while.)
    heap: Option<Heap>,
    /// How many of its tiles are dealt out (including tiles currently retiring after compaction).
    used: u32,
    /// Segregated pool class (`true` for streamed pool addresses, `false` for static/engine addresses)
    /// so permanent static buffers never pin ephemeral streamed heaps.
    streamed: bool,
    /// True when this heap resides in system RAM (`D3D12_MEMORY_POOL_L0`) for cold streamed buffer spilling.
    /// Strictly segregated into `Backing::l0_free` so brand-new allocations never land in `L0`.
    l0: bool,
    /// True while cold compaction is draining this heap (excluded from `Backing::free`).
    draining: bool,
    /// Bitmask of tiles currently waiting in `Backing::retiring` after being relocated elsewhere.
    retiring_mask: u64,
    /// Reverse map from physical tile index -> active granule `g` (empty for `Tiles::whole`).
    granules: Vec<Option<u64>>,
    /// For each tile the places in the windows it was mapped to; some show another one by now. None for a heap that is somebody's as a whole:
    /// that stays for good.
    shows: Vec<Vec<Place>>,
}

impl Tiles {
    fn whole(heap: Heap) -> Tiles {
        Tiles { heap: Some(heap), used: 0, streamed: false, l0: false, draining: false, retiring_mask: 0, granules: Vec::new(), shows: Vec::new() }
    }
    fn dealt(heap: Heap, heap_bytes: u64, streamed: bool) -> Tiles {
        let count = (heap_bytes / GRANULE) as usize;
        Tiles { heap: Some(heap), used: 0, streamed, l0: false, draining: false, retiring_mask: 0, granules: vec![None; count], shows: vec![Vec::new(); count] }
    }
    fn dealt_l0(heap: Heap, heap_bytes: u64) -> Tiles {
        debug_assert!(heap.l0);
        let count = (heap_bytes / GRANULE) as usize;
        Tiles { heap: Some(heap), used: 0, streamed: true, l0: true, draining: false, retiring_mask: 0, granules: vec![None; count], shows: vec![Vec::new(); count] }
    }
    fn there(&self) -> &Heap {
        self.heap.as_ref().expect("a heap something lies in is there")
    }
}

/// A granule of a window: its step, how many granules the window begins earlier, and the number in it.
type Place = (u32, u8, u32);

/// A reserved range of low (`< SHORT`) virtual addresses waiting for lazy physical heap backing ([`Space::reserve_near`] / [`Space::back_near`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct Near {
    short: u64,
    count: u32,
}

/// The block the engine writes its frames' data into, in one piece for the processor: the arena, and the frame heaps behind it.
struct Arena {
    /// Where the processor sees it.
    cpu: u64,
    /// Its title address, and its length.
    address: u64,
    len: u64,
    /// How much from its beginning on holds constants, and the address of that below [`SHORT`] (0: none).
    named: u64,
    short: u64,
    /// How much from its beginning on is memory of the card, which the processor writes in place.
    on_card: u64,
    /// The rest, which the processor reads too.
    cached: Option<Cached>,
}

/// Second addresses, below [`SHORT`].
struct Second {
    /// Our stretch of addresses: its beginning and its granules, and how many were ever used.
    from: u64,
    granules: u32,
    used: u32,
    /// The first of them for some granules in a row (the first one's number and how many).
    of: HashMap<(u64, u32), u32>,
    /// All of them that show a granule.
    at: HashMap<u64, Vec<u32>>,
    /// Free again, by how many in a row.
    free: HashMap<u32, Vec<u32>>,
}

/// O(1) 64-bit mask tile sub-allocator (supporting 1 MiB / 16-tile, 2 MiB / 32-tile, and 4 MiB / 64-tile heaps)
/// packing into the fullest partially-used heap first (PR #161 / Prosecco `poolheap`, GPL-3.0-or-later)
/// so sparse heaps drain completely instead of stranding single 64 KiB tiles across many otherwise-idle heaps.
struct TilePool {
    /// Heaps bucketed by `free_count - 1` (`0`: 1 free — fullest; `tiles_per_heap - 1`: empty stock).
    by_free: Vec<BTreeSet<u32>>,
    masks: Vec<u64>,
    full_mask: u64,
    len: usize,
}

impl TilePool {
    fn new(tiles_per_heap: usize) -> Self {
        assert!(tiles_per_heap > 0 && tiles_per_heap <= u64::BITS as usize, "invalid tiles_per_heap={tiles_per_heap}");
        let full_mask = if tiles_per_heap == u64::BITS as usize { u64::MAX } else { (1u64 << tiles_per_heap) - 1 };
        Self {
            by_free: (0..tiles_per_heap).map(|_| BTreeSet::new()).collect(),
            masks: Vec::new(),
            full_mask,
            len: 0,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn ensure(&mut self, heap: u32) {
        let idx = heap as usize;
        if idx >= self.masks.len() {
            self.masks.resize(idx + 1, 0);
        }
    }

    fn insert(&mut self, (heap, tile): (u32, u32)) -> bool {
        debug_assert!((tile as usize) < self.by_free.len());
        self.ensure(heap);
        let bit = 1u64 << tile;
        let old = self.masks[heap as usize];
        if old & bit != 0 {
            return false;
        }
        if old != 0 {
            self.by_free[old.count_ones() as usize - 1].remove(&heap);
        }
        let next = old | bit;
        self.masks[heap as usize] = next;
        self.by_free[next.count_ones() as usize - 1].insert(heap);
        self.len += 1;
        true
    }

    fn deal_heap(&mut self, heap: u32) {
        self.ensure(heap);
        let old = self.masks[heap as usize];
        if old != 0 {
            let count = old.count_ones() as usize;
            self.by_free[count - 1].remove(&heap);
            self.len -= count;
        }
        let n = self.by_free.len();
        self.masks[heap as usize] = self.full_mask;
        self.by_free[n - 1].insert(heap);
        self.len += n;
    }

    fn drop_heap(&mut self, heap: u32) {
        if let Some(mask) = self.masks.get_mut(heap as usize)
            && *mask != 0
        {
            let count = mask.count_ones() as usize;
            self.by_free[count - 1].remove(&heap);
            self.len -= count;
            *mask = 0;
        }
    }

    fn pop_fullest(&mut self) -> Option<(u32, u32)> {
        let bucket = self.by_free.iter().position(|set| !set.is_empty())?;
        let &heap = self.by_free[bucket].first()?;
        self.by_free[bucket].remove(&heap);
        let old = self.masks[heap as usize];
        let tile = old.trailing_zeros();
        let next = old & !(1u64 << tile);
        self.masks[heap as usize] = next;
        if next != 0 {
            self.by_free[bucket - 1].insert(heap);
        }
        self.len -= 1;
        Some((heap, tile))
    }

    fn free_count_except(&self, excluded: u32) -> usize {
        let own = self.masks.get(excluded as usize).map_or(0, |m| m.count_ones() as usize);
        self.len.saturating_sub(own)
    }

    fn pop_fullest_except(&mut self, excluded: u32) -> Option<(u32, u32)> {
        for bucket in 0..self.by_free.len() {
            let Some(&heap) = self.by_free[bucket].iter().find(|&&h| h != excluded) else {
                continue;
            };
            self.by_free[bucket].remove(&heap);
            let old = self.masks[heap as usize];
            let tile = old.trailing_zeros();
            let next = old & !(1u64 << tile);
            self.masks[heap as usize] = next;
            if next != 0 {
                self.by_free[bucket - 1].insert(heap);
            }
            self.len -= 1;
            return Some((heap, tile));
        }
        None
    }

    fn restore_heap_tiles(&mut self, heap: u32, free_mask: u64) {
        self.drop_heap(heap);
        let mask = free_mask & self.full_mask;
        if mask == 0 {
            return;
        }
        self.ensure(heap);
        let count = mask.count_ones() as usize;
        self.masks[heap as usize] = mask;
        self.by_free[count - 1].insert(heap);
        self.len += count;
    }
}

struct Backing {
    second: Option<Second>,
    heaps: Vec<Tiles>,
    /// Numbers of heaps that are gone.
    vacant: BTreeSet<u32>,
    /// Heaps whose last granule went, in which frame and when.
    empty: VecDeque<(u64, u32, Instant)>,
    /// Heaps nothing leads to any more once the queue has come so far.
    gone: VecDeque<(u64, Heap)>,
    /// What each place in the windows shows that was ever mapped: heap and tile.
    shown: HashMap<Place, (u32, u32)>,
    /// Tiles with nothing in them: packed fullest-heap-first, segregated by class `[static, streamed]`.
    free: [TilePool; 2],
    /// Free tiles inside cold-spill system RAM (`L0`) heaps — strictly isolated from VRAM `free[0..2]`.
    l0_free: TilePool,
    /// Where each granule's memory lies.
    places: HashMap<u64, (u32, u32)>,
    /// How many hold each granule that somebody holds.
    held: HashMap<u64, u32>,
    /// How many need the title's own memory in each granule that somebody needs it in ([`Wants`]).
    meant: HashMap<u64, Meant>,
    /// Granules the last holder left, and in which frame.
    leaving: VecDeque<(u64, u64)>,
    /// In which frame each of those was left the last time.
    left: HashMap<u64, u64>,
    /// Granules populated by [`Space::copy_for_now`] (not owned by a real buffer) that must be re-copied on reuse.
    copied: BTreeSet<u64>,
    /// Source tiles relocated by cold compaction, kept pinned until `frame + FRAMES` AND `mapper.done() >= sent`.
    retiring: VecDeque<(u64, u64, u32, u32)>,
    /// Tiles shared across non-overlapping render-graph buffer lifetimes (`space_turns.rs`).
    turns: turns::Turns,
}

/// Who needs the title's own memory in a granule.
#[derive(Default)]
struct Meant {
    /// How many buffers that processor and card both use lie in it.
    buffers: u32,
    named: Option<Named>,
}

/// Bytes of a granule that were named by an address alone.
struct Named {
    who: &'static str,
    /// The first of them in the granule, and the one behind the last.
    from: u32,
    to: u32,
    /// The frame it began in.
    frame: u64,
}

/// Why somebody has the title's own memory shown in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wants {
    /// Somebody (by this name) has only an address, of which nobody said what lies there: processor and card both use it, until a buffer of the
    /// card's alone is announced over it.
    Always(&'static str),
    /// A buffer that both use lies there, until [`Space::no_longer`].
    Buffer,
    /// Nobody said what lies there. A buffer may, soon.
    Perhaps,
}

/// `LARP_PC_RENDER_SPACE=1`: the log has every address that is named without a buffer, and every buffer that lies with others.
fn says() -> bool {
    static SAYS: OnceLock<bool> = OnceLock::new();
    *SAYS.get_or_init(|| std::env::var_os("LARP_PC_RENDER_SPACE").is_some_and(|v| v == "1"))
}

/// Tiles in a row, in a window and in a heap.
#[derive(Clone, Copy)]
struct Run {
    window: u64,
    /// The window begins so many granules before its step (nearly always none).
    earlier: u32,
    to: u32,
    heap: u32,
    from: u32,
    tiles: u32,
}

/// Tiles to be mapped, those in a row as one.
#[derive(Default)]
struct Runs(Vec<Run>);

impl Runs {
    fn add(&mut self, window: u64, earlier: u32, to: u32, (heap, from): (u32, u32)) {
        match self.0.last_mut() {
            Some(r) if (r.window, r.earlier, r.heap) == (window, earlier, heap) && r.to + r.tiles == to && r.from + r.tiles == from => r.tiles += 1,
            _ => self.0.push(Run { window, earlier, to, heap, from, tiles: 1 }),
        }
    }
}

struct Window {
    resource: ID3D12Resource,
    va: u64,
}

/// What is known of the granules from one window's beginning to the next one's. Made when the first of them is used.
struct Part {
    window: OnceLock<Window>,
    /// The same that begin one and two granules earlier, for views of 12-byte texels.
    earlier: [OnceLock<Window>; 2],
    /// In which of those each granule is shown: its own step's (bits 0 and 1), the step's before (bits 2 and 3). It stays so when its memory
    /// goes: the next one's is shown there too.
    in_earlier: Box<[AtomicU8]>,
    /// The processor's address of the memory behind each granule (0: none yet, or not yet mapped in the granule's own window).
    granules: Box<[AtomicUsize]>,
    /// Whether the window before the granule's own has it too (in its second half: something that crosses the seam lies there).
    also_before: Box<[AtomicBool]>,
    /// For each granule the block of the title's own memory that stands for it (its number and one, and [`LOOSE`] or [`NAMED`]; 0: none).
    shown_at: Box<[AtomicU16]>,
    /// How often each granule was written, or got other memory.
    written: Box<[AtomicU32]>,
    /// How often each granule got other memory.
    given: Box<[AtomicU32]>,
    /// A bit for each [`BIT`] of each granule that the card may write itself since the granule got its memory ([`Space::card_writes`]).
    by_card: Box<[AtomicU64]>,
    /// The second address of each granule for itself, as [`Second::of`] has it (its number and one; 0: none).
    second: Box<[AtomicU32]>,
}

/// A buffer over a block of the title's own memory.
struct Shown {
    resource: ID3D12Resource,
    va: u64,
    from: u64,
    to: u64,
    /// The same without its first granule, and without the first two, for views of 12-byte texels.
    later: [OnceLock<ID3D12Resource>; 2],
    heap: ID3D12Heap,
    flags: D3D12_RESOURCE_FLAGS,
}

/// See the module.
pub(crate) struct Space {
    device: ID3D12Device,
    /// One for every [`STEP`] of the span.
    parts: Box<[OnceLock<Box<Part>>]>,
    shown: Box<[OnceLock<Shown>]>,
    backing: Mutex<Backing>,
    /// Guards CPU `read()`/`write()` against pointer swaps during compaction commit (read-shared on hot path, write-locked < 5 us on commit).
    /// Lock ordering: always acquire `backing` BEFORE `io_lock`; `write()`/`read()` never acquire `backing` while holding `io_lock`.
    io_lock: RwLock<()>,
    copied_granules: AtomicUsize,
    mapper: Arc<Mapper>,
    /// Somebody is in [`Space::work`], and is to look at the books.
    worker: AtomicBool,
    called: Condvar,
    /// Where the stretch of second addresses begins (0: there is none).
    second_from: u64,
    frame: AtomicU64,
    arena: OnceLock<Arena>,
    /// Per-instance pool parameters (tight 2 MiB / 2 spare / 8 MiB low / 60 kept on `<= 6,800 MiB` cards; stock on `8 GB+` & tests).
    heap_bytes: u64,
    kept_frames: u64,
    low_tiles: usize,
    spare_heaps: usize,
    /// True when render-graph buffer turn-sharing (`space_turns.rs`) is active.
    takes_turns: AtomicBool,
    compact: compact::State,
    pub(crate) counts: Counts,
}

/// Since the start.
#[derive(Default)]
pub(crate) struct Counts {
    pub(crate) backed: AtomicU64,
    pub(crate) given_back: AtomicU64,
    /// Bytes in heaps now, and at the most.
    pub(crate) heaps: AtomicU64,
    pub(crate) heaps_most: AtomicU64,
    pub(crate) heaps_gone: AtomicU64,
    /// Bytes in cold-spill system RAM (`L0`) heaps now, peak, and released.
    pub(crate) l0_heaps: AtomicU64,
    pub(crate) l0_heaps_most: AtomicU64,
    pub(crate) l0_heaps_gone: AtomicU64,
    /// Heaps made ahead, and by whoever needed one at once.
    pub(crate) ahead: AtomicU64,
    pub(crate) at_once: AtomicU64,
    pub(crate) mappings: AtomicU64,
    pub(crate) mapping_us: AtomicU64,
    /// Granules a second window has too.
    pub(crate) over_seams: AtomicU64,
    pub(crate) writes: AtomicU64,
    pub(crate) written: AtomicU64,
    /// Addresses that lie past the span (nothing was done for them).
    pub(crate) outside: AtomicU64,
    /// Blocks of the title's own memory shown to the card, their bytes, and requests that did not work.
    pub(crate) shows: AtomicU64,
    pub(crate) shown: AtomicU64,
    pub(crate) not_shown: AtomicU64,
    /// Granules shown in place that got memory of the card instead.
    pub(crate) instead: AtomicU64,
    /// Buffers of the card's alone that lie in the title's own memory, because something needs that in the same 64 KiB.
    pub(crate) with_others: AtomicU64,
    /// Those of them that begin in the card's memory and end in the title's.
    in_two: AtomicU64,
    /// Blocks that came from somewhere else than the title's heaps.
    pub(crate) by_address: AtomicU64,
    /// Granules with a second address now, and constants that got none.
    pub(crate) second: AtomicU64,
    pub(crate) no_second: AtomicU64,
    /// Granules seen from a window that begins earlier.
    pub(crate) earlier: AtomicU64,
}

// SAFETY: D3D12 objects are free-threaded; the rest is atomics and a mutex.
unsafe impl Send for Space {}
// SAFETY: as above.
unsafe impl Sync for Space {}

/// Whether [`Taken::around`] guards [`Space::in_a_row`] against other threads/driver mappings splitting the two frame-data heaps.
/// Default ON (`LARP_SURE_ROW=0` restores legacy luck-based probing, which falls back to PCIe RAM in ~1 of 6 boots).
fn sure_row_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_SURE_ROW")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// Virtual address reservations held briefly while [`Space::in_a_row`] maps two contiguous heaps (Polka `f4d6258`).
struct Taken(Vec<usize>);

impl Taken {
    /// Reserves a contiguous `whole`-byte slot and plugs preceding holes `>= part` while leaving small `part/2` combs
    /// in front so concurrent allocations from other threads or the driver do not wedge between the two frame-data heaps.
    fn around(whole: u64, part: u64) -> Taken {
        const HOLES: usize = 8;
        // SAFETY: plain `MEM_RESERVE` reservations, all released before returning or in `Drop`.
        let reserve = |bytes: u64| unsafe { VirtualAlloc(None, bytes as usize, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        let comb: Vec<usize> = (0..2 * HOLES).map(|_| reserve(part / 2 & !(GRANULE - 1))).filter(|at| *at != 0).collect();
        let room = Taken(vec![reserve(whole)]);
        let mut taken = Taken(Vec::new());
        while room.0[0] != 0 && taken.0.len() < 4096 {
            let at = reserve(part);
            if at == 0 {
                break;
            }
            if at > room.0[0] {
                drop(Taken(vec![at]));
                break;
            }
            taken.0.push(at);
        }
        let (mut holes, mut apart) = (Taken(Vec::new()), true);
        for at in comb {
            if apart { taken.0.push(at) } else { holes.0.push(at) }
            apart = !apart;
        }
        drop((holes, room));
        taken
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        for at in self.0.iter().filter(|at| **at != 0) {
            // SAFETY: whole `MEM_RESERVE` reservations owned exclusively by this `Taken`.
            if let Err(e) = unsafe { VirtualFree(*at as *mut _, 0, MEM_RELEASE) } {
                tracing::warn!("PC renderer: a hole between addresses could not be given back: {e}");
            }
        }
    }
}

pub(super) fn buffer_desc(bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
    }
}

/// Takes a stretch of low addresses out of the process: nobody else is given them as long as it lives.
fn second() -> Option<Second> {
    let make = |at: u64, bytes: u64| Second { from: at, granules: (bytes / GRANULE) as u32, used: 0, of: HashMap::new(), at: HashMap::new(), free: HashMap::new() };
    for bytes in SECOND {
        let mut within =
            MEM_ADDRESS_REQUIREMENTS { LowestStartingAddress: (256 << 20) as *mut _, HighestEndingAddress: (SHORT - 1) as *mut _, Alignment: 0 };
        let mut parameter = MEM_EXTENDED_PARAMETER::default();
        parameter.Anonymous1._bitfield = MemExtendedParameterAddressRequirements.0 as u64;
        parameter.Anonymous2.Pointer = (&raw mut within).cast();
        // SAFETY: a plain reservation; the parameters live for the call.
        let at = unsafe { VirtualAlloc2(None, None, bytes as usize, MEM_RESERVE | VIRTUAL_ALLOCATION_TYPE(MEM_TOP_DOWN), PAGE_NOACCESS.0, Some(&mut [parameter])) } as u64;
        if at != 0 {
            return Some(make(at, bytes));
        }
    }
    // Fallback when VirtualAlloc2 top-down fails (e.g. forced ASLR or overlays in low 2 GiB): scan with VirtualQuery.
    let mut regions: Vec<(u64, u64)> = Vec::new();
    let mut addr = 0x1_0000u64;
    while addr < SHORT {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: query of our own address space.
        if unsafe { VirtualQuery(Some(addr as *const core::ffi::c_void), &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            break;
        }
        let base = info.BaseAddress as u64;
        let size = info.RegionSize as u64;
        let lo = base.max(0x1_0000);
        let hi = base.saturating_add(size).min(SHORT);
        if hi > lo && info.State == MEM_FREE {
            regions.push((lo, hi - lo));
        }
        let next = base.saturating_add(size);
        if next <= addr {
            break;
        }
        addr = next;
    }
    regions.sort_by_key(|&(base, _)| std::cmp::Reverse(base));
    for &bytes in SECOND.iter().chain(&[96 << 20, 64 << 20, 48 << 20, 32 << 20, 16 << 20]) {
        for &(lo, size) in &regions {
            if size < bytes {
                continue;
            }
            let start = (lo + size - bytes) & !0xFFFFu64;
            if start < lo {
                continue;
            }
            // SAFETY: reserving a region VirtualQuery reported as MEM_FREE.
            let at = unsafe { VirtualAlloc(Some(start as *const core::ffi::c_void), bytes as usize, MEM_RESERVE, PAGE_NOACCESS) } as u64;
            if at != 0 && at >= 0x1_0000 && at.saturating_add(bytes) <= SHORT {
                tracing::info!(mib = bytes >> 20, from = format!("{at:#x}"), "PC renderer: low addresses reserved via VirtualQuery fallback");
                return Some(make(at, bytes));
            }
            if at != 0 {
                // SAFETY: we just reserved it.
                let _ = unsafe { VirtualFree(at as *mut core::ffi::c_void, 0, MEM_RELEASE) };
            }
        }
    }
    None
}

impl Drop for Space {
    fn drop(&mut self) {
        self.mapper.settle();
    }
}

impl Drop for Second {
    fn drop(&mut self) {
        // SAFETY: our own reservation, with nothing committed in it.
        let _ = unsafe { VirtualFree(self.from as *mut _, 0, MEM_RELEASE) };
    }
}

impl Second {
    /// The memory behind a granule is gone: so are the second addresses with it. How many granules of them.
    fn forget(&mut self, granule: u64) -> u64 {
        let mut gone = 0;
        while let Some(&n) = self.at.get(&granule).and_then(|all| all.last()) {
            let Some((&(first, count), &from)) = self.of.iter().find(|((first, count), from)| {
                (**from..**from + count).contains(&n) && (*first..first + u64::from(*count)).contains(&granule)
            }) else {
                self.at.remove(&granule);
                break;
            };
            self.of.remove(&(first, count));
            self.free.entry(count).or_default().push(from);
            for (k, g) in (first..first + u64::from(count)).enumerate() {
                if let Some(all) = self.at.get_mut(&g) {
                    all.retain(|&m| m != from + k as u32);
                    if all.is_empty() {
                        self.at.remove(&g);
                    }
                }
            }
            gone += u64::from(count);
        }
        gone
    }
}

impl Space {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Space, String> {
        let heap_bytes = if card::is_tight() { HEAP_TIGHT } else { HEAP };
        Self::new_with_heap_bytes(device, heap_bytes)
    }

    pub(crate) fn new_with_heap_bytes(device: &ID3D12Device, heap_bytes: u64) -> Result<Space, String> {
        if card::in_place(device) == card::InPlace::No {
            return Err("the processor cannot write this card's memory in place (resizable BAR is off)".into());
        }
        let second = second();
        let tight = card::is_tight();
        let tiles_per_heap = (heap_bytes / GRANULE) as usize;
        Ok(Space {
            second_from: second.as_ref().map_or(0, |s| s.from),
            device: device.clone(),
            parts: (0..SPAN / STEP).map(|_| OnceLock::new()).collect(),
            shown: (0..SHOWS).map(|_| OnceLock::new()).collect(),
            backing: Mutex::new(Backing {
                second,
                heaps: Vec::new(),
                vacant: BTreeSet::new(),
                empty: VecDeque::new(),
                gone: VecDeque::new(),
                shown: HashMap::new(),
                free: [TilePool::new(tiles_per_heap), TilePool::new(tiles_per_heap)],
                l0_free: TilePool::new(tiles_per_heap),
                places: HashMap::new(),
                held: HashMap::new(),
                meant: HashMap::new(),
                leaving: VecDeque::new(),
                left: HashMap::new(),
                copied: BTreeSet::new(),
                retiring: VecDeque::new(),
                turns: turns::Turns::default(),
            }),
            io_lock: RwLock::new(()),
            copied_granules: AtomicUsize::new(0),
            mapper: Mapper::new(device)?,
            worker: AtomicBool::new(false),
            called: Condvar::new(),
            frame: AtomicU64::new(0),
            arena: OnceLock::new(),
            heap_bytes,
            kept_frames: if tight { KEPT_TIGHT } else { KEPT },
            low_tiles: if tight { LOW_TIGHT } else { LOW },
            spare_heaps: if tight { SPARE_TIGHT } else { SPARE },
            takes_turns: AtomicBool::new(false),
            compact: compact::State::default(),
            counts: Counts::default(),
        })
    }

    /// Who puts the memory there: queues that run lists wait for it ([`Mapper::wanted`]).
    pub(crate) fn mapper(&self) -> &Arc<Mapper> {
        &self.mapper
    }

    #[inline]
    fn part(&self, step: u64) -> Option<&Part> {
        self.parts.get(step as usize)?.get().map(|p| &**p)
    }

    /// The same, made if nothing of it was used yet. (`step` lies in the span.)
    fn part_of(&self, step: u64) -> &Part {
        self.parts[step as usize].get_or_init(|| {
            Box::new(Part {
                window: OnceLock::new(),
                earlier: Default::default(),
                in_earlier: (0..PER).map(|_| AtomicU8::new(0)).collect(),
                granules: (0..PER).map(|_| AtomicUsize::new(0)).collect(),
                also_before: (0..PER).map(|_| AtomicBool::new(false)).collect(),
                shown_at: (0..PER).map(|_| AtomicU16::new(0)).collect(),
                written: (0..PER).map(|_| AtomicU32::new(0)).collect(),
                given: (0..PER).map(|_| AtomicU32::new(0)).collect(),
                by_card: (0..PER).map(|_| AtomicU64::new(0)).collect(),
                second: (0..PER).map(|_| AtomicU32::new(0)).collect(),
            })
        })
    }

    /// Where the processor finds a granule's memory (0: it has none).
    #[inline]
    fn granule(&self, g: u64) -> usize {
        self.part(g / PER).map_or(0, |p| p.granules[(g % PER) as usize].load(Acquire))
    }

    fn set_granule(&self, g: u64, cpu: usize) {
        let p = self.part_of(g / PER);
        if cpu == 0 {
            // (What wrote there goes with the memory. A view that is made again says so again.)
            p.by_card[(g % PER) as usize].store(0, Release);
        }
        p.given[(g % PER) as usize].fetch_add(1, Release);
        p.granules[(g % PER) as usize].store(cpu, Release);
        p.written[(g % PER) as usize].fetch_add(1, Release);
    }

    /// The bits of a granule in [`Part::by_card`] for those of some bytes that lie in it.
    fn bits(g: u64, from: u64, end: u64) -> u64 {
        let begin = g * GRANULE;
        let (first, last) = ((from.max(begin) - begin) / BIT, (end.min(begin + GRANULE) - 1 - begin) / BIT);
        u64::MAX >> (63 - (last - first)) << first
    }

    /// The card is to write these bytes itself, now or whenever a view is used that is made of them: a copy goes there, a clock's or a query's answer, or
    /// shaders may write there. What the processor put there last is not what lies there, as far as anybody knows ([`Self::only_ours`]).
    #[inline]
    pub(crate) fn card_writes(&self, address: u64, len: u64) {
        if len == 0 || !Self::holds(address, len) || self.in_arena(address) {
            return;
        }
        for g in address / GRANULE..=(address + len - 1) / GRANULE {
            let (at, bits) = (&self.part_of(g / PER).by_card[(g % PER) as usize], Self::bits(g, address, address + len));
            // (Nearly always it is known already.)
            if at.load(Acquire) & bits != bits {
                at.fetch_or(bits, Release);
            }
        }
    }

    /// A number that is another one when some of these bytes got other memory on the card. `None`: they have none of their own there, or somebody else
    /// than the processor may write it ([`Self::card_writes`]).
    pub(crate) fn only_ours(&self, address: u64, len: u64) -> Option<u64> {
        if len == 0 || !Self::holds(address, len) || self.in_arena(address) {
            return None;
        }
        let mut all = 0;
        for g in address / GRANULE..=(address + len - 1) / GRANULE {
            let (p, i) = (self.part(g / PER)?, (g % PER) as usize);
            if p.granules[i].load(Acquire) == 0 || p.shown_at[i].load(Acquire) != 0 || p.by_card[i].load(Acquire) & Self::bits(g, address, address + len) != 0 {
                return None;
            }
            all += u64::from(p.given[i].load(Acquire));
        }
        Some(all)
    }

    /// A number that changes when somebody has written one of the 64 KiB these bytes lie in ([`Self::write`]). `None`: nobody would see it (the
    /// title's own memory shown in place, the block of the frames' data), or there is no memory.
    pub(crate) fn stamp(&self, address: u64, len: u64) -> Option<u64> {
        if len == 0 || !Self::holds(address, len) || self.shown(address).is_some() || self.in_arena(address) {
            return None;
        }
        let mut all = 0;
        for g in address / GRANULE..=(address + len - 1) / GRANULE {
            let (p, i) = (self.part(g / PER)?, (g % PER) as usize);
            if p.granules[i].load(Acquire) == 0 {
                return None;
            }
            all += u64::from(p.written[i].load(Acquire));
        }
        Some(all)
    }

    fn also_before(&self, g: u64) -> bool {
        self.part(g / PER).is_some_and(|p| p.also_before[(g % PER) as usize].load(Acquire))
    }

    fn set_also_before(&self, g: u64, it: bool) {
        self.part_of(g / PER).also_before[(g % PER) as usize].store(it, Release);
    }

    /// The block of the title's own memory that stands for an address.
    #[inline]
    fn shown(&self, address: u64) -> Option<&Shown> {
        match self.shown_at(address / GRANULE) & BLOCK {
            0 => None,
            n => self.shown[usize::from(n) - 1].get(),
        }
    }

    /// See [`Part::shown_at`].
    #[inline]
    fn shown_at(&self, g: u64) -> u16 {
        self.part(g / PER).map_or(0, |p| p.shown_at[(g % PER) as usize].load(Acquire))
    }

    /// The title's own memory is shown at an address, and no buffer that both use lies there: a buffer of the card's may, soon, and then it is other
    /// memory at another address of the card's.
    #[inline]
    pub(crate) fn may_go(&self, address: u64) -> bool {
        address < SPAN && self.shown_at(address / GRANULE) & (LOOSE | NAMED) != 0
    }

    /// The window an address lies in, if there is one yet.
    #[inline]
    fn window_at(&self, address: u64) -> Option<&Window> {
        self.part(address / STEP)?.window.get()
    }

    /// The buffer an address lies in and the place in it (below [`STEP`]). `None` where nothing was ever put.
    #[inline]
    pub(crate) fn place(&self, address: u64) -> Option<(&ID3D12Resource, u64)> {
        if let Some(s) = self.shown(address) {
            return Some((&s.resource, address - s.from));
        }
        Some((&self.window_at(address)?.resource, address % STEP))
    }

    /// How many bytes from an address on lie in the buffer [`Self::place`] says.
    pub(crate) fn room(&self, address: u64) -> u64 {
        self.shown(address).map_or(2 * STEP - address % STEP, |s| s.to - address)
    }

    /// How many of `len` bytes from an address on have the same kind of memory, and lie in that buffer.
    pub(crate) fn run(&self, address: u64, len: u64) -> u64 {
        let of = |g| self.shown_at(g) & BLOCK;
        let (first, last) = (address / GRANULE, (address + len.max(1) - 1) / GRANULE);
        let end = (first + 1..=last).find(|&g| of(g) != of(first)).map_or(address + len, |g| g * GRANULE);
        (end - address).min(self.room(address))
    }

    /// The card's address of a title address (0 where nothing was ever put).
    #[inline]
    pub(crate) fn va(&self, address: u64) -> u64 {
        if let Some(s) = self.shown(address) {
            return s.va + (address - s.from);
        }
        self.window_at(address).map_or(0, |w| w.va + address % STEP)
    }

    /// What lies at one of the card's addresses, for the report of a card that stopped.
    pub(crate) fn what_is(&self, va: u64) -> Option<String> {
        if let Some(s) = self.shown.iter().filter_map(OnceLock::get).find(|s| va.wrapping_sub(s.va) < s.to - s.from) {
            return Some(format!("the title's own memory at {:#x}, shown in place ({:#x} to {:#x})", s.from + (va - s.va), s.from, s.to));
        }
        for (step, p) in self.parts.iter().enumerate().filter_map(|(step, p)| Some((step as u64, p.get()?))) {
            for (earlier, w) in [&p.window, &p.earlier[0], &p.earlier[1]].into_iter().enumerate().filter_map(|(i, w)| Some((i as u64, w.get()?))) {
                if va.wrapping_sub(w.va) >= 2 * STEP {
                    continue;
                }
                let address = (step * STEP + (va - w.va)).wrapping_sub(earlier * GRANULE);
                let g = address / GRANULE;
                // (Nobody waits for a lock when everything has stopped.)
                let books = self.backing.try_lock().ok();
                let held = books.as_ref().map_or("?".into(), |b| b.held.get(&g).copied().unwrap_or(0).to_string());
                let shows = books.as_ref().is_some_and(|b| b.shown.contains_key(&(step as u32, earlier as u8, ((va - w.va) / GRANULE) as u32)));
                return Some(format!(
                    "the title's {address:#x} in the window of {:#x} that begins {earlier} granules early: {}, held by {held}, {} there{}",
                    step * STEP,
                    if self.granule(g) == 0 { "no memory of its own" } else { "memory behind it" },
                    if shows { "a tile is shown" } else { "nothing is shown" },
                    if self.in_arena(address) { ", the frames' data" } else { "" },
                ));
            }
        }
        None
    }

    /// The same for an address nothing was put at yet: a view may name it (what has no memory reads as nothing).
    pub(crate) fn place_of_any(&self, address: u64) -> Option<(&ID3D12Resource, u64)> {
        if address >= SPAN {
            return None;
        }
        if self.shown(address).is_none() && self.window_at(address).is_none() {
            let _one = self.lock();
            self.window(address / STEP).ok()?;
        }
        self.place(address)
    }

    /// The title address of one the processor used: the engine writes its arena where the card's memory is mapped, and hands such a
    /// pointer on as the address in places.
    #[inline]
    pub(crate) fn title_address(&self, a: u64) -> u64 {
        match self.arena.get() {
            Some(b) if a.wrapping_sub(b.cpu) < b.len => b.address + (a - b.cpu),
            _ => a,
        }
    }

    /// The engine is done with a stretch of memory the processor reads too: the card is to see it ([`Cached::written_back`]). `false`: it is
    /// memory of another kind, where the card sees everything as soon as it is written.
    ///
    /// # Safety
    /// See there.
    pub(crate) unsafe fn written_back(&self, at: usize, bytes: usize) -> bool {
        // SAFETY: the caller's.
        self.arena.get().and_then(|b| b.cached.as_ref()).is_some_and(|c| unsafe { c.written_back(at, bytes) })
    }

    /// The same for a large stretch in which others may be at work ([`Cached::written_back_whole`]).
    ///
    /// # Safety
    /// See there.
    pub(crate) unsafe fn written_back_whole(&self, at: usize, bytes: usize) {
        if let Some(c) = self.cached() {
            // SAFETY: the caller's.
            unsafe { c.written_back_whole(at, bytes) };
        }
    }

    /// Bytes at a title address in the block of [`Self::arena`] were written in place, and are done with.
    pub(crate) fn in_place(&self, address: u64, len: u64) {
        if self.in_arena(address)
            && let Some(at) = self.pointer(address)
        {
            // SAFETY: in the block, which is one piece for the processor.
            unsafe { self.written_back(at as usize, len as usize) };
        }
    }

    /// The part of the frames' data the processor reads too.
    pub(crate) fn cached(&self) -> Option<&Cached> {
        self.arena.get()?.cached.as_ref()
    }

    /// The bytes at a title address are in the block of [`Self::arena`].
    #[inline]
    pub(crate) fn in_arena(&self, address: u64) -> bool {
        self.arena.get().is_some_and(|b| address.wrapping_sub(b.address) < b.len)
    }

    fn lock(&self) -> MutexGuard<'_, Backing> {
        self.backing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The window of a step, made at its first use (under the backing's lock).
    fn window(&self, at: u64) -> Result<&Window, String> {
        self.window_from(at, 0)
    }

    /// The same, or the one that begins one or two granules before the step does.
    fn window_from(&self, at: u64, earlier: u32) -> Result<&Window, String> {
        if at >= SPAN / STEP {
            return Err("past the span".into());
        }
        let part = self.part_of(at);
        let cell = if earlier == 0 { &part.window } else { &part.earlier[earlier as usize - 1] };
        if let Some(w) = cell.get() {
            return Ok(w);
        }
        let desc = buffer_desc(2 * STEP, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: a plain creation.
        unsafe { self.device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut resource) }.map_err(err("a window"))?;
        let resource = resource.ok_or("no window")?;
        // SAFETY: a name for reports; the text is copied.
        let _ = unsafe { resource.SetName(&HSTRING::from(format!("window {:#x} -{earlier}", at * STEP))) };
        // SAFETY: a plain query.
        let va = unsafe { resource.GetGPUVirtualAddress() };
        Ok(cell.get_or_init(|| Window { resource, va }))
    }

    /// Where else a granule is shown: the windows that begin earlier (the step, how many granules), and its place in them.
    fn seen_earlier(&self, g: u64) -> impl Iterator<Item = (u64, u32, u32)> + use<> {
        let bits = self.part(g / PER).map_or(0, |p| p.in_earlier[(g % PER) as usize].load(Acquire));
        (0..4u32).filter(move |b| bits >> b & 1 != 0).map(move |b| {
            let (step, earlier) = (g / PER - u64::from(b / 2), b % 2 + 1);
            (step, earlier, (g - step * PER) as u32 + earlier)
        })
    }

    /// A place for a view of 12-byte texels that begins at an address: a buffer, the place in it, a multiple of 12, and how many bytes lie
    /// there from it on. The `len` bytes are shown there from now on, with whatever memory they have or get. `None`: the address is no
    /// multiple of 4, it lies outside, or in the first granules of a block of the title's own memory, which has nothing in front.
    pub(crate) fn on_twelve(&self, address: u64, len: u64) -> Option<(&ID3D12Resource, u64, u64)> {
        let (buffer, at) = self.place_of_any(address)?;
        let (off, room) = ((at % 12) as u32, self.room(address));
        if off == 0 {
            return Some((buffer, at, room));
        }
        if off % 4 != 0 {
            return None;
        }
        if let Some(s) = self.shown(address) {
            let later = off / 4;
            let from = u64::from(later) * GRANULE;
            if at < from {
                return None;
            }
            let cell = &s.later[later as usize - 1];
            if cell.get().is_none() {
                let made = self.over(&s.heap, from, s.to - s.from - from, s.flags).ok()?;
                let _ = cell.set(made);
            }
            return Some((cell.get()?, at - from, room));
        }
        let earlier = 3 - off / 4;
        let (step, more) = (address / STEP, u64::from(earlier) * GRANULE);
        // (The last granules of the window's second half have moved out of it.)
        let last = ((address + len.max(1) - 1) / GRANULE).min((step + 2) * PER - 1 - u64::from(earlier));
        let bit = |g: u64| 1u8 << (earlier - 1 + 2 * (g / PER - step) as u32);
        let fresh = |g: &u64| self.part(g / PER).is_none_or(|p| p.in_earlier[(g % PER) as usize].load(Acquire) & bit(*g) == 0);
        if (address / GRANULE..=last).any(|g| fresh(&g)) {
            let mut b = self.lock();
            let all: Vec<u64> = (address / GRANULE..=last).filter(fresh).collect();
            let mut runs = Runs::default();
            for g in &all {
                if let Some(&tile) = b.places.get(g) {
                    runs.add(step, earlier, (g - step * PER) as u32 + earlier, tile);
                }
            }
            self.window_from(step, earlier).ok()?;
            self.map(&mut b, runs.0).ok()?;
            for &g in &all {
                self.part_of(g / PER).in_earlier[(g % PER) as usize].fetch_or(bit(g), Release);
            }
            self.counts.earlier.fetch_add(all.len() as u64, Relaxed);
        }
        Some((&self.part(step)?.earlier[earlier as usize - 1].get()?.resource, at + more, room - more))
    }

    /// Whether the bytes lie in the span, all of them.
    #[inline]
    pub(crate) fn holds(address: u64, len: u64) -> bool {
        address != 0 && address < SPAN && len <= SPAN - address
    }

    /// The granules some bytes touch, each with whether the window the bytes begin in holds it in its second half.
    fn touched(address: u64, len: u64) -> impl Iterator<Item = (u64, bool)> {
        let own = address / STEP;
        (address / GRANULE..=(address + len.max(1) - 1) / GRANULE).map(move |g| (g, g * GRANULE / STEP != own))
    }

    /// Whether memory stands behind all of the bytes, in the window they begin in too.
    pub(crate) fn backed(&self, address: u64, len: u64) -> bool {
        if !Self::holds(address, len) {
            return false;
        }
        if let Some(s) = self.shown(address) {
            return address + len <= s.to;
        }
        Self::touched(address, len)
            .all(|(g, over)| self.granule(g) != 0 && (!over || self.also_before(g)))
    }

    /// Shows the title's own memory at these bytes to the card in place: from now on both see what the other writes there. Where memory of
    /// the card stands behind them already it stays (`Ok(false)`).
    pub(crate) fn show(&self, address: u64, len: u64, wants: Wants) -> Result<bool, String> {
        if !Self::holds(address, len) || len > STEP {
            self.counts.outside.fetch_add(1, Relaxed);
            return Err(format!("{address:#x} and {len} bytes behind it have no window"));
        }
        // (All of it is, and whoever needs it for good has said so.)
        let there = |(g, _)| self.shown_at(g) != 0 && (wants == Wants::Perhaps || self.shown_at(g) & LOOSE == 0);
        let end = address + len.max(1);
        let in_one = || self.shown(address).is_some_and(|s| address + len <= s.to);
        if wants != Wants::Buffer && in_one() && Self::touched(address, len).all(there) {
            return Ok(true);
        }
        let mut b = self.lock();
        if Self::touched(address, len).any(|(g, _)| b.places.contains_key(&g)) {
            return Ok(false);
        }
        if let Err(why) = self.show_locked(address, len, &wants) {
            self.counts.not_shown.fetch_add(1, Relaxed);
            return Err(why);
        }
        if wants != Wants::Perhaps {
            for (g, _) in Self::touched(address, len) {
                let meant = b.meant.entry(g).or_default();
                if let Wants::Always(who) = wants {
                    let begin = g * GRANULE;
                    let (from, to) = ((address.max(begin) - begin) as u32, (end.min(begin + GRANULE) - begin) as u32);
                    let named = meant.named.get_or_insert_with(|| Named { who, from, to, frame: self.frame.load(Relaxed) });
                    (named.from, named.to) = (named.from.min(from), named.to.max(to));
                } else {
                    meant.buffers += 1;
                }
                let bits = if meant.buffers == 0 { NAMED } else { 0 };
                self.needed(g, bits);
            }
        }
        if says()
            && let Wants::Always(who) = wants
        {
            tracing::info!("space: {who} names {len} bytes at {address:#x}, frame {}", self.frame.load(Relaxed));
        }
        Ok(true)
    }

    /// The buffer is gone that both used ([`Wants::Buffer`]).
    pub(crate) fn no_longer(&self, address: u64, len: u64) {
        let mut b = self.lock();
        for (g, _) in Self::touched(address, len) {
            let Some(meant) = b.meant.get_mut(&g) else { continue };
            meant.buffers = meant.buffers.saturating_sub(1);
            if meant.buffers == 0 {
                let named = meant.named.is_some();
                if !named {
                    b.meant.remove(&g);
                }
                self.needed(g, if named { NAMED } else { LOOSE });
            }
        }
    }

    /// Writes down who needs a granule of the title's memory that is shown: [`LOOSE`], [`NAMED`], or nought for buffers that both use.
    fn needed(&self, g: u64, bits: u16) {
        // (Under the lock, as all that changes it.)
        let at = &self.part_of(g / PER).shown_at[(g % PER) as usize];
        at.store(at.load(Relaxed) & BLOCK | bits, Release);
    }

    #[cfg(test)]
    pub(crate) fn opened_by_address(&self) -> u64 {
        self.counts.by_address.load(Relaxed)
    }

    /// The card sees the title's own memory at an address.
    #[cfg(test)]
    pub(crate) fn is_shown(&self, address: u64) -> bool {
        address < SPAN && self.shown(address).is_some()
    }

    /// `asks`: who, for the log.
    fn show_locked(&self, address: u64, len: u64, asks: &dyn std::fmt::Debug) -> Result<(), String> {
        let end = address + len.max(1);
        let blocks = self.counts.shows.load(Relaxed) as usize;
        // (Opened already, while the card had memory of its own for these bytes.)
        if let Some(n) = self.shown.iter().take(blocks).position(|s| s.get().is_some_and(|s| s.from <= address && end <= s.to)) {
            self.lies_in(n, address, end);
            return Ok(());
        }
        let cell = self.shown.get(blocks).ok_or("too many blocks of the title's memory")?;
        let made = self.open(address, end, asks)?;
        let (from, to) = (made.from, made.to);
        let _ = cell.set(made);
        self.counts.shows.fetch_add(1, Relaxed);
        self.counts.shown.fetch_add(to - from, Relaxed);
        self.lies_in(blocks, address, end);
        Ok(())
    }

    /// These bytes are those of block `n` of the title's memory from now on, but for the granules the card has memory of its own for. As far as
    /// this knows nobody needs those to be that were not yet.
    fn lies_in(&self, n: usize, from: u64, to: u64) {
        for g in from / GRANULE..to.div_ceil(GRANULE) {
            if self.granule(g) == 0 {
                let loose = match self.shown_at(g) {
                    0 => LOOSE,
                    before => before & !BLOCK,
                };
                self.part_of(g / PER).shown_at[(g % PER) as usize].store((n as u16 + 1) | loose, Release);
            }
        }
    }

    /// Opens the title's memory with these bytes in it for the card.
    fn open(&self, address: u64, end: u64, asks: &dyn std::fmt::Debug) -> Result<Shown, String> {
        let device: ID3D12Device13 = self.device.cast().map_err(err("a device that opens memory in place"))?;
        let (from, to, heap) = match pieces::around(address as usize) {
            Some(piece) if end > piece.to as u64 => return Err(format!("bytes in two pieces of the title's memory at {address:#x}, {} bytes", end - address)),
            Some(pieces::Piece { from, to, heap: Some(heap) }) => {
                // (It was opened when it was new, and let go until somebody wants to see it.)
                let its = heap.cast::<ID3D12Pageable>().map_err(err("a heap that comes and goes"))?;
                // SAFETY: a heap over memory that stays.
                unsafe { device.MakeResident(&[Some(its)]) }.map_err(err("memory of the title's in reach of the card"))?;
                (from as u64, to as u64, Ok(heap))
            }
            // Memory that came from somewhere else: no more of it than somebody asks for, because of what that does to it (see [`pieces`]).
            _ => {
                /// How many are told of; with `LARP_PC_RENDER_SPACE=1` all.
                const TOLD: u64 = 16;
                let (from, to) = Self::committed(address, end)?;
                if self.counts.by_address.fetch_add(1, Relaxed) < TOLD || says() {
                    tracing::warn!("space: {} bytes at {address:#x} are opened by their address, and stay with this program: {asks:?}", end - address);
                }
                // SAFETY: committed memory of the title's, whole granules of one allocation.
                (from, to, unsafe { device.OpenExistingHeapFromAddress1(from as *const _, (to - from) as usize) })
            }
        };
        let heap: ID3D12Heap = heap.map_err(err("opening memory in place"))?;
        // Memory the processor writes combined is for the card to read only.
        let both = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER;
        let made = |flags| self.over(&heap, 0, to - from, flags).map(|r| (r, flags));
        let (resource, flags) = made(both).or_else(|_| made(D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER))?;
        // SAFETY: a plain query.
        let va = unsafe { resource.GetGPUVirtualAddress() };
        Ok(Shown { resource, va, from, to, later: Default::default(), heap, flags })
    }

    /// The whole granules some bytes lie in, if there is memory behind them that was asked for at one time.
    fn committed(address: u64, end: u64) -> Result<(u64, u64), String> {
        let (from, to) = (address / GRANULE * GRANULE, end.next_multiple_of(GRANULE));
        let (mut at, mut allocation) = (from, None);
        while at < to {
            let mut m = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: a plain query into our own structure.
            let known = unsafe { VirtualQuery(Some(at as *const _), &mut m, size_of_val(&m)) } != 0;
            let good = known && m.State == MEM_COMMIT && m.Protect & (PAGE_NOACCESS | PAGE_GUARD) == PAGE_PROTECTION_FLAGS(0);
            if !good || *allocation.get_or_insert(m.AllocationBase) != m.AllocationBase {
                return Err(format!("no committed memory of the title's in one piece at {address:#x}, {} bytes ({from:#x} to {to:#x})", end - address));
            }
            at = m.BaseAddress as u64 + m.RegionSize as u64;
        }
        Ok((from, to))
    }

    /// A buffer over some of a heap that is the title's own memory. (`from` is a whole number of granules.)
    fn over(&self, heap: &ID3D12Heap, from: u64, bytes: u64, flags: D3D12_RESOURCE_FLAGS) -> Result<ID3D12Resource, String> {
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: a plain buffer inside the heap.
        unsafe { self.device.CreatePlacedResource(heap, from, &buffer_desc(bytes, flags), D3D12_RESOURCE_STATE_COMMON, None, &mut resource) }
            .map_err(err("a buffer over memory in place"))?;
        resource.ok_or("no buffer over memory in place".into())
    }

    /// Puts memory behind the bytes where none is yet. It returns when lists on any queue may use them.
    pub(crate) fn back(&self, address: u64, len: u64) -> Result<(), String> {
        if self.backed(address, len) {
            return Ok(());
        }
        self.back_locked(&mut self.lock(), address, len, false)
    }

    /// A buffer lies in the bytes from now on that only the card uses, and the processor where the engine says so: memory stands behind them until it
    /// is let go. `Ok(true)`: some of them were the title's own memory shown in place, and are the card's now, elsewhere: whatever names them by the
    /// card's address has to be told.
    pub(crate) fn hold(&self, address: u64, len: u64) -> Result<bool, String> {
        let mut b = self.lock();
        let shown = Self::holds(address, len) && len <= STEP && Self::touched(address, len).any(|(g, _)| self.shown_at(g) != 0);
        // Something else may lie in the same 64 KiB that needs the title's memory there, or was given it because of such a one. What was only named by
        // addresses in this buffer was this buffer, before the engine said so, or is gone: no two things lie at one address.
        let end = address + len.max(1);
        let others = |b: &Backing, g: u64| {
            let mine = |n: &Named| address <= g * GRANULE + u64::from(n.from) && g * GRANULE + u64::from(n.to) <= end;
            self.shown_at(g) != 0
                && (b.held.contains_key(&g) || b.meant.get(&g).is_some_and(|m| m.buffers != 0 || m.named.as_ref().is_some_and(|n| !mine(n))))
        };
        let with = Self::touched(address, len).map(|(g, _)| g).find(|&g| shown && others(&b, g));
        let needed = with.is_some();
        if let Some(g) = with {
            /// How many are told of; with `LARP_PC_RENDER_SPACE=1` all.
            const TOLD: u64 = 32;
            if says() || self.counts.with_others.load(Relaxed) < TOLD {
                let held = b.held.get(&g).copied().unwrap_or(0);
                let (buffers, named) = b.meant.get(&g).map_or((0, None), |m| (m.buffers, m.named.as_ref()));
                let named = named.map(|n| format!(", {} named its bytes {}..{} in frame {}", n.who, n.from, n.to, n.frame)).unwrap_or_default();
                tracing::info!(
                    "space: {len} bytes of the card's at {address:#x} lie with others in the title's memory, frame {}: in the 64 KiB at {:#x} are {held} \
                     others of the card's and {buffers} buffers both use{named}",
                    self.frame.load(Relaxed),
                    g * GRANULE
                );
            }
            // Then all of it is that, as far as it goes: a buffer has one address on the card. (Where that cannot be, what is left gets the card's.)
            self.counts.with_others.fetch_add(1, Relaxed);
            if self.show_locked(address, len, &"what lies there with others").is_err() {
                self.counts.not_shown.fetch_add(1, Relaxed);
            }
        }
        if shown && !needed {
            for (g, _) in Self::touched(address, len) {
                b.meant.remove(&g);
            }
        }
        let anew = self.turns_end(&mut b, address, len);
        if let Err(why) = self.back_locked(&mut b, address, len, shown && !needed) {
            anew.into_iter().for_each(|g| self.set_granule(g, 0));
            return Err(why);
        }
        if needed && !self.backed(address, len) {
            const TOLD: u64 = 16;
            if self.counts.in_two.fetch_add(1, Relaxed) < TOLD {
                tracing::warn!("space: {len} bytes at {address:#x} begin in the card's memory and end in the title's: no address of the card's has them all");
            }
        }
        for (g, _) in Self::touched(address, len) {
            b.copied.remove(&g);
            *b.held.entry(g).or_default() += 1;
        }
        self.copied_granules.store(b.copied.len(), Release);
        Ok(shown && !needed)
    }

    /// As [`Self::hold`], for GPU-written buffers backed on demand (e.g. hair strands): guarantees local VRAM
    /// backing and marks every granule `card_writes` so cold compaction / L0 spill never relocates them.
    pub(crate) fn hold_on_card(&self, address: u64, len: u64) -> Result<bool, String> {
        let moved = self.hold(address, len)?;
        self.card_writes(address, len);
        Ok(moved)
    }

    /// How many bytes in `[address, address + len)` currently reside in non-local (`L0`) heaps.
    pub(crate) fn beside_card(&self, address: u64, len: u64) -> u64 {
        let b = self.lock();
        Self::touched(address, len)
            .filter(|(g, _)| b.places.get(g).is_some_and(|tile| b.heaps.get(tile.0 as usize).is_some_and(|t| t.l0)))
            .count() as u64
            * GRANULE
    }

    /// Whether the window these bytes begin in shows no mapped tile (not even a retired tile of a released buffer):
    /// reads return zeroes and writes are discarded.
    pub(crate) fn shows_nothing(&self, address: u64, len: u64) -> bool {
        let b = self.lock();
        Self::holds(address, len) && !Self::touched(address, len).any(|(g, _)| b.shown.contains_key(&((g / PER) as u32, 0, (g % PER) as u32)))
    }

    /// Whether any granule in `[address, address + len)` is showing the title's own memory in place.
    pub(crate) fn any_shown(&self, address: u64, len: u64) -> bool {
        Self::holds(address, len) && Self::touched(address, len).any(|(g, _)| self.shown_at(g) != 0)
    }

    /// Whether any granule in `[address, address + len)` was populated by [`Self::copy_for_now`].
    pub(crate) fn any_copied(&self, address: u64, len: u64) -> bool {
        if self.copied_granules.load(Acquire) == 0 || !Self::holds(address, len) {
            return false;
        }
        let b = self.lock();
        Self::touched(address, len).any(|(g, _)| b.copied.contains(&g))
    }

    fn hold_for_copy(&self, address: u64, len: u64) -> Result<Option<Vec<(u64, u64)>>, String> {
        let mut b = self.lock();
        if !Self::holds(address, len) || len > STEP {
            return Ok(None);
        }
        if Self::touched(address, len).any(|(g, _)| self.shown_at(g) != 0) {
            return Ok(None);
        }
        self.back_locked(&mut b, address, len, false)?;
        let end = address + len.max(1);
        let mut writes = Vec::new();
        for (g, _) in Self::touched(address, len) {
            let users = b.held.entry(g).or_default();
            let was_free = *users == 0;
            *users += 1;
            if was_free || b.copied.contains(&g) {
                b.copied.insert(g);
                let lo = address.max(g * GRANULE);
                let hi = end.min((g + 1) * GRANULE);
                if hi > lo {
                    writes.push((lo, hi - lo));
                }
            }
        }
        self.copied_granules.store(b.copied.len(), Release);
        Ok(Some(writes))
    }

    /// The card gets a copy of bytes of streamed memory that no buffer is announced for (any more), for the lists of the frames until nobody reads them.
    ///
    /// Shown in place, the page would be opened by its address for good, so a buffer starting in the 64 KiB before it would have its end nowhere.
    /// Returns `Ok(false)` when any touched granule is already shown in place so the caller can fall back to the in-place path.
    pub(crate) fn copy_for_now(&self, address: u64, len: u64) -> Result<bool, String> {
        if self.any_shown(address, len) {
            return Ok(false);
        }
        let mut there = vec![0; len as usize];
        if !files::copied(address, &mut there) {
            return Err(format!("no memory of the title's to copy at {address:#x}, {len} bytes"));
        }
        let Some(writes) = self.hold_for_copy(address, len)? else {
            return Ok(false);
        };
        let mut done = Ok(());
        for (at, bytes) in writes {
            let offset = (at - address) as usize;
            // SAFETY: our own buffer slice within `there`, and the held granule is owned by `copy_for_now`.
            if let Err(why) = unsafe { self.write(at, there[offset..].as_ptr(), bytes) } {
                done = Err(why);
                break;
            }
        }
        self.let_go(address, len);
        done.map(|()| true)
    }

    /// The buffer that lay there is gone.
    pub(crate) fn let_go(&self, address: u64, len: u64) {
        if !Self::holds(address, len) {
            return;
        }
        let frame = self.frame.load(Relaxed);
        let mut b = self.lock();
        for (g, _) in Self::touched(address, len) {
            let Some(held) = b.held.get_mut(&g) else { continue };
            *held -= 1;
            if *held == 0 {
                b.held.remove(&g);
                b.leaving.push_back((frame, g));
                b.left.insert(g, frame);
            }
        }
    }

    /// How many frames there were.
    pub(crate) fn frames(&self) -> u64 {
        self.frame.load(Relaxed)
    }

    /// A frame ended: memory nobody has held for [`FRAMES`] of them is free for others.
    pub(crate) fn frame(&self) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        let mut b = self.lock();
        while let Some(&(since, g)) = b.leaving.front()
            && since + FRAMES <= now
        {
            b.leaving.pop_front();
            // (Held again since, and left again: lists that are not over yet may read what lay there then. That is written down behind this one.)
            if b.left.get(&g) != Some(&since) {
                continue;
            }
            b.left.remove(&g);
            // (Held again since: it leaves another time.)
            if !b.held.contains_key(&g)
                && let Some(tile) = b.places.remove(&g)
            {
                b.copied.remove(&g);
                self.copied_granules.store(b.copied.len(), Release);
                let in_turns = b.turns.leaves(g);
                if !in_turns {
                    let (cls, is_l0, empty_now, draining) = {
                        let heap = &mut b.heaps[tile.0 as usize];
                        heap.granules[tile.1 as usize] = None;
                        heap.used -= 1;
                        (usize::from(heap.streamed), heap.l0, heap.used == 0, heap.draining)
                    };
                    if empty_now {
                        if is_l0 {
                            b.empty.push_front((now, tile.0, Instant::now()));
                        } else {
                            b.empty.push_back((now, tile.0, Instant::now()));
                        }
                    }
                    if !draining {
                        if is_l0 {
                            b.l0_free.insert(tile);
                        } else {
                            b.free[cls].insert(tile);
                        }
                    }
                }
                // Its old place in the window still shows the tile until the address is used again: nothing reads there.
                self.set_granule(g, 0);
                self.set_also_before(g, false);
                if let Some(second) = &mut b.second {
                    if let Some(p) = self.part(g / PER) {
                        p.second[(g % PER) as usize].store(0, Release);
                    }
                    let gone = second.forget(g);
                    self.counts.second.fetch_sub(gone, Relaxed);
                }
                self.counts.given_back.fetch_add(GRANULE, Relaxed);
            }
        }
        self.retire_compacted(&mut b, now);
        self.heaps_go(&mut b, now);
        if self.worker.load(Acquire) {
            let need_more = self.ahead_class(&b).is_some();
            let to_do = need_more || b.gone.front().is_some_and(|(sent, _)| *sent <= self.mapper.done());
            drop(b);
            if to_do {
                self.called.notify_one();
            }
        } else {
            let gone = self.past(&mut b);
            drop(b);
            self.let_heaps_go(gone);
        }
    }

    /// Which tile pool class needs a pre-allocated heap ahead of demand (`None` when both have enough).
    fn ahead_class(&self, b: &Backing) -> Option<bool> {
        let per_heap = (self.heap_bytes / GRANULE) as usize;
        // When the streamed range is active, keep streamed tiles primed to `low_tiles` and static to 1 heap;
        // matches `heaps_go` per-class spares so idle heaps never ping-pong between allocate and release.
        if crate::system::streamed::is_active() {
            if b.free[1].len() < self.low_tiles {
                return Some(true);
            }
            if b.free[0].len() < per_heap {
                return Some(false);
            }
            None
        } else if b.free[0].len() < self.low_tiles {
            Some(false)
        } else {
            None
        }
    }

    /// Makes heaps ahead of need and gives those nothing leads to any more back to the card, until the process ends: a heap takes a millisecond
    /// or two either way, which nobody who loads or draws should wait. (Where nobody is in here it happens where it comes up.)
    pub(crate) fn work(&self) {
        self.worker.store(true, Release);
        loop {
            if let Err(why) = self.round(true) {
                // (Whoever needs one at once will say the same, and what went wrong for it.)
                tracing::warn!(why, "PC renderer: no memory of the card's ahead of need");
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
        }
    }

    /// One round of that; `wait`: until there is something to do. Whether there was.
    fn round(&self, wait: bool) -> Result<bool, String> {
        let (gone, more, timed_out) = {
            let mut b = self.lock();
            loop {
                let (gone, more) = (self.past(&mut b), self.ahead_class(&b));
                if more.is_some() || !gone.is_empty() {
                    break (gone, more, false);
                }
                if !wait {
                    return Ok(false);
                }
                if compact::enabled() {
                    let (next, res) = self.called.wait_timeout(b, compact::POLL_INTERVAL).unwrap_or_else(|e| e.into_inner());
                    b = next;
                    if res.timed_out() {
                        break (self.past(&mut b), self.ahead_class(&b), true);
                    }
                } else {
                    b = self.called.wait(b).unwrap_or_else(|e| e.into_inner());
                }
            }
        };
        self.let_heaps_go(gone);
        if let Some(streamed) = more {
            let heap = self.heap_of(self.heap_bytes, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED)?;
            self.counts.ahead.fetch_add(1, Relaxed);
            self.deal(&mut self.lock(), heap, streamed);
        }
        if wait && (timed_out || compact::enabled()) {
            self.compact_background();
        }
        Ok(true)
    }

    /// Heaps nothing leads to any more, out of the books.
    fn past(&self, b: &mut Backing) -> Vec<Heap> {
        if b.gone.is_empty() {
            return Vec::new();
        }
        let done = self.mapper.done();
        let count = b.gone.iter().take_while(|(sent, _)| *sent <= done).count();
        b.gone.drain(..count).map(|(_, h)| h).collect()
    }

    fn let_heaps_go(&self, gone: Vec<Heap>) {
        let mut vram = 0u64;
        let mut l0 = 0u64;
        for h in &gone {
            if h.l0 {
                l0 += 1;
            } else {
                vram += 1;
            }
        }
        if vram > 0 {
            self.counts.heaps.fetch_sub(self.heap_bytes * vram, Relaxed);
            self.counts.heaps_gone.fetch_add(vram, Relaxed);
        }
        if l0 > 0 {
            self.counts.l0_heaps.fetch_sub(self.heap_bytes * l0, Relaxed);
            self.counts.l0_heaps_gone.fetch_add(l0, Relaxed);
        }
    }

    /// Registers a cold-spill `L0` heap exclusively into `b.l0_free` (never `b.free[0..2]`).
    fn deal_l0(&self, b: &mut Backing, heap: Heap) -> u32 {
        let n = b.vacant.pop_first().unwrap_or(b.heaps.len() as u32);
        match b.heaps.get_mut(n as usize) {
            Some(t) => *t = Tiles::dealt_l0(heap, self.heap_bytes),
            None => b.heaps.push(Tiles::dealt_l0(heap, self.heap_bytes)),
        }
        b.l0_free.deal_heap(n);
        n
    }

    /// The granules of a heap are there for whoever needs some.
    fn deal(&self, b: &mut Backing, heap: Heap, streamed: bool) {
        let n = b.vacant.pop_first().unwrap_or(b.heaps.len() as u32);
        match b.heaps.get_mut(n as usize) {
            Some(t) => *t = Tiles::dealt(heap, self.heap_bytes, streamed),
            None => b.heaps.push(Tiles::dealt(heap, self.heap_bytes, streamed)),
        }
        let cls = usize::from(streamed);
        b.free[cls].deal_heap(n);
    }

    /// Heaps nothing was in for `kept_frames`, or for too long by the clock ([`card::is_done_with`]), go back to the card, but for `spare_heaps`.
    /// Heaps intentionally emptied by cold compaction (`draining`) bypass `kept_frames` (their tiles already passed the `FRAMES` + fence retire window)
    /// and are released immediately whenever `free` stays at or above `low_tiles` (or recycled into `free` otherwise to avoid worker ping-pong).
    fn heaps_go(&self, b: &mut Backing, now: u64) {
        let (mut going, mut spared) = (Vec::new(), Vec::new());
        let worker_on = self.worker.load(Acquire);
        while let Some(&(since, n, at)) = b.empty.front() {
            let (draining, is_l0) = b.heaps.get(n as usize).map_or((false, false), |t| (t.draining, t.l0));
            if !draining && !is_l0 && since + self.kept_frames > now && !card::is_done_with(at) {
                break;
            }
            b.empty.pop_front();
            let idle = |t: &Tiles| t.used == 0 && t.heap.is_some() && !t.shows.is_empty();
            // (Used again since: if it ran empty again, that is written down behind this one.)
            if !idle(&b.heaps[n as usize]) || b.empty.iter().any(|e| e.1 == n) {
                continue;
            }
            if is_l0 {
                // Empty `L0` spill heaps are never held as VRAM spares and never enter `b.free[0..2]`.
                going.extend(self.nothing_leads_to(b, n));
                continue;
            }
            let streamed = b.heaps[n as usize].streamed;
            let cls = usize::from(streamed);
            if draining {
                let per_heap = (self.heap_bytes / GRANULE) as usize;
                let min_free = if !worker_on {
                    0
                } else if crate::system::streamed::is_active() && !streamed {
                    per_heap
                } else {
                    self.low_tiles
                };
                if b.free[cls].len() < min_free {
                    // Recycle immediately into `free` instead of dropping and having `ahead_class` recreate a heap.
                    b.heaps[n as usize].draining = false;
                    b.free[cls].deal_heap(n);
                    spared.push((now, n, Instant::now()));
                    continue;
                }
                going.extend(self.nothing_leads_to(b, n));
                continue;
            }
            let spare_for = if crate::system::streamed::is_active() && !streamed {
                self.spare_heaps.min(1)
            } else {
                self.spare_heaps
            };
            if b.heaps.iter().filter(|t| idle(t) && !t.draining && !t.l0 && t.streamed == streamed).count() <= spare_for {
                spared.push((now, n, Instant::now()));
                continue;
            }
            going.extend(self.nothing_leads_to(b, n));
        }
        b.empty.extend(spared);
        if !going.is_empty() {
            let after = self.mapper.sent();
            b.gone.extend(going.into_iter().map(|h| (after, h)));
        }
    }

    /// Takes a heap with nothing in it out of the books. Every place that still shows some of it shows nothing from now on: it reads as noughts.
    fn nothing_leads_to(&self, b: &mut Backing, n: u32) -> Option<Heap> {
        let tiles = &mut b.heaps[n as usize];
        let cls = usize::from(tiles.streamed);
        let is_l0 = tiles.l0;
        let heap = tiles.heap.take()?;
        if is_l0 {
            b.l0_free.drop_heap(n);
        } else {
            b.free[cls].drop_heap(n);
        }
        let mut places: Vec<Place> = Vec::new();
        for (t, shows) in std::mem::take(&mut tiles.shows).into_iter().enumerate() {
            places.extend(shows.into_iter().filter(|p| b.shown.get(p) == Some(&(n, t as u32)) && b.shown.remove(p).is_some()));
        }
        b.vacant.insert(n);
        places.sort_unstable();
        for of_window in places.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            let (step, earlier, _) = of_window[0];
            let Ok(window) = self.window_from(step.into(), earlier.into()) else { continue };
            let rows: Vec<Row> = of_window.chunk_by(|a, b| a.2 + 1 == b.2).map(|r| Row { to: r[0].2, from: 0, tiles: r.len() as u32 }).collect();
            self.mapper.map(&window.resource, None, &rows);
        }
        Some(heap)
    }

    /// (Under the backing's lock. `instead`: also behind what is shown in place, which it is no longer then.)
    fn back_locked(&self, b: &mut Backing, address: u64, len: u64, instead: bool) -> Result<(), String> {
        if !Self::holds(address, len) || len > STEP {
            self.counts.outside.fetch_add(1, Relaxed);
            return Err(format!("{address:#x} and {len} bytes behind it have no window"));
        }
        let left = |b: &Backing, g: u64| self.granule(g) != 0 && !b.places.contains_key(&g);
        if !instead && self.backed(address, len) && !Self::touched(address, len).any(|(g, _)| left(b, g)) {
            return Ok(());
        }
        let began = std::time::Instant::now();
        let (mut fresh, mut over_seam): (Vec<u64>, Vec<u64>) = (Vec::new(), Vec::new());
        let (mut from, mut last_turn) = (0usize, None);
        let mut runs = Runs::default();
        for (g, over) in Self::touched(address, len) {
            // (Shown in place: that is its memory.)
            if !instead && self.shown_at(g) != 0 {
                continue;
            }
            if self.granule(g) == 0 || left(b, g) {
                if !b.places.contains_key(&g)
                    && let Some(turn) = self.turn_of((g * GRANULE).max(address))
                {
                    if last_turn != Some(turn) {
                        from = 0;
                        last_turn = Some(turn);
                    }
                    let tile = self.tile_in_turns(b, g, turn, &mut from)?;
                    b.places.insert(g, tile);
                }
                // (A mapping that failed half way left a place without a window: it is used now.)
                if !b.places.contains_key(&g) {
                    let streamed = crate::system::streamed::contains(g * GRANULE);
                    let cls = usize::from(streamed);
                    if b.free[cls].is_empty() {
                        let hurry = std::time::Instant::now();
                        let heap = self.heap_of(self.heap_bytes, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED)?;
                        self.deal(b, heap, streamed);
                        self.counts.at_once.fetch_add(1, Relaxed);
                        slow::spent(On::Heaps, hurry.elapsed());
                    }
                    // (The fullest partially-used heaps first: sparse and empty heaps behind them drain completely.)
                    let tile = b.free[cls].pop_fullest().ok_or("no tile")?;
                    debug_assert!(!b.heaps[tile.0 as usize].l0, "new allocations must never land in L0 spill pool");
                    b.heaps[tile.0 as usize].used += 1;
                    b.heaps[tile.0 as usize].granules[tile.1 as usize] = Some(g);
                    b.places.insert(g, tile);
                }
                runs.add(g / PER, 0, (g % PER) as u32, b.places[&g]);
                if let Some(second) = &b.second {
                    for &n in second.at.get(&g).into_iter().flatten() {
                        runs.add(second.from / STEP, 0, (second.from % STEP / GRANULE) as u32 + n, b.places[&g]);
                    }
                }
                for (step, earlier, to) in self.seen_earlier(g) {
                    runs.add(step, earlier, to, b.places[&g]);
                }
                fresh.push(g);
            }
            if over && !self.also_before(g) {
                let before = address / STEP;
                runs.add(before, 0, (g - before * PER) as u32, b.places[&g]);
                over_seam.push(g);
            }
        }
        self.map(b, runs.0)?;
        if self.ahead_class(b).is_some() && self.worker.load(Acquire) {
            self.called.notify_one();
        }
        self.counts.backed.fetch_add(fresh.len() as u64 * GRANULE, Relaxed);
        self.counts.over_seams.fetch_add(over_seam.len() as u64, Relaxed);
        for g in fresh {
            let (heap, tile) = b.places[&g];
            let cpu = b.heaps[heap as usize].there().cpu + tile as usize * GRANULE as usize;
            if instead && self.shown_at(g) != 0 {
                // (What else lies there and was never announced is there still. If some of it cannot be read, nobody ever wrote it.)
                // SAFETY: memory of ours that nobody else has yet.
                files::copied(g * GRANULE, unsafe { std::slice::from_raw_parts_mut(cpu as *mut u8, GRANULE as usize) });
                self.counts.instead.fetch_add(1, Relaxed);
            }
            self.set_granule(g, cpu);
            self.part_of(g / PER).shown_at[(g % PER) as usize].store(0, Release);
        }
        for g in over_seam {
            self.set_also_before(g, true);
        }
        self.counts.mapping_us.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Mapping, began.elapsed());
        Ok(())
    }

    /// Shows the runs' tiles in their windows. Queues that run lists wait for it ([`Mapper::before`]); nobody does here.
    fn map(&self, b: &mut Backing, mut runs: Vec<Run>) -> Result<(), String> {
        if runs.is_empty() {
            return Ok(());
        }
        // (A call takes as many as there are of one window and one heap, and costs as much as for one.)
        let of = |r: &Run| (r.window, r.earlier, r.heap);
        runs.sort_by_key(of);
        for some in runs.chunk_by(|a, b| of(a) == of(b)) {
            let w = self.window_from(some[0].window, some[0].earlier)?;
            let rows: Vec<Row> = some.iter().map(|r| Row { to: r.to, from: r.from, tiles: r.tiles }).collect();
            self.mapper.map(&w.resource, Some(&b.heaps[some[0].heap as usize].there().heap), &rows);
        }
        for r in &runs {
            for i in 0..r.tiles {
                let (place, tile) = ((r.window as u32, r.earlier as u8, r.to + i), (r.heap, r.from + i));
                b.shown.insert(place, tile);
                if let Some(shows) = b.heaps[r.heap as usize].shows.get_mut(tile.1 as usize) {
                    if shows.len() > 4 {
                        shows.retain(|p| *p != place && b.shown.get(p) == Some(&tile));
                    }
                    shows.push(place);
                }
            }
        }
        self.counts.mappings.fetch_add(runs.len() as u64, Relaxed);
        Ok(())
    }

    /// Memory of its own behind the block of the engine's frames, for good; it returns where the processor finds it, in one piece. (Once.) The
    /// first `named` bytes are the arena's pages, with constants in them. What lies before `read` the processor only writes: that is memory
    /// of the card. The rest it reads too (lists of things placed in the world, for one, some thousands a frame): that is ordinary memory for
    /// the processor and other memory for the card, which gets there what the engine is done with ([`Self::written_back`]).
    pub(crate) fn arena(&self, address: u64, len: u64, named: u64, read: u64) -> Result<usize, String> {
        if address % GRANULE != 0 || !Self::holds(address, len) || address / STEP != (address + len - 1) / STEP {
            return Err(format!("an arena of {len} bytes at {address:#x} does not begin on a granule of one window"));
        }
        let tiles = len.div_ceil(GRANULE);
        let mut b = self.lock();
        let (from, to) = (address / GRANULE, address / GRANULE + tiles);
        if (from..to).any(|g| b.places.contains_key(&g)) || self.arena.get().is_some() {
            return Err("something lies in the arena already".into());
        }
        // (The tile both kinds share is of the second.)
        let card = (read / GRANULE).min(tiles);
        let own = tiles - card;
        let heaps = self.in_a_row(card * GRANULE, own * GRANULE)?;
        let cpu = heaps[0].1.cpu;
        let on_card = if heaps.len() == 2 || own == 0 { card * GRANULE } else { 0 };
        let copy = (own != 0).then(|| self.heap(own * GRANULE)).transpose()?;
        // SAFETY: two mappings that stay (below), on 64 KiB each; memory of a new heap is nought.
        let cached = copy.as_ref().map(|c| unsafe { Cached::new(cpu + (card * GRANULE) as usize, c.cpu, (own * GRANULE) as usize) });
        let first = b.heaps.len() as u32;
        b.heaps.extend(heaps.into_iter().map(|(_, h)| Tiles::whole(h)));
        let second = b.heaps.len() as u32;
        b.heaps.extend(copy.map(Tiles::whole));
        let mut runs = Vec::new();
        for (heap, tile, count) in [(first, 0, card), (second, card, own)].into_iter().filter(|(.., count)| *count != 0) {
            runs.push(Run { window: address / STEP, earlier: 0, to: (address % STEP / GRANULE + tile) as u32, heap, from: 0, tiles: count as u32 });
            for t in 0..count {
                b.places.insert(from + tile + t, (heap, t as u32));
                runs.extend(self.seen_earlier(from + tile + t).map(|(window, earlier, to)| Run { window, earlier, to, heap, from: t as u32, tiles: 1 }));
            }
        }
        self.map(&mut b, runs)?;
        for (tile, g) in (from..to).enumerate() {
            *b.held.entry(g).or_default() += 1;
            self.set_granule(g, cpu + tile * GRANULE as usize);
        }
        drop(b);
        let short = self.short(address, named).unwrap_or(0);
        let _ = self.arena.set(Arena { cpu: cpu as u64, address, len, named, short, on_card, cached });
        Ok(cpu)
    }

    /// Reserves a contiguous stretch of low (`< SHORT`) addresses before transient aliases can consume them, without allocating VRAM yet.
    pub(super) fn reserve_near(&self, bytes: u64) -> Result<Near, String> {
        let count = bytes.div_ceil(GRANULE);
        let mut b = self.lock();
        let second = b.second.as_mut().ok_or("no low addresses are to be had")?;
        if u64::from(second.used) + count > u64::from(second.granules) {
            return Err(format!("{} MiB of low addresses are too few", u64::from(second.granules) * GRANULE >> 20));
        }
        let short = second.from + u64::from(second.used) * GRANULE;
        self.window(short / STEP)?;
        second.used += count as u32;
        Ok(Near { short, count: count as u32 })
    }

    /// Backs a previously reserved [`Near`] range with a `GPU_UPLOAD` heap on demand.
    pub(super) fn back_near(&self, range: &Near) -> Result<Mapped, String> {
        self.map_near(range, self.heap(u64::from(range.count) * GRANULE)?)
    }

    fn map_near(&self, range: &Near, h: Heap) -> Result<Mapped, String> {
        let Near { short, count } = *range;
        let (resource, cpu) = (h._whole.clone(), h.cpu);
        let mut b = self.lock();
        let n = b.heaps.len() as u32;
        b.heaps.push(Tiles::whole(h));
        self.map(&mut b, vec![Run { window: short / STEP, earlier: 0, to: (short % STEP / GRANULE) as u32, heap: n, from: 0, tiles: count }])?;
        // SAFETY: a plain question.
        Ok(Mapped { va: unsafe { resource.GetGPUVirtualAddress() }, cpu, resource, bytes: u64::from(count) * GRANULE, short, _heap: None })
    }

    /// Memory of ours the processor writes in place, with an address below [`SHORT`] too: what is written there the programs can name.
    pub(crate) fn near(&self, bytes: u64) -> Result<Mapped, String> {
        let h = self.heap(bytes.div_ceil(GRANULE) * GRANULE)?;
        let range = self.reserve_near(bytes)?;
        self.map_near(&range, h)
    }

    /// An address below [`SHORT`] that means the same bytes: the address itself where it is one. `None`: they have none (the title's own
    /// memory shown in place has one address only, and the window over that shows nothing).
    pub(crate) fn short(&self, address: u64, len: u64) -> Option<u64> {
        if self.shown(address).is_some() {
            return None;
        }
        if address + len <= SHORT {
            return Some(address);
        }
        if let Some(b) = self.arena.get()
            && address.wrapping_sub(b.address) < b.named
        {
            return (b.short != 0).then(|| b.short + (address - b.address));
        }
        let found = self.second(address, len);
        if found.is_none() {
            self.counts.no_second.fetch_add(1, Relaxed);
        }
        found
    }

    fn second(&self, address: u64, len: u64) -> Option<u64> {
        if !Self::holds(address, len) || self.shown(address).is_some() {
            return None;
        }
        let first = address / GRANULE;
        let count = ((address + len.max(1) - 1) / GRANULE - first + 1) as u32;
        // Constants of a draw, nearly always: inside one granule that has its second address already.
        let alone = if count == 1 { self.part(first / PER).map(|p| &p.second[(first % PER) as usize]) } else { None };
        if let Some(n) = alone.map(|a| a.load(Acquire)).filter(|&n| n != 0) {
            return Some(self.second_from + u64::from(n - 1) * GRANULE + address % GRANULE);
        }
        let mut b = self.lock();
        let b = &mut *b;
        let second = b.second.as_mut()?;
        let (from, window) = (second.from, second.from / STEP);
        let place = |n: u32| Some(from + u64::from(n) * GRANULE + address % GRANULE);
        let known = |n: u32| {
            if let Some(a) = alone {
                a.store(n + 1, Release);
            }
        };
        if let Some(&n) = second.of.get(&(first, count)) {
            known(n);
            return place(n);
        }
        let n = match second.free.get_mut(&count).and_then(Vec::pop) {
            Some(n) => n,
            None if second.used + count <= second.granules => {
                second.used += count;
                second.used - count
            }
            None => return None,
        };
        let mut runs = Vec::new();
        for (k, g) in (first..first + u64::from(count)).enumerate() {
            second.at.entry(g).or_default().push(n + k as u32);
            // (Without memory yet: it is shown here too as soon as it has some.)
            if let Some(&(heap, tile)) = b.places.get(&g) {
                runs.push(Run { window, earlier: 0, to: ((from % STEP) / GRANULE) as u32 + n + k as u32, heap, from: tile, tiles: 1 });
            }
        }
        second.of.insert((first, count), n);
        self.counts.second.fetch_add(u64::from(count), Relaxed);
        self.window(window).ok()?;
        if !runs.is_empty() {
            self.map(b, runs).ok()?;
        }
        known(n);
        place(n)
    }

    /// Memory of the card and ordinary memory behind it, in one piece for the processor. (Heaps made one after the other are mapped so unless
    /// something else is mapped in between.) Else ordinary memory for all of it: slower for the card, and right.
    fn in_a_row(&self, card: u64, own: u64) -> Result<Vec<(u64, Heap)>, String> {
        let ordinary = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        if own == 0 {
            return Ok(vec![(card, self.heap(card)?)]);
        }
        if card != 0 {
            // (What does not fit is kept until the end: it fills the holes between others' addresses that the next would go to.)
            let mut others = Vec::new();
            while others.len() < 64 && (others.len() as u64 + 1) * (card + own) <= TRIED {
                // (Stays until both heaps are mapped.)
                let _taken = sure_row_enabled().then(|| Taken::around(card + own, card.min(own)));
                let (a, b) = (self.heap(card)?, self.heap_of(own, ordinary, D3D12_HEAP_FLAG_NONE)?);
                if b.cpu == a.cpu + card as usize {
                    tracing::info!("PC renderer: the frames' data: the card's memory and ordinary memory lie in a row at try {}", others.len() + 1);
                    return Ok(vec![(card, a), (own, b)]);
                }
                others.push((a, b));
            }
        }
        tracing::warn!("PC renderer: the frames' data lies in ordinary memory alone, which the card reads slowly: no two heaps came to lie in a row");
        Ok(vec![(card + own, self.heap_of(card + own, ordinary, D3D12_HEAP_FLAG_NONE)?)])
    }

    fn heap(&self, bytes: u64) -> Result<Heap, String> {
        self.heap_of(bytes, UPLOAD, D3D12_HEAP_FLAG_NONE)
    }

    fn heap_of(&self, bytes: u64, properties: D3D12_HEAP_PROPERTIES, flags: D3D12_HEAP_FLAGS) -> Result<Heap, String> {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: bytes,
            Properties: properties,
            Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | flags,
        };
        let (mut heap, mut whole): (Option<ID3D12Heap>, Option<ID3D12Resource>) = (None, None);
        // SAFETY: plain creations; the whole heap as one buffer gives the processor's address of it, mapped for good.
        unsafe {
            if properties.Type == D3D12_HEAP_TYPE_GPU_UPLOAD && card::in_place(&self.device) == card::InPlace::Driver {
                heap = Some(super::nvapi::heap(&self.device, bytes, flags)?);
            } else {
                self.device.CreateHeap(&desc, &mut heap).map_err(err("a heap"))?;
            }
            let heap = heap.ok_or("no heap")?;
            if properties.MemoryPoolPreference != D3D12_MEMORY_POOL_L0 {
                card::stays(&self.device, &heap, false);
            }
            self.device
                .CreatePlacedResource(&heap, 0, &buffer_desc(bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), D3D12_RESOURCE_STATE_COMMON, None, &mut whole)
                .map_err(err("a heap's buffer"))?;
            let whole = whole.ok_or("no buffer over the heap")?;
            let mut cpu = std::ptr::null_mut();
            whole.Map(0, None, Some(&mut cpu)).map_err(err("a heap's mapping"))?;
            let now = self.counts.heaps.fetch_add(bytes, Relaxed) + bytes;
            self.counts.heaps_most.fetch_max(now, Relaxed);
            Ok(Heap { heap, _whole: whole, cpu: cpu as usize, l0: false })
        }
    }

    /// Allocates a cold-spill system RAM (`MEMORY_POOL_L0`, `WRITE_BACK`) heap outside VRAM `counts.heaps`.
    fn heap_l0_spill(&self, bytes: u64) -> Result<Heap, String> {
        let properties = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: bytes,
            Properties: properties,
            Alignment: D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED,
        };
        let (mut heap, mut whole): (Option<ID3D12Heap>, Option<ID3D12Resource>) = (None, None);
        // SAFETY: plain creations on live device; mapped for the lifetime of `Heap`.
        unsafe {
            self.device.CreateHeap(&desc, &mut heap).map_err(err("an L0 spill heap"))?;
            let heap = heap.ok_or("no L0 spill heap")?;
            self.device
                .CreatePlacedResource(&heap, 0, &buffer_desc(bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS), D3D12_RESOURCE_STATE_COMMON, None, &mut whole)
                .map_err(err("an L0 spill heap's buffer"))?;
            let whole = whole.ok_or("no buffer over the L0 spill heap")?;
            let mut cpu = std::ptr::null_mut();
            whole.Map(0, None, Some(&mut cpu)).map_err(err("an L0 spill heap's mapping"))?;
            let now = self.counts.l0_heaps.fetch_add(bytes, Relaxed) + bytes;
            self.counts.l0_heaps_most.fetch_max(now, Relaxed);
            Ok(Heap { heap, _whole: whole, cpu: cpu as usize, l0: true })
        }
    }

    /// Where the processor finds the byte at a title address (as far as its granule goes).
    #[inline]
    pub(crate) fn pointer(&self, address: u64) -> Option<*mut u8> {
        if address >= SPAN {
            return None;
        }
        if self.shown(address).is_some() {
            return Some(address as *mut u8);
        }
        let base = self.granule(address / GRANULE);
        (base != 0).then(|| (base + (address % GRANULE) as usize) as *mut u8)
    }

    /// Copies the bytes at a title address to `to`. `false`: there is no memory behind some of them.
    ///
    /// # Safety
    /// `to` has room for `len` bytes, and nobody writes the bytes meanwhile.
    pub(crate) unsafe fn read(&self, address: u64, to: *mut u8, len: u64) -> bool {
        let mut done = 0;
        while done < len {
            let at = address + done;
            let n = (GRANULE - at % GRANULE).min(len - done);
            let _io = self.io_lock.read().unwrap_or_else(|e| e.into_inner());
            let Some(from) = self.pointer(at) else { return false };
            // SAFETY: inside one granule, which has memory and is pinned by `_io`; the caller's for the other side.
            unsafe { std::ptr::copy_nonoverlapping(from, to.add(done as usize), n as usize) };
            done += n;
        }
        true
    }

    /// Copies the processor's bytes at `from` to a title address on the card.
    ///
    /// # Safety
    /// `from` is readable for `len` bytes.
    pub(crate) unsafe fn write(&self, address: u64, from: *const u8, len: u64) -> Result<(), String> {
        self.back(address, len)?;
        let mut done = 0u64;
        while done < len {
            let at = address + done;
            let n = (GRANULE - at % GRANULE).min(len - done);
            // SAFETY: `n` bytes stay in the granule; the source is the caller's.
            let src = unsafe { from.add(done as usize) };
            let mut wrote = false;
            for attempt in 0..2 {
                {
                    let _io = self.io_lock.read().unwrap_or_else(|e| e.into_inner());
                    if let Some(to) = self.pointer(at) {
                        // (Memory shown in place is its own source.)
                        if src != to {
                            // SAFETY: as above; what is not the same place does not overlap, and `_io` pins `to`.
                            unsafe { std::ptr::copy_nonoverlapping(src, to, n as usize) };
                            if let Some(p) = self.part(at / STEP) {
                                p.written[(at % STEP / GRANULE) as usize].fetch_add(1, Release);
                            }
                        }
                        wrote = true;
                        break;
                    }
                }
                if attempt == 0 {
                    // (It begins in the title's memory, and nobody asked for the rest of it there.)
                    // Acquire `backing` outside `io_lock` to preserve strict lock ordering.
                    self.back(at, n)?;
                }
            }
            if !wrote {
                return Err("a granule without memory".into());
            }
            done += n;
        }
        self.in_place(address, len);
        self.counts.writes.fetch_add(1, Relaxed);
        self.counts.written.fetch_add(len, Relaxed);
        Ok(())
    }

    /// The counters in one line.
    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let mib = |v: &AtomicU64| v.load(Relaxed) >> 20;
        let (for_good, (dealt, empty, half)) = {
            let b = self.lock();
            let of = b.heaps.iter().filter(|t| t.heap.is_some() && !t.shows.is_empty() && !t.l0);
            let heaps = of.fold((0, 0, 0), |(n, empty, half), t| {
                let used = u64::from(t.used) * GRANULE;
                (n + (self.heap_bytes >> 20), empty + u64::from(used == 0), half + u64::from(used != 0 && used < self.heap_bytes / 2))
            });
            (b.meant.values().filter(|m| m.named.is_some()).count(), heaps)
        };
        format!(
            "space: {} MiB behind addresses, {} MiB in heaps ({dealt} of them dealt out in pieces: {empty} heaps empty, {half} not half full; {} made ahead, {} \
             when needed at once; at most {}; {} went back; {} mappings, {} ms, {} granules over a seam), {} writes with {} MiB, {} outside; title memory shown in place: {} blocks, {} MiB, {} opened by their address, {} refused; {} granules of it got the card's instead, {} are named by addresses alone, {} buffers of the card's lay there with others",
            (c.backed.load(Relaxed) - c.given_back.load(Relaxed)) >> 20,
            mib(&c.heaps),
            c.ahead.load(Relaxed),
            c.at_once.load(Relaxed),
            mib(&c.heaps_most),
            c.heaps_gone.load(Relaxed),
            c.mappings.load(Relaxed),
            c.mapping_us.load(Relaxed) / 1000,
            c.over_seams.load(Relaxed),
            c.writes.load(Relaxed),
            mib(&c.written),
            c.outside.load(Relaxed),
            c.shows.load(Relaxed),
            mib(&c.shown),
            c.by_address.load(Relaxed),
            c.not_shown.load(Relaxed),
            c.instead.load(Relaxed),
            for_good,
            c.with_others.load(Relaxed)
        ) + &format!(
            "; {} granules with a second address, {} constants without one, {} granules in windows for texels of 12 bytes",
            c.second.load(Relaxed),
            c.no_second.load(Relaxed),
            c.earlier.load(Relaxed)
        )
            + &self.arena.get().map_or(String::new(), |b| {
                let cached = b.cached.as_ref().map_or(String::new(), |c| format!(", the last {} MiB with a copy on the card: {}", c.len() >> 20, c.line()));
                format!("; the frames' data: {} MiB of the card's and {} MiB of ordinary memory{cached}", b.on_card >> 20, (b.len - b.on_card) >> 20)
            })
            + &self.turns_line()
            + &self.compact_line()
            + "; "
            + &self.mapper.line()
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};

    use super::*;
    use crate::render::testgpu::Gpu;

    /// Different bytes for every place: a command that takes a wrong one must not find the same.
    fn bytes_of(n: usize, len: u32) -> Vec<u8> {
        (0..len).map(|i| (i.wrapping_mul(31).wrapping_add(n as u32 * 0x9e37) >> 3) as u8 ^ n as u8).collect()
    }

    #[test]
    fn what_lies_high_has_a_short_address_with_the_same_bytes() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let gib = 1u64 << 30;
        assert_eq!(space.short(0x2ff3_0100, 256), Some(0x2ff3_0100), "what is low is its own");
        // Written first, then named; named first, then written; over a granule's end.
        let places = [(5 * gib + 0x100, 256u64), (9 * gib + 0x2_0400, 1024), (7 * gib + GRANULE - 512, 1024)];
        let all: Vec<Vec<u8>> = places.iter().enumerate().map(|(n, p)| bytes_of(n, p.1 as u32)).collect();
        // SAFETY: our own vectors, here and below.
        unsafe { space.write(places[0].0, all[0].as_ptr(), places[0].1) }.expect("written");
        let short: Vec<u64> = places.iter().map(|&(a, n)| space.short(a, n).expect("a short address")).collect();
        for (n, &(address, len)) in places.iter().enumerate().skip(1) {
            unsafe { space.write(address, all[n].as_ptr(), len) }.expect("written");
        }
        for (n, &(address, len)) in places.iter().enumerate() {
            assert!(short[n] + len <= SHORT && short[n] % GRANULE == address % GRANULE);
            let (window, at) = space.place(short[n]).expect("a window");
            assert!(gpu.read_buffer(window, at, len) == all[n], "place {n}: other bytes at its short address");
            assert_eq!(space.short(address, len), Some(short[n]), "it stays the same");
        }
        // Another in the same granule shares it, found without the lock.
        {
            let _held = space.lock();
            assert_eq!(space.short(places[0].0 + 256, 256), Some(short[0] + 256));
        }
        assert_eq!(space.counts.second.load(Relaxed), 4);
        // Memory that goes takes its second address along, and what comes there next is seen there again.
        space.hold(places[0].0, 256).expect("held");
        space.let_go(places[0].0, 256);
        (0..FRAMES + 1).for_each(|_| space.frame());
        assert_eq!(space.counts.second.load(Relaxed), 3);
        let again = bytes_of(9, 256);
        assert_eq!(space.part(places[0].0 / STEP).unwrap().second[(places[0].0 % STEP / GRANULE) as usize].load(Relaxed), 0);
        let named = space.short(places[0].0, 256).expect("a short address");
        unsafe { space.write(places[0].0, again.as_ptr(), 256) }.expect("written");
        let (window, at) = space.place(named).expect("a window");
        assert!(gpu.read_buffer(window, at, 256) == again);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
        println!("{}", space.line());
    }

    #[test]
    fn what_the_processor_writes_the_card_reads_at_the_same_address_and_back() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let gib = 1u64 << 30;
        // Over a granule's end, the same places 4 GiB apart, over the seam of two windows, right behind it, and at the top.
        let places =
            [gib + 4, 5 * gib + 4, 9 * gib + 4, 5 * GRANULE - 8, 4 * gib + 12, 6 * gib - 32_768, 6 * gib + 16_384, 31 * gib, 2925 * gib + 8, SPAN - 70_000];
        let all: Vec<Vec<u8>> = (0..places.len()).map(|n| bytes_of(n, 70_000)).collect();
        for (&address, bytes) in places.iter().zip(&all) {
            // SAFETY: our own vector.
            unsafe { space.write(address, bytes.as_ptr(), bytes.len() as u64) }.expect("written");
        }
        // The place behind the seam was written last, through the other window, and lies inside the one over it.
        let mut over = all[5].clone();
        over[49_152..].copy_from_slice(&all[6][..70_000 - 49_152]);
        for (n, &address) in places.iter().enumerate() {
            let want = if n == 5 { &over } else { &all[n] };
            let (window, at) = space.place(address).expect("a window");
            assert!(gpu.read_buffer(window, at, 70_000) == *want, "place {n} at {address:#x}: the card read something else");
        }
        // The card writes, the processor reads its bytes in place.
        for (n, &address) in places.iter().enumerate().filter(|(n, _)| *n != 6) {
            let turned: Vec<u8> = all[n].iter().map(|b| !b).collect();
            let (window, at) = space.place(address).expect("a window");
            gpu.write_buffer(window, at, &turned);
            let p = space.pointer(address).expect("memory");
            // SAFETY: the first bytes, inside the granule.
            let first = unsafe { std::slice::from_raw_parts(p, 8) }.to_vec();
            assert_eq!(first, turned[..8], "at {address:#x}, read in place");
        }
        assert!(space.counts.over_seams.load(Relaxed) == 1 && space.back(SPAN - 4, 8).is_err() && !Space::holds(0, 4));
        assert!(space.place(60 * gib).is_none() && space.va(60 * gib) == 0);
        assert!(space.place_of_any(60 * gib + 8).is_some_and(|p| p.1 == 8) && !space.backed(60 * gib, 4) && space.place_of_any(SPAN).is_none());
        println!("{}", space.line());
    }

    /// A buffer goes, another comes to its place and goes as well: lists in flight still read that one, however long ago the first one went.
    #[test]
    fn memory_that_was_left_twice_stays_as_long_as_after_the_second_time() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let a = 3u64 << 30;
        for between in 0..FRAMES {
            space.hold(a, 100).expect("held");
            space.let_go(a, 100);
            space.hold(a, 200).expect("held again");
            (0..between).for_each(|_| space.frame());
            space.let_go(a, 200);
            for n in 0..FRAMES {
                assert!(space.backed(a, 4), "gone {n} frames after it was left, {between} after it was left before");
                space.frame();
            }
            assert!(!space.backed(a, 4), "nobody has it any more");
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn memory_goes_with_the_last_buffer_and_serves_the_next() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let (a, b) = (3u64 << 30, 40u64 << 30);
        // Two buffers share a granule; the first one's end leaves it to the other.
        space.hold(a, 3 * GRANULE + 100).expect("held");
        space.hold(a + 3 * GRANULE + 256, 1000).expect("held");
        space.let_go(a, 3 * GRANULE + 100);
        for _ in 0..FRAMES {
            assert!(space.backed(a, 4), "lists in flight still read it");
            space.frame();
        }
        assert!(!space.backed(a, 4) && !space.backed(a + 2 * GRANULE, 4) && space.backed(a + 3 * GRANULE, 1256));
        // Held again before it left: it stays.
        space.let_go(a + 3 * GRANULE + 256, 1000);
        space.hold(a + 3 * GRANULE, 8).expect("held");
        (0..2 * FRAMES).for_each(|_| space.frame());
        assert!(space.backed(a + 3 * GRANULE, 8));
        // What was given back serves another address, and the first one gets other memory when it is used again.
        let all: Vec<Vec<u8>> = (0..2).map(|n| bytes_of(n + 40, 3 * GRANULE as u32)).collect();
        for (&address, bytes) in [b, a].iter().zip(&all) {
            // SAFETY: our own vector.
            unsafe { space.write(address, bytes.as_ptr(), bytes.len() as u64) }.expect("written");
        }
        for (&address, bytes) in [b, a].iter().zip(&all) {
            let (window, at) = space.place(address).expect("a window");
            assert!(gpu.read_buffer(window, at, bytes.len() as u64) == *bytes, "at {address:#x}");
        }
        assert_eq!((space.counts.heaps.load(Relaxed), space.counts.given_back.load(Relaxed)), (HEAP, 3 * GRANULE));
        println!("{}", space.line());
    }

    #[test]
    fn gate4_space_tight_spare_matches_low_no_pingpong() {
        let tight_spare_tiles = SPARE_TIGHT * (HEAP_TIGHT / GRANULE) as usize;
        assert!(
            tight_spare_tiles >= LOW_TIGHT,
            "SPARE_TIGHT ({tight_spare_tiles} tiles) must be >= LOW_TIGHT ({LOW_TIGHT} tiles) to prevent allocate/free ping-pong"
        );
        assert_eq!(HEAP_TIGHT % GRANULE, 0);
        assert!(HEAP_TIGHT < HEAP);
    }

    /// Gate 4 RTX 4050 measurement: compares 4 MiB vs 2 MiB vs 1 MiB `Space` heaps under realistic
    /// scattered city streamed-buffer churn (allocate, drive away freeing 65% scattered, re-allocate).
    #[test]
    #[ignore = "a measurement"]
    fn gate4_heap_size_fragmentation_bench() {
        let Some(gpu) = Gpu::get() else { return };
        println!("=== GATE 4 SPACE HEAP-SIZE FRAGMENTATION BENCH (RTX 4050) ===");
        for heap_mib in [4u64, 2, 1] {
            let space = Space::new_with_heap_bytes(&gpu.device, heap_mib << 20).expect("space");
            let mut rng: u64 = 0x9E37_79B9_7F4A_7C15;
            let mut next = |n: u64| -> u64 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng % n
            };
            let t0 = std::time::Instant::now();
            let mut live: Vec<(u64, u64)> = Vec::new();
            let mut cursor: u64 = 4u64 << 30;
            // Phase 1: Initial city load (~480 buffers, ~120 MiB mixed 64 KiB .. 1 MiB).
            for _ in 0..480 {
                let granules = match next(10) {
                    0..=5 => 1 + next(3),
                    6..=8 => 4 + next(6),
                    _ => 10 + next(8),
                };
                let len = granules * GRANULE;
                space.hold(cursor, len).expect("hold");
                live.push((cursor, len));
                cursor += len + GRANULE;
            }
            // Phase 2: 200 frames of driving through city — scattered evictions + new streams.
            for frame in 0..200u64 {
                // Free ~12 older scattered buffers per frame (simulating objects leaving frustum/distance).
                for _ in 0..12 {
                    if live.len() > 220 {
                        let pick = (next(live.len() as u64 / 2)) as usize;
                        let (a, l) = live.swap_remove(pick);
                        space.let_go(a, l);
                    }
                }
                // Stream in ~10 new buffers per frame.
                for _ in 0..10 {
                    let granules = match next(10) {
                        0..=5 => 1 + next(3),
                        6..=8 => 4 + next(6),
                        _ => 10 + next(8),
                    };
                    let len = granules * GRANULE;
                    space.hold(cursor, len).expect("hold");
                    live.push((cursor, len));
                    cursor += len + GRANULE;
                }
                space.frame();
                if frame % 16 == 0 {
                    space.mapper.tell().expect("tell");
                }
            }
            // Flush leaving queue + empty heap retirement window.
            for _ in 0..(KEPT_TIGHT + FRAMES + 5) {
                space.frame();
            }
            space.mapper.settle();
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1e3;
            let live_mib = (space.counts.backed.load(Relaxed) - space.counts.given_back.load(Relaxed)) as f64 / (1024.0 * 1024.0);
            let b = space.lock();
            let (mut dealt_mib, mut empty, mut half) = (0u64, 0u64, 0u64);
            for t in b.heaps.iter().filter(|t| t.heap.is_some() && !t.shows.is_empty()) {
                dealt_mib += heap_mib;
                let used = u64::from(t.used) * GRANULE;
                if used == 0 {
                    empty += 1;
                } else if used < (heap_mib << 20) / 2 {
                    half += 1;
                }
            }
            drop(b);
            let slack_mib = dealt_mib as f64 - live_mib;
            let slack_pct = if dealt_mib > 0 { 100.0 * slack_mib / dealt_mib as f64 } else { 0.0 };
            println!(
                "HEAP={heap_mib} MiB | live={live_mib:6.1} MiB | dealt={dealt_mib:4} MiB | slack={slack_mib:5.1} MiB ({slack_pct:4.1}%) | empty={empty:2} <half={half:3} | heaps_gone={} | maps={} ({:.1} ms map) | total={elapsed_ms:6.1} ms",
                space.counts.heaps_gone.load(Relaxed),
                space.counts.mappings.load(Relaxed),
                space.counts.mapping_us.load(Relaxed) as f64 / 1000.0,
            );
            for (a, l) in live {
                space.let_go(a, l);
            }
            for _ in 0..(KEPT_TIGHT + FRAMES + 5) {
                space.frame();
            }
            space.mapper.settle();
            assert_eq!(gpu.complaints(), Vec::<String>::new());
        }
    }

    /// Times for people: what heaps of several sizes cost.
    #[test]
    #[ignore = "a measurement"]
    fn what_a_heap_costs() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let window = space.window(9).expect("a window").resource.clone();
        for mib in [1u64, 2, 4, 8, 16, 64] {
            let (bytes, count) = (mib << 20, (512 / mib).min(128));
            let began = std::time::Instant::now();
            let heaps: Vec<Heap> = (0..count).map(|_| space.heap_of(bytes, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED).expect("a heap")).collect();
            let made = began.elapsed();
            let mut b = space.lock();
            let first = b.heaps.len() as u32;
            b.heaps.extend(heaps.into_iter().map(Tiles::whole));
            let tiles = (bytes / GRANULE) as u32;
            let began = std::time::Instant::now();
            for n in 0..count as u32 {
                space.map(&mut b, vec![Run { window: 9, earlier: 0, to: 0, heap: first + n, from: 0, tiles: tiles.min(16) }]).expect("mapped");
                space.mapper.tell().expect("told");
            }
            let mapped = began.elapsed();
            crate::render::mapper::tests::before(&gpu.device, &gpu.queue);
            gpu.run(|_| {});
            let gone: Vec<Tiles> = b.heaps.split_off(first as usize);
            drop(b);
            let began = std::time::Instant::now();
            drop(gone);
            let each = |d: std::time::Duration| d.as_secs_f64() * 1e6 / count as f64;
            println!("{mib:3} MiB, {count:3} of them: made in {:6.0} us, mapped in {:5.0} us, gone in {:5.0} us each", each(made), each(mapped), each(began.elapsed()));
        }
        // Scattered tiles one by one, and all at once.
        {
            let heap = space.heap_of(HEAP, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED).expect("a heap");
            let rows: Vec<Row> = (0..32).map(|n| Row { to: 2 * n, from: 2 * n, tiles: 1 }).collect();
            let took = |rows: &[Row]| {
                let began = std::time::Instant::now();
                for _ in 0..100 {
                    space.mapper.map(&window, Some(&heap.heap), rows);
                    space.mapper.tell().expect("told");
                }
                began.elapsed().as_secs_f64() * 1e4
            };
            println!("a mapping's call with its signal {:.1} us, with 32 rows {:.1} us", took(&rows[..1]), took(&rows));
            space.mapper.settle();
        }
        drop(window);
        // Memory only the card sees, alone and with textures.
        for mib in [1u64, 2, 8, 64] {
            let count = (512 / mib).min(64);
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: mib << 20,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | D3D12_HEAP_FLAG_CREATE_NOT_ZEROED,
                ..Default::default()
            };
            let began = std::time::Instant::now();
            let all: Vec<ID3D12Heap> = (0..count)
                .map(|_| {
                    let mut h = None;
                    // SAFETY: a plain creation.
                    unsafe { gpu.device.CreateHeap(&desc, &mut h) }.unwrap();
                    h.unwrap()
                })
                .collect();
            let made = began.elapsed();
            let began = std::time::Instant::now();
            drop(all);
            let each = |d: std::time::Duration| d.as_secs_f64() * 1e6 / count as f64;
            println!("{mib:3} MiB of the card's alone: made in {:6.0} us, gone in {:5.0} us each", each(made), each(began.elapsed()));
        }
        for (name, side, format, flags) in [("1024 depth", 1024u32, 53u32, 2u32), ("2048 colour", 2048, 10, 1), ("2048 for shaders", 2048, 10, 4), ("256 for shaders", 256, 28, 4)] {
            let textures = super::super::textures::Textures::new(&gpu.device).unwrap();
            let shape = [3, 0, 0, 0, side, 0, side, 1 | 1 << 16, format, 1, 0, 0, flags, 0u32];
            let began = std::time::Instant::now();
            (0..32).for_each(|n| drop(textures.of(0x1000 * (n + 1), &shape).expect("a texture")));
            println!("{name}: {:.0} us each; {}", began.elapsed().as_secs_f64() * 1e6 / 32.0, textures.line().chars().take(40).collect::<String>());
        }
    }

    #[test]
    fn heaps_with_nothing_in_them_go_back_and_nothing_leads_to_them() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        // So many stay in any case: they are used by something, and let go at the end only.
        let spare = 60u64 << 30;
        space.hold(spare, SPARE as u64 * HEAP).expect("held");
        let there = || (space.counts.heaps.load(Relaxed) / HEAP - SPARE as u64, space.counts.heaps_gone.load(Relaxed));
        let frames = |n: u64| (0..n).for_each(|_| space.frame());
        let put = |address: u64, seed: usize, len: u32| {
            space.hold(address, len.into()).expect("held");
            let bytes = bytes_of(seed, len);
            // SAFETY: our own vector.
            unsafe { space.write(address, bytes.as_ptr(), len.into()) }.expect("written");
            bytes
        };
        let seen = |address: u64, len: u64| {
            let (window, at) = space.place(address).expect("a window");
            gpu.read_buffer(window, at, len)
        };
        // The first fills a heap. The second lies in two others, over a seam between two windows, and has a second address and one for texels
        // of twelve bytes.
        let (a, b, c) = (3u64 << 30, (40u64 << 30) - (1 << 20), 50u64 << 30);
        put(a, 1, HEAP as u32);
        let of_b = put(b, 2, (HEAP + 4 * GRANULE) as u32);
        let before = b / STEP * STEP + STEP;
        assert_eq!(before, 40 << 30);
        let short = space.short(b, 64).expect("a second address");
        assert!(seen(short, 64) == of_b[..64]);
        let (twelve, at, _) = (0..3).filter_map(|n| space.on_twelve(b + 4 * n, 24)).find(|(w, ..)| w.as_raw() != space.place(b).unwrap().0.as_raw()).expect("another window");
        assert_eq!(at % 12, 0);
        assert_eq!(there(), (3, 0));
        // Both go. The third lies in the first heap then, and takes the second address the second one had. (The spare ones are empty as well: of
        // all with nothing in them so many stay.)
        space.let_go(a, HEAP);
        space.let_go(b, HEAP + 4 * GRANULE);
        frames(FRAMES);
        let of_c = put(c, 3, 100);
        assert_eq!(space.short(c, 64), Some(short), "a second address is used again");
        assert!(seen(short, 64) == of_c[..64]);
        assert!(seen(b + GRANULE, 64) == of_b[GRANULE as usize..][..64], "nobody reads there, but it is still to be seen");
        space.let_go(spare, SPARE as u64 * HEAP);
        frames(FRAMES + KEPT - 1);
        assert_eq!(there(), (3, 0));
        frames(FRAMES + 1);
        // (When the queue has come by: it is told of what was mapped when lists are submitted.)
        assert_eq!(there(), (3, 0));
        gpu.run(|_| {});
        frames(1);
        assert_eq!(there(), (1, 2), "two of the fourteen empty ones went");
        for from in [b + GRANULE, before + GRANULE] {
            assert_eq!(seen(from, 64), vec![0; 64], "nothing is behind {from:#x}");
        }
        assert_eq!(gpu.read_buffer(twelve, at, 24), vec![0; 24]);
        assert!(seen(short, 64) == of_c[..64] && seen(c, 100) == of_c, "what leads elsewhere by now stays");
        // Used again, they have memory again, and a new heap has the number of one that went.
        let more = 2 + SPARE as u64;
        let of_b = put(b, 4, (more * HEAP) as u32);
        assert!(seen(b, 3 * HEAP / 2) == of_b[..(3 * HEAP / 2) as usize]);
        assert!(seen(before, 1 << 20) == of_b[1 << 20..2 << 20]);
        assert!(seen(b + (more - 1) * HEAP, 64) == of_b[((more - 1) * HEAP) as usize..][..64]);
        assert!(seen(short, 64) == of_c[..64]);
        assert_eq!((there(), space.lock().heaps.len()), ((3, 2), SPARE + 3));
        println!("{}", space.line());
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn heaps_are_made_ahead_and_let_go_by_another_thread() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        space.worker.store(true, Release);
        let c = &space.counts;
        let now = || [&c.ahead, &c.at_once, &c.heaps_gone].map(|n| n.load(Relaxed));
        // (The rounds of that thread, one by one.)
        let work = || while space.round(false).expect("a round") {};
        work();
        let low = (LOW as u64 * GRANULE).div_ceil(HEAP);
        assert_eq!(now(), [low, 0, 0]);
        // Whoever takes no more than is there makes nothing; what was taken is made up for. Who takes more makes the rest themselves.
        let a = 3u64 << 30;
        space.hold(a, low * HEAP).expect("held");
        assert_eq!(now(), [low, 0, 0]);
        work();
        assert_eq!(now(), [2 * low, 0, 0]);
        space.hold(a + (1 << 30), (low + 1) * HEAP).expect("held");
        assert_eq!(now(), [2 * low, 1, 0]);
        // Everything goes, in time; the frames only say so, and the thread does it.
        space.let_go(a, low * HEAP);
        space.let_go(a + (1 << 30), (low + 1) * HEAP);
        (0..FRAMES + KEPT).for_each(|_| space.frame());
        gpu.run(|_| {});
        std::thread::sleep(std::time::Duration::from_millis(50));
        space.frame();
        assert_eq!(now(), [2 * low, 1, 0]);
        work();
        assert_eq!(now(), [2 * low, 1, 2 * low + 1 - SPARE as u64]);
        assert_eq!(c.heaps.load(Relaxed), SPARE as u64 * HEAP);
        println!("{}", space.line());
        let said = gpu.complaints();
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn the_arena_is_the_cards_memory_in_one_piece() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        // The engine's own: 216 pages of 128 KiB.
        let (address, len) = (0x2ff3_0000u64, 216u64 << 17);
        // (What is read back begins inside a tile.)
        let cpu = space.arena(address, len, 40 << 17, (100 << 17) + 5000).expect("the arena");
        println!("{}", space.line());
        let bytes = bytes_of(77, 5_000_000);
        // SAFETY: inside the arena's mapping.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (cpu + 8_000_000) as *mut u8, bytes.len()) };
        let (window, at) = space.place(address + 8_000_000).expect("a window");
        assert!(gpu.read_buffer(window, at, bytes.len() as u64) == bytes, "the card read something else");
        assert!(space.in_arena(address) && space.in_arena(address + len - 1) && !space.in_arena(address + len) && !space.in_arena(address - 1));
        assert_eq!((space.title_address(cpu as u64 + 8_000_000), space.title_address(cpu as u64 + len)), (address + 8_000_000, cpu as u64 + len));
        assert_eq!((space.title_address(address), space.pointer(address + 70_000)), (address, Some((cpu + 70_000) as *mut u8)));
        assert!(space.arena(address, len, len, len).is_err() && space.arena(address + 4, 100, 100, 100).is_err());
        // Over the seam to what the processor reads too: the card sees that part when the engine says so.
        const BEFORE: usize = 3000;
        let seam = address + (100 << 17) - BEFORE as u64;
        let own = cpu + (seam - address) as usize;
        // SAFETY: inside the arena's mapping.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), own as *mut u8, 200_000) };
        let (window, at) = space.place(seam).expect("a window");
        let seen = gpu.read_buffer(window, at, 200_000);
        assert!(seen[..BEFORE] == bytes[..BEFORE] && seen[BEFORE..].iter().all(|b| *b == 0), "the card read something else before");
        // SAFETY: as above, and nobody writes there.
        assert!(unsafe { space.written_back(own, 200_000) } && !unsafe { space.written_back(cpu, 200_000) });
        assert!(gpu.read_buffer(window, at, 200_000) == bytes[..200_000], "the card read something else over the seam");
        // What is written for the engine there is seen at once.
        // SAFETY: memory of the test's.
        unsafe { space.write(seam + 50_000, bytes[7..].as_ptr(), 70_000) }.expect("written");
        assert!(gpu.read_buffer(window, at + 50_000, 70_000) == bytes[7..70_007], "the card read something else afterwards");
        // SAFETY: as above.
        assert!(unsafe { std::slice::from_raw_parts((own + 50_000) as *const u8, 70_000) } == &bytes[7..70_007], "the processor read something else");
        assert_eq!(space.arena.get().map(|b| b.on_card), Some(100 << 17), "the two heaps do not lie in a row");
        // All of it to be read, or nothing: one kind of memory.
        for read in [0, len] {
            let space = Space::new(&gpu.device).expect("the space");
            let cpu = space.arena(address, len, 1 << 17, read).expect("the arena");
            let last = cpu + len as usize - 4;
            // SAFETY: as above.
            assert_eq!(unsafe { (last as *mut u32).write(77); space.written_back(last, 4) }, read == 0);
            let (window, at) = space.place(address + len - 4).expect("a window");
            assert_eq!((gpu.read_buffer(window, at, 4), space.arena.get().map(|b| b.on_card)), (vec![77, 0, 0, 0], Some(read)));
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn an_address_and_a_view_reach_the_same_bytes() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let gib = 1u64 << 30;
        // SAFETY: a descriptor heap of our own, one shader-visible and one the clear reads; the buffers live to the end.
        unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                gpu.device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 8, Flags: flags, NodeMask: 0 })
                    .expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let size = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for (n, address) in [3 * gib + 256, 7 * gib + 256, 8 * gib - 4096, 127 * gib].into_iter().enumerate() {
                space.back(address, 8192).expect("backed");
                let (window, at) = space.place(address).expect("a window");
                let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: at / 4,
                            NumElements: 2048,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                let mut handle = plain.GetCPUDescriptorHandleForHeapStart();
                handle.ptr += n * size as usize;
                let mut shown = seen.GetCPUDescriptorHandleForHeapStart();
                shown.ptr += n * size as usize;
                gpu.device.CreateUnorderedAccessView(window, None, Some(&desc), handle);
                gpu.device.CreateUnorderedAccessView(window, None, Some(&desc), shown);
                let mut card = seen.GetGPUDescriptorHandleForHeapStart();
                card.ptr += n as u64 * u64::from(size);
                let value = 0xabcd_0000 + n as u32;
                gpu.run(|l| {
                    l.SetDescriptorHeaps(&[Some(seen.clone())]);
                    l.ClearUnorderedAccessViewUint(card, handle, window, &[value; 4], &[]);
                });
                let p = space.pointer(address).expect("memory").cast::<u32>();
                assert_eq!((p.read_volatile(), p.add(512).read_volatile()), (value, value), "a view at {address:#x}");
                gpu.run(|l| l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: space.va(address), Value: !value }, None));
                assert_eq!(p.read_volatile(), !value, "a write by address at {address:#x}");
            }
        }
    }

    /// Whatever comes first: the view, the memory, or other memory.
    #[test]
    fn texels_of_twelve_bytes_begin_on_any_four() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let gib = 1u64 << 30;
        // In the middle of a step, in its first granule, over a seam, high up: their windows begin on different remainders of 12.
        let all = [5 * gib + 0x1_2340, 6 * gib + 0x100, 8 * gib - GRANULE - 0x200, 3000 * gib + 0x77_7000];
        let len = 3 * GRANULE;
        let same = |n: usize, address: u64, bytes: &[u8]| {
            for more in [0, 4, 8] {
                let (buffer, at, room) = space.on_twelve(address + more, len - more).expect("a place");
                assert!(at % 12 == 0 && room >= len - more);
                let read = gpu.read_buffer(buffer, at, len - more);
                assert!(read == bytes[more as usize..], "buffer {n}, {more} bytes further on");
            }
        };
        for (n, &address) in all.iter().enumerate() {
            if n % 2 == 0 {
                // Looked at before it has memory: nothing, as a view of nothing shows.
                same(n, address, &vec![0; len as usize]);
            }
            space.hold(address, len).expect("held");
            let bytes = bytes_of(n + 70, len as u32);
            // SAFETY: our own vector.
            unsafe { space.write(address, bytes.as_ptr(), len) }.expect("written");
            same(n, address, &bytes);
        }
        // All of it goes, others take the tiles in another order, and the first come again.
        all.iter().for_each(|&a| space.let_go(a, len));
        (0..=FRAMES).for_each(|_| space.frame());
        space.hold(50 * gib, 5 * GRANULE).expect("held");
        for (n, &address) in all.iter().enumerate().rev() {
            assert!(!space.backed(address, 4));
            space.hold(address, len).expect("held");
            let bytes = bytes_of(n + 90, len as u32);
            // SAFETY: as above.
            unsafe { space.write(address, bytes.as_ptr(), len) }.expect("written");
            same(n, address, &bytes);
        }
        assert!(space.on_twelve(5 * gib + 2, 100).is_none() && space.on_twelve(SPAN, 12).is_none());
        assert_eq!(gpu.complaints(), Vec::<String>::new());
        println!("{}", space.line());
    }

    #[test]
    fn mapping_costs_little_and_writing_is_fast() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let t = std::time::Instant::now();
        space.back(1 << 30, 256 << 20).expect("backed");
        let backed = t.elapsed();
        let from = vec![7u8; 64 << 20];
        let t = std::time::Instant::now();
        // SAFETY: our own vector.
        unsafe { space.write((1 << 30) + 4096, from.as_ptr(), from.len() as u64) }.expect("written");
        let s = t.elapsed();
        println!("256 MiB backed in {backed:?}; 64 MiB written in {s:?} ({:.1} GB/s)", from.len() as f64 / s.as_secs_f64() / 1e9);
    }

    /// Ordinary memory behind a window, between two pieces of the card's: both sides see each other's bytes, and the processor reads it at its
    /// own speed.
    #[test]
    fn ordinary_memory_lies_behind_a_window_too() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let size = 32u64 << 20;
        let own = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let heaps = [space.heap(size).expect("card"), space.heap_of(size, own, D3D12_HEAP_FLAG_NONE).expect("ordinary"), space.heap(size).expect("card")];
        let cpus = heaps.each_ref().map(|h| h.cpu);
        println!("the processor's addresses: {:x?}", cpus);
        let at = 5 * STEP;
        let mut b = space.lock();
        let tiles = (size / GRANULE) as u32;
        let first = b.heaps.len() as u32;
        b.heaps.extend(heaps.into_iter().map(Tiles::whole));
        let runs: Vec<Run> = (0..3).map(|n| Run { window: at / STEP, earlier: 0, to: n * tiles, heap: first + n, from: 0, tiles }).collect();
        space.map(&mut b, runs).expect("mapped");
        drop(b);
        let window = space.window(at / STEP).expect("a window").resource.clone();
        // What the processor writes at the seams the card reads through the window, and back.
        for n in 0..3u64 {
            let bytes = bytes_of(n as usize + 3, 4096);
            let to = (cpus[n as usize] + size as usize - 4096) as *mut u8;
            // SAFETY: the end of a mapped heap.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, 4096) };
            assert!(gpu.read_buffer(&window, (n + 1) * size - 4096, 4096) == bytes, "piece {n}");
            let turned: Vec<u8> = bytes.iter().map(|b| !b).collect();
            gpu.write_buffer(&window, (n + 1) * size - 4096, &turned);
            // SAFETY: as above.
            assert!(unsafe { std::slice::from_raw_parts(to, 4096) } == turned, "piece {n} back");
        }
        assert_eq!(gpu.complaints(), Vec::<String>::new());
        for (n, name) in ["the card's memory", "ordinary memory"].into_iter().enumerate() {
            let began = std::time::Instant::now();
            let mut sum = 0u64;
            for i in 0..4096usize {
                // SAFETY: inside the heap.
                sum += u64::from(unsafe { ((cpus[n] + i * 64) as *const u32).read_volatile() });
            }
            let read = began.elapsed().as_nanos() / 4096;
            let mut to = vec![0u8; 1 << 18];
            let began = std::time::Instant::now();
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(cpus[n] as *const u8, to.as_mut_ptr(), to.len()) };
            println!("{name}: {read} ns a read, 256 KiB copied out of it in {} us ({})", began.elapsed().as_micros(), sum & 1);
        }
    }

    #[test]
    fn the_titles_own_memory_is_seen_from_both_sides() {
        let Some(gpu) = Gpu::get() else { return };
        // A piece as the title's heaps are made of, and memory from somewhere else: a reservation with two committed runs in it.
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        let piece = pieces::new(20 << 20, 0).expect("a piece") as u64;
        let runs = 0x11_0000_0000u64;
        // SAFETY: memory of our own at a low address, as the title's is.
        unsafe {
            assert!(!VirtualAlloc(Some(runs as *const _), 64 << 20, MEM_RESERVE, PAGE_READWRITE).is_null(), "the test's addresses are taken");
            for (from, len) in [(0u64, 20usize << 20), (24 << 20, 1 << 20)] {
                assert!(!VirtualAlloc(Some((runs + from) as *const _), len, MEM_COMMIT, PAGE_READWRITE | PAGE_WRITECOMBINE).is_null());
            }
        }
        for (n, at) in [piece, runs].into_iter().enumerate() {
            let space = Space::new(&gpu.device).expect("the space");
            let a = at + (3 << 20) + 100;
            let show = |address, len| space.show(address, len, Wants::Always("a test"));
            assert!(!space.is_shown(a) && show(a, 200_000).expect("shown") && space.backed(a, 200_000) && show(a + 8, 100).expect("shown"));
            // (A piece is opened as a whole, and of the other no more than the granules the bytes lie in. Shown are those, and no others.)
            let (more, end) = (space.is_shown(at + (4 << 20)), if n == 0 { 20 << 20 } else { (3 << 20) + 4 * GRANULE });
            assert_eq!((more, space.room(a), space.counts.by_address.load(Relaxed)), (false, at + end - a, n as u64));
            let bytes = bytes_of(n + 9, 200_000);
            // SAFETY: inside the committed run.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), a as *mut u8, bytes.len()) };
            let (buffer, place) = space.place(a).expect("a buffer");
            assert!(gpu.read_buffer(buffer, place, 200_000) == bytes, "the card read something else");
            let turned: Vec<u8> = bytes.iter().map(|b| !b).collect();
            gpu.write_buffer(buffer, place, &turned);
            // SAFETY: as above.
            assert!(unsafe { std::slice::from_raw_parts(a as *const u8, 200_000) } == turned, "the processor read something else");
            assert_eq!((space.pointer(a), space.va(a + 4) - space.va(a)), (Some(a as *mut u8), 4));
            for more in [0, 4, 8] {
                let far = a + 2 * GRANULE + more;
                let (buffer, place, room) = space.on_twelve(far, 4000).expect("a place for three floats");
                assert_eq!((place % 12, room), (0, space.room(far)));
                let from = (far - a) as usize;
                assert!(gpu.read_buffer(buffer, place, 4000) == turned[from..][..4000], "{more} bytes further on it is something else");
            }
            // Bytes over the end of what is shown: more is opened, if there is more. Behind the memory: nothing.
            let over = at + (3 << 20) + 4 * GRANULE - 1000;
            assert!(show(over, 5000).expect("shown") && space.backed(over, 5000) && space.backed(a, 200_000));
            assert!(show(at + (20 << 20) - 8, 100).is_err());
            assert_eq!(space.counts.shows.load(Relaxed), 1 + n as u64);
            // What has memory of the card keeps it.
            let card = 70u64 << 30;
            space.hold(card, 100).expect("held");
            assert_eq!(show(card, 100), Ok(false));
            assert_eq!(gpu.complaints(), Vec::<String>::new());
            println!("{}", space.line());
        }
        let space = Space::new(&gpu.device).expect("the space");
        let show = |address, len| space.show(address, len, Wants::Always("a test"));
        assert!(show(runs + (20 << 20) - 8, 100).is_err() && show(runs + (30 << 20), 4).is_err());
        assert!(show(runs + (24 << 20) + 64, 4096).expect("shown"));
        // A buffer with memory of the card in a piece, before the piece is opened: that comes to its place when the buffer has gone.
        let held = piece + 5 * GRANULE;
        space.hold(held, 100).expect("held");
        assert!(show(piece, 100).expect("shown") && !space.is_shown(held) && show(held, 8) == Ok(false));
        space.let_go(held, 100);
        (0..FRAMES + 1).for_each(|_| space.frame());
        assert!(!space.is_shown(held) && show(held, 8) == Ok(true) && space.is_shown(held));
        assert_eq!(space.counts.shows.load(Relaxed), 2, "a piece is opened once");
        drop(space);
        // SAFETY: our own allocation, no longer used.
        unsafe { VirtualFree(runs as *mut _, 0, MEM_RELEASE) }.expect("freed");
    }

    /// The engine writes a buffer's views before it says that it made it, so the title's memory can be shown where a buffer of the card's alone is
    /// about to lie. (It was shown for good, and 16 MiB around it: then the engine's largest buffers lay behind the bus, one after the other.)
    #[test]
    fn a_buffer_gets_the_cards_memory_where_nobody_needs_the_titles() {
        let Some(gpu) = Gpu::get() else { return };
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        let piece = pieces::new(16 << 20, 0).expect("a piece") as u64;
        let space = Space::new(&gpu.device).expect("the space");
        let at = |granule: u64| piece + granule * GRANULE;
        // The title's processor writes a granule.
        let fill = |granule: u64, seed: usize| {
            let bytes = bytes_of(seed, GRANULE as u32);
            // SAFETY: inside the piece.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at(granule) as *mut u8, bytes.len()) };
            bytes
        };
        let card_reads = |address: u64, len: u64| {
            let (buffer, place) = space.place(address).expect("a place");
            gpu.read_buffer(buffer, place, len)
        };
        // A view of bytes nobody has said anything about: their granules are the title's memory, no others, and nobody insists.
        let (first, second) = (fill(2, 5), fill(3, 6));
        assert_eq!(space.show(at(2) + 100, GRANULE, Wants::Perhaps), Ok(true));
        assert_eq!([1, 2, 3, 4].map(|g| (space.is_shown(at(g)), space.may_go(at(g)))), [(false, false), (true, true), (true, true), (false, false)]);
        let (before, va) = (space.place(at(2)).map(|(buffer, place)| (buffer.clone(), place)).expect("a place"), space.va(at(2) + 100));
        // The buffer is announced. It has the card's memory now, somewhere else, with all that lay in those granules.
        assert_eq!(space.hold(at(2) + 100, 2 * GRANULE), Ok(true));
        assert!((2..=4).all(|g| !space.is_shown(at(g)) && !space.may_go(at(g))) && space.backed(at(2) + 100, 2 * GRANULE));
        assert_ne!(space.va(at(2) + 100), va);
        assert!(card_reads(at(2), GRANULE) == first && card_reads(at(3), GRANULE) == second);
        // (A list on its way reads on where it was told to.)
        assert!(gpu.read_buffer(&before.0, before.1, GRANULE) == first);
        assert_eq!((space.hold(at(3) + 8, 16), space.show(at(3), 8, Wants::Always("a test"))), (Ok(false), Ok(false)), "from now on it stays there");

        // Where a buffer lies that both use, one of the card's that reaches into the same 64 KiB is the title's memory too, and all of it.
        assert_eq!(space.show(at(9) + 40, 64, Wants::Buffer), Ok(true));
        assert_eq!((space.may_go(at(9)), space.hold(at(8) + 8, 2 * GRANULE)), (false, Ok(false)));
        assert!((8..=10).all(|g| space.is_shown(at(g))) && space.backed(at(8) + 8, 2 * GRANULE));
        let bytes = fill(10, 7);
        assert!(card_reads(at(8) + 8, 2 * GRANULE)[2 * GRANULE as usize - 8..] == bytes[..8], "both see it at once");
        // The one both use goes. The other has no other memory for that, nor has one that comes beside it; the next that comes alone has the card's.
        space.no_longer(at(9) + 40, 64);
        assert_eq!((space.may_go(at(9)), space.hold(at(9) + 4096, 64), space.is_shown(at(9))), (true, Ok(false), true));
        space.let_go(at(8) + 8, 2 * GRANULE);
        space.let_go(at(9) + 4096, 64);
        assert_eq!(space.hold(at(9) + 4096, 64), Ok(true));
        assert_eq!([8, 9, 10].map(|g| space.is_shown(at(g))), [true, false, true]);
        // A copy goes as far as one kind of memory does.
        assert_eq!([(7, 10), (8, 0), (9, 0), (10, 5)].map(|(g, off)| space.run(at(g) + off, 3 * GRANULE)), [GRANULE - 10, GRANULE, GRANULE, GRANULE - 5]);
        assert_eq!(space.run(at(8) + 5, 8), 8);

        // Two that both use in one granule: until the second has gone too. And what is for good is for good.
        (0..2).for_each(|n| assert_eq!(space.show(at(20) + n * 256, 64, Wants::Buffer), Ok(true)));
        space.no_longer(at(20), 64);
        assert!(!space.may_go(at(20)));
        space.no_longer(at(20) + 256, 64);
        assert!(space.may_go(at(20)));
        // (What an address alone names stays beside others ...)
        assert_eq!(space.show(at(20), 8, Wants::Always("a test")), Ok(true));
        space.no_longer(at(20), 8);
        assert_eq!((space.may_go(at(20)), space.hold(at(20) + 64, 8), space.is_shown(at(20))), (true, Ok(false), true));
        // (... but not under a buffer of the card's that lies over all of it, in every granule.)
        let named = fill(31, 9);
        assert_eq!(space.show(at(30) + 512, 3 * GRANULE, Wants::Always("a test")), Ok(true));
        assert_eq!(space.show(at(30) + 256, 64, Wants::Always("a test")), Ok(true));
        assert_eq!(space.hold(at(30) + 256, 3 * GRANULE + 256), Ok(true));
        assert!((30..=33).all(|g| !space.is_shown(at(g))) && card_reads(at(31), GRANULE) == named);
        assert_eq!(space.show(at(30) + 512, 8, Wants::Always("a test")), Ok(false));
        assert_eq!((space.show(at(40), 2 * GRANULE, Wants::Always("a test")), space.hold(at(40), GRANULE + 8)), (Ok(true), Ok(false)), "more was named");
        let c = &space.counts;
        assert_eq!([&c.instead, &c.with_others, &c.shows].map(|n| n.load(Relaxed)), [3 + 4, 3 + 1, 1], "{}", space.line());
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    /// Others are at work in the title's memory while it is opened for the card. (By its address it would lose some of what they write to the
    /// first bytes of its pages just then: a hundred and more of these counts for each block.)
    #[test]
    fn nothing_written_meanwhile_is_lost() {
        use std::sync::atomic::Ordering::AcqRel;
        let Some(gpu) = Gpu::get() else { return };
        const BYTES: usize = 16 << 20;
        const PAGES: usize = BYTES / 4096;
        let space = Space::new(&gpu.device).expect("the space");
        pieces::open_with(&gpu.device).expect("a device that opens memory");
        for block in 0..6 {
            let at = pieces::new(BYTES, 0).expect("a piece");
            // SAFETY: the first word of each page of the piece, which only counts here.
            let counter = |n: usize| unsafe { &*((at + n % PAGES * 4096) as *const AtomicU64) };
            let stop = AtomicBool::new(false);
            let counted: u64 = std::thread::scope(|s| {
                let threads: Vec<_> = (0..12)
                    .map(|n| {
                        let (stop, counter) = (&stop, &counter);
                        s.spawn(move || {
                            let mut mine = 0;
                            while !stop.load(Relaxed) {
                                (mine..mine + 64).for_each(|m| _ = counter(n * 337 + m).fetch_add(1, AcqRel));
                                mine += 64;
                            }
                            mine as u64
                        })
                    })
                    .collect();
                std::thread::sleep(std::time::Duration::from_millis(3));
                assert_eq!(space.show(at as u64 + 100, 8, Wants::Always("a test")), Ok(true));
                std::thread::sleep(std::time::Duration::from_millis(3));
                stop.store(true, Relaxed);
                threads.into_iter().map(|t| t.join().unwrap()).sum()
            });
            let arrived: u64 = (0..PAGES).map(|n| counter(n).load(Relaxed)).sum();
            assert_eq!(counted, arrived, "block {block}: {} of {counted} counts are lost", counted - arrived);
        }
        assert_eq!(space.counts.by_address.load(Relaxed), 0);
    }

    /// What the card was shown goes with the program. (Windows keeps a section for good when a heap was opened by its handle, whatever is closed: the
    /// PC then had less memory after each start of the game, until its own next one.)
    #[test]
    fn nothing_stays_behind_when_the_program_ends() {
        const ENDS: &str = "HUSTLER_TEST_ENDS";
        const BYTES: usize = 128 << 20;
        let Some(gpu) = Gpu::get() else { return };
        if std::env::var_os(ENDS).is_some() {
            pieces::open_with(&gpu.device).expect("a device that opens memory");
            let space = Space::new(&gpu.device).expect("the space");
            let at = pieces::new(BYTES, 0).expect("a piece") as u64;
            assert_eq!((space.show(at, 100, Wants::Always("a test")), space.room(at)), (Ok(true), BYTES as u64));
            // As the game does, with everything open.
            std::process::exit(7);
        }
        // How much memory Windows has promised to everybody.
        let promised = || {
            let mut all = PERFORMANCE_INFORMATION { cb: size_of::<PERFORMANCE_INFORMATION>() as u32, ..Default::default() };
            // SAFETY: a plain query into our own structure.
            unsafe { K32GetPerformanceInfo(&mut all, all.cb) }.expect("Windows' figures");
            all.CommitTotal * all.PageSize
        };
        let of_this = ["--exact", "render::space::tests::nothing_stays_behind_when_the_program_ends", "--test-threads=1"];
        // What is left of such a program after a while, in MiB: less than half of it, or what it was at last.
        let left_behind = || {
            let before = promised();
            let ended = std::process::Command::new(std::env::current_exe().unwrap()).args(of_this).env(ENDS, "1").output().unwrap();
            assert_eq!(ended.status.code(), Some(7), "{}", String::from_utf8_lossy(&ended.stdout));
            let left = || promised().saturating_sub(before) >> 20;
            // (Windows takes a moment.)
            let gone = (0..30).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(100));
                left() < BYTES >> 21
            });
            if gone { 0 } else { left() }
        };
        // Whatever stays behind does so every time. Somebody else who takes as much meanwhile (a compiler does) does not.
        let mut each = Vec::new();
        while each.len() < 6 && each.last() != Some(&0) {
            each.push(left_behind());
        }
        assert_eq!(each.last(), Some(&0), "of {} MiB so many stayed behind each time: {each:?}", BYTES >> 20);
    }

    #[test]
    fn a_copy_for_now_leaves_streamed_memory_alone() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        // SAFETY: a plain allocation.
        let at = unsafe { VirtualAlloc(None, 4 * GRANULE as usize, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as u64;
        assert_ne!(at, 0);
        let bytes = bytes_of(3, 4 * GRANULE as u32);
        // SAFETY: all of the allocation.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
        let card_reads = |address: u64, len: u64| {
            let (buffer, place) = space.place(address).expect("a place");
            gpu.read_buffer(buffer, place, len)
        };
        let input = at + 2 * GRANULE + 0xa2f0;
        assert_eq!(space.copy_for_now(input, 7220), Ok(true));
        assert!(space.backed(input, 7220) && space.any_copied(input, 7220) && !space.is_shown(input));
        assert!(card_reads(input, 7220) == bytes[(input - at) as usize..][..7220]);
        // Second unannounced range in the same 64 KiB granule must still be copied (not left as stale/uninitialized tile bytes).
        let sibling = at + 2 * GRANULE + 0x5000;
        assert!(space.backed(sibling, 512) && space.any_copied(sibling, 512));
        assert_eq!(space.copy_for_now(sibling, 512), Ok(true));
        assert_eq!(card_reads(sibling, 512), bytes[(sibling - at) as usize..][..512]);
        // Modifying the source bytes before FRAMES elapses must be picked up when copy_for_now runs again.
        let mut updated = vec![0x5au8; 512];
        updated[0] = 0xa5;
        // SAFETY: inside our own allocation.
        unsafe { std::ptr::copy_nonoverlapping(updated.as_ptr(), sibling as *mut u8, updated.len()) };
        assert_eq!(space.copy_for_now(sibling, 512), Ok(true));
        assert_eq!(card_reads(sibling, 512), updated);
        // After FRAMES frames retire the tile, copied tracking clears as well.
        for _ in 0..FRAMES {
            space.frame();
        }
        assert!(!space.any_copied(input, 7220) && !space.backed(input, 7220));
        // A range whose granule is shown in place returns Ok(false) without overwriting the title's live memory.
        let live = at + 3 * GRANULE;
        space.show(live, 256, Wants::Buffer).expect("shown");
        assert!(space.any_shown(live, 512));
        assert_eq!(space.copy_for_now(live, 512), Ok(false));
        space.no_longer(live, 256);
        let (first, second, len) = (at + GRANULE + 64, at + GRANULE + 0xdc00, 19376);
        // A real buffer holding a copied granule clears its copied bit.
        assert_eq!(space.copy_for_now(first, 256), Ok(true));
        assert!(space.any_copied(first, 256));
        assert_eq!((space.hold(first, 256), space.hold(second, len)), (Ok(false), Ok(false)));
        assert!(!space.any_copied(first, 256));
        // SAFETY: inside the allocation.
        unsafe { space.write(second, second as *const u8, len) }.expect("written");
        assert!(space.backed(second, len) && card_reads(second, len) == bytes[(second - at) as usize..][..len as usize]);
        assert_eq!([&space.counts.by_address, &space.counts.with_others, &space.counts.in_two].map(|n| n.load(Relaxed)), [1, 0, 0]);
        // SAFETY: a page of our own allocation that nobody uses any more.
        unsafe { VirtualFree((at + 2 * GRANULE) as *mut _, GRANULE as usize, MEM_DECOMMIT) }.expect("the page goes back");
        assert!(space.copy_for_now(input, 7220).is_err());
        assert_eq!(gpu.complaints(), Vec::<String>::new());
        drop(space);
        // SAFETY: our own allocation, no longer held by any OpenExistingHeapFromAddress heap.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) }.expect("freed");
    }

    #[test]
    fn tile_pool_packs_partially_used_heaps_before_empty_stock_heaps() {
        let mut pool = TilePool::new(16);
        pool.deal_heap(0);
        pool.deal_heap(1);
        pool.deal_heap(2);
        // Drain heap 2 down to 1 free tile (15/16 used) and heap 1 down to 15 free tiles (1/16 used); leave heap 0 untouched (16/16 free).
        pool.drop_heap(2);
        assert!(pool.insert((2, 7)));
        pool.drop_heap(1);
        for t in 1..16 {
            assert!(pool.insert((1, t)));
        }
        assert_eq!(pool.len(), 16 + 15 + 1);
        // Fullest-fit fills heap 2's single hole before touching heap 1 (sparse) or heap 0 (empty stock).
        assert_eq!(pool.pop_fullest(), Some((2, 7)));
        // Next allocations fill heap 1 completely while heap 0 stays completely empty (16/16 free).
        for expected in 1..16 {
            assert_eq!(pool.pop_fullest(), Some((1, expected)));
        }
        assert_eq!(pool.len(), 16);
        pool.drop_heap(0);
        assert!(pool.is_empty());
    }

    #[test]
    fn tile_pool_supports_32_tile_2mib_and_64_tile_4mib_heaps() {
        let mut pool32 = TilePool::new(32);
        pool32.deal_heap(0);
        pool32.deal_heap(1);
        assert_eq!(pool32.len(), 64);
        pool32.drop_heap(1);
        assert!(pool32.insert((1, 31)));
        assert_eq!(pool32.pop_fullest(), Some((1, 31)));
        for expected in 0..32 {
            assert_eq!(pool32.pop_fullest(), Some((0, expected)));
        }
        assert!(pool32.is_empty());

        let mut pool64 = TilePool::new(64);
        pool64.deal_heap(0);
        pool64.deal_heap(1);
        assert_eq!(pool64.len(), 128);
        // Leave only tile 63 (MSB) free in heap 1 so fullest-fit picks bit 63 first without shift overflow.
        pool64.drop_heap(1);
        assert!(pool64.insert((1, 63)));
        assert_eq!(pool64.pop_fullest(), Some((1, 63)));
        for expected in 0..64 {
            assert_eq!(pool64.pop_fullest(), Some((0, expected)));
        }
        assert!(pool64.is_empty());
    }
}
