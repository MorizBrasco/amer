//! `LARP_NATIVE_MEM_UPLOAD=1` (or `LARP_NATIVE_PHYS=1`; 12-20, native memory
//! step 1, redone at the physical page level; off by default): the memory a
//! title maps its physical pages into is read by the card in place.
//!
//! The title reserves its graphics heap as a placeholder and later fills it
//! by mapping physical pages (`larp-hle` xmem: each allocation of pages is a
//! section, each mapping a view of consecutive pages of it). So the memory is
//! imported when the pages are made, not when the address space is reserved:
//! - each section is opened once as a D3D12 heap, as it is, with no copy
//!   (`ID3D12Device3::OpenExistingHeapFromFileMapping`, [`section`]): the
//!   section is the memory, and there is no whole-section view of it to open
//!   by address, as the title maps it piecewise;
//! - the page table is `crate::titleviews`: the runtime tells it each view
//!   (title address, section, offset) as it maps one and when it takes one
//!   away, and [`viewed`] and [`gone`] keep the table of native ranges (the
//!   views of imported sections that lie in the graphics heap) beside it;
//! - a title address in a native range resolves to the bytes it shows: the
//!   unbroken stretch of views around it (consecutive in the title's memory
//!   and in the section) is cut to a window of at most 256 MiB, and a buffer
//!   is placed in the section's heap over it (`Host::section_buffer`), so the
//!   host GPU address of a title address is the window buffer's address by
//!   the address's offset in the window, as for every other copy
//!   (`Shadow::gpu`, `Shadow::section_window`). Windows are made on first
//!   use and kept; the answer of [`holding`] is one.
//!
//! What the memory then no longer does, by skipping it (not by being faster):
//! - the fed heap's feed: announcements of it are cut away (`heapfeed::written`),
//!   its first fill leaves it out, and the fed heap no longer holds it
//!   (`heapfeed::holds`, `copy_holding`, `holding`);
//! - the refresh, the write watch, the guards and the copy up: its copy is
//!   in place (`owned`, `native`, never watched), as `LARP_NATIVE_ALLOC`'s;
//! - the thread-kept and draw-memo spans of the fed heap, which are dropped
//!   (`shadow::forget_kept`, `stage::changed`) whenever a native range comes
//!   or goes, and so are the native descriptors made on the old pages.
//!
//! `LARP_NATIVE_MEM_FED=1` (12-20; off by default; instead of the import): a
//! title address in the graphics heap resolves to the fed heap's own card
//! buffer (`crate::heapfeed`, address by offset from the heap's start), for
//! every range it holds, the card-owned frame heaps included. Native
//! descriptors and root views bind it at the card's memory speed; the import
//! stays off. Counted per frame: asks resolved, bytes, fallbacks ([`fed_inside`]).
//!
//! Also with that switch (12-20, memory outside the heap): a title address in a
//! buffer that has a card copy kept current by its own machinery resolves to
//! that copy ([`Class`]: pieces, buffer objects, the write-combined heap's
//! buffers, memory the GPU owns), counted per class; copies that are only
//! refreshed when a list binds them (the mirrored ones) are declined with a
//! reason ([`Decline`]) and stay on the old path. The copies answered with are
//! pinned until the table has dropped them for a while.
//!
//! `LARP_NATIVE_WC=1` (12-20, with `LARP_NATIVE_MEM_FED=1`): the write-combined
//! heap's memory no registered buffer holds resolves to a buffer placed over
//! the committed chunk the card opened in place (`crate::wcnative`), counted in
//! the frame line.
//!
//! `LARP_NATIVE_MEM_HOT=1` (12-20, with the switch above; off by default): the
//! pages of the transient pool (the one reservation of the graphics heap the
//! title marks write-combined and GPU execute-read: it writes it and never
//! reads it back) are not put in the allocation's ordinary cached section but
//! in a section of their own made write-combined (`SEC_WRITECOMBINE`, in
//! `larp-hle` xmem), at the same places as their addresses. The title still
//! writes through its own addresses; the card reads the pages without the
//! processor caches in the way. Which placement the bytes the card was bound
//! to are in is counted ([`hot_on`], the frame line).
//!
//! Where the memory cannot be had (a section not committed whole, a refusal
//! by the runtime, direct tables) the old path stays for that range and the
//! reason is counted ([`fallback`]). An ask not contiguous in its section
//! (it spans views that do not follow one another there) or reaching into
//! unmapped memory is counted too, and left to the old path: which is the
//! fed heap, that has none of the bytes the feed skipped. The counters say
//! whether that ever happens.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Heap;

use crate::shadow::Shadow;

/// The unit of a placement in a heap, and of the runtime's pages.
const PAGE: u64 = 64 << 10;

/// The most bytes of a window (a buffer placed over a stretch of a section).
const CHUNK: u64 = 256 << 20;

/// The most windows made: a bound, not an expected count.
const MOST_WINDOWS: usize = 16384;

/// A section opened as a heap, and what a section is before and after.
struct Heap(ID3D12Heap);

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Heap {}
// SAFETY: as above.
unsafe impl Sync for Heap {}

enum State {
    /// Made, not opened yet (no host device yet).
    Pending,
    /// Opened.
    Ready(Heap),
    /// Not opened, for good.
    Refused,
}

/// The sections the runtime made, by handle.
static SECTIONS: LazyLock<Mutex<HashMap<usize, State>>> = LazyLock::new(Default::default);

/// The native ranges: start -> bytes, one for each view of an imported
/// section in the graphics heap. Views do not overlap.
static NATIVE: RwLock<BTreeMap<usize, usize>> = RwLock::new(BTreeMap::new());

/// Native ranges alive, and their bytes; how often they changed.
static ALIVE: AtomicUsize = AtomicUsize::new(0);
static ALIVE_BYTES: AtomicU64 = AtomicU64::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(1);

/// Section mappings can be replaced without changing a descriptor record.
/// The fed heap has one permanent buffer for the life of the process.
pub(crate) fn generation() -> u64 {
    if fed_on() { 0 } else { GENERATION.load(Ordering::Acquire) }
}

/// [`ranges`]'s last answer, and the generation it is of.
static MERGED: Mutex<Option<(u64, Arc<Vec<(usize, usize)>>)>> = Mutex::new(None);

/// The imported sections made write-combined (`LARP_NATIVE_MEM_HOT`), by handle.
static HOT_SECTIONS: LazyLock<Mutex<HashSet<usize>>> = LazyLock::new(Default::default);

/// Per frame, since the last line: bytes bound by placement (write-combined
/// section, ordinary cached section).
static BOUND_HOT: AtomicU64 = AtomicU64::new(0);
static BOUND_COLD: AtomicU64 = AtomicU64::new(0);

/// Sections imported write-combined, and their bytes.
static IMPORTED_HOT: AtomicUsize = AtomicUsize::new(0);
static IMPORTED_HOT_BYTES: AtomicU64 = AtomicU64::new(0);

/// What a window is made over: its section, the offset in it, the title
/// address it starts at, its bytes. `None`: refused, said once, kept.
type Key = (usize, u64, usize, usize);
/// A window's copy, and whether its section is write-combined.
type Made = Option<(&'static Arc<Shadow>, bool)>;
static WINDOWS: LazyLock<RwLock<HashMap<Key, Made>>> = LazyLock::new(Default::default);

/// Sections imported, and their bytes.
static IMPORTED: AtomicUsize = AtomicUsize::new(0);
static IMPORTED_BYTES: AtomicU64 = AtomicU64::new(0);

/// Why a range stays on the old path.
#[derive(Clone, Copy)]
pub(crate) enum Why {
    /// `LARP_DIRECT_TABLES` reads descriptor records from the fed heap's card
    /// buffer, which no longer holds this range.
    DirectTables,
    /// The runtime or the memory's kind refused (the detail says which).
    Refused,
    /// An ask is not contiguous in its section (or spans two sections).
    NotContiguous,
    /// An ask began in a native range and reached memory no view shows.
    Unmapped,
    /// The memory was asked for before the host device existed.
    Late,
}

const WHYS: [&str; 5] = [
    "LARP_DIRECT_TABLES decodes records from the fed heap's card buffer",
    "refused by the section's kind or the runtime",
    "the bytes of an ask are not consecutive in their section",
    "an ask reaches memory no view shows",
    "asked before the host device existed",
];

/// Per frame, since the last line: asks answered by a window, the bytes
/// they bound, announcement bytes skipped, and fallbacks by [`Why`].
static BOUND_ASKS: AtomicU64 = AtomicU64::new(0);
static BOUND_BYTES: AtomicU64 = AtomicU64::new(0);
static SKIPPED_BYTES: AtomicU64 = AtomicU64::new(0);
static FALLBACKS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Fallbacks since the start, by reason, to say each reason's first few.
static FALLBACKS_TOTAL: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The frame the last line was said for.
static LAST_FRAME: AtomicU64 = AtomicU64::new(0);

/// Whether `LARP_NATIVE_MEM_UPLOAD=1` or `LARP_NATIVE_PHYS=1`.
#[inline]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let set = |name: &str| std::env::var(name).is_ok_and(|v| v.trim() == "1");
        let on = set("LARP_NATIVE_MEM_UPLOAD") || set("LARP_NATIVE_PHYS");
        if on {
            tracing::info!("native memory: the title's physical pages imported by section (LARP_NATIVE_MEM_UPLOAD=1)");
        }
        on
    })
}

/// Whether `LARP_NATIVE_MEM_FED=1` (12-20, off by default): the title's
/// graphics heap lives in the card's memory, as the fed heap's own buffer
/// (`crate::heapfeed`), and native descriptors and native root views bind that
/// buffer directly. The section import above stays off: it is the other way
/// to answer the same asks, so when both are set the import wins and this says
/// so once.
#[inline]
pub(crate) fn fed_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let want = std::env::var("LARP_NATIVE_MEM_FED").is_ok_and(|v| v.trim() == "1");
        if want && on() {
            tracing::warn!("LARP_NATIVE_MEM_FED=1 is ignored while LARP_NATIVE_MEM_UPLOAD=1 imports the memory");
            return false;
        }
        if want {
            tracing::info!("native memory: the graphics heap bound as the fed heap's card buffer (LARP_NATIVE_MEM_FED=1)");
        }
        want
    })
}

/// How an ask of the fed heap ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fed {
    /// All of it lies in the fed heap's buffer.
    Bound,
    /// It lies in the graphics heap, whose card buffer is not made yet.
    NotFed,
    /// It is not (all) in the fed heap.
    Outside,
}

/// What an ask of `[at, at + len)` is, given whether the fed heap holds it,
/// whether its buffer is made and whether the range lies in the graphics heap.
fn fed_class(held: bool, made: bool, in_heap: bool) -> Fed {
    if held {
        Fed::Bound
    } else if !made && in_heap {
        Fed::NotFed
    } else {
        Fed::Outside
    }
}

/// 12-20. The kinds of card copy outside the graphics heap that [`inside`]
/// answers with, and what "current" means of each: what a native view or root
/// view (made at the title's creation of it, read when the card runs) may rely
/// on with no bind in between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    /// A piece's buffer (`crate::pieces`): the bytes the loader read, final
    /// from the placing to the release, went to the card at the making; a
    /// vertex copy's go again at each fill. Both are queued on the copy queue
    /// ahead of the next host submission. Current from the making until the
    /// piece's release, which tells the descriptors (`stage::changed`).
    Piece,
    /// A buffer object in its class (`crate::bufobj`), its copy made: title
    /// memory's bytes went up at the first use, and go up at each close of a
    /// write lock, ahead of the next submission. Current while no write lock
    /// is open on it (an open lock is declined, [`Decline::Open`]) and the
    /// object is in its class (leaving it tells the descriptors).
    Object,
    /// A buffer of the write-combined heap the GPU owns (`crate::wcheap`): the
    /// card holds the bytes, the CPU's initial data and each write lock's
    /// close go up whole ahead of the next submission, its release tells the
    /// descriptors.
    Taken,
    /// Memory the GPU owns (`crate::regions::owned`), or title memory used in
    /// place (`LARP_NATIVE_ALLOC`): the card's bytes are the only bytes, so
    /// they are current by definition.
    Owned,
}

const CLASSES: [&str; 4] = ["pieces", "buffer objects", "write-combined heap", "GPU-owned"];

/// Why a title address has no card copy [`inside`] can answer with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decline {
    /// No registered buffer holds the range.
    NoBuffer,
    /// Its copy is a mirrored one (or the buffer object left its class): the
    /// bind path refreshes it from title memory, a native view would not.
    Mirrored,
    /// The graphics heap's fed copy was asked about outside the heap's range.
    Fed,
    /// A write lock is open on the buffer object.
    Open,
    /// The buffer has no copy yet, and is not of a kind made on ask.
    NotMade,
    /// The range is not all inside the copy.
    Span,
    /// The range of pieces' addresses, but no piece there.
    NoPiece,
    /// The copy could not be made (card memory, upload memory), a later ask retries.
    Unavailable,
}

const DECLINES: [&str; 8] = [
    "no registered buffer holds it",
    "mirrored copy, refreshed at a bind only",
    "fed heap's copy outside the heap",
    "write lock open",
    "no copy made yet, not of a kind made on ask",
    "not all inside the copy",
    "no piece there",
    "copy could not be made",
];

/// What a copy is, as [`class_of`] reads it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Shape {
    pub(crate) owned: bool,
    pub(crate) taken: bool,
    pub(crate) fed: bool,
    pub(crate) pieces: bool,
    pub(crate) uploaded: bool,
}

/// The class of a copy of this shape, or why it is not one the card keeps
/// current by itself.
pub(crate) fn class_of(shape: Shape) -> Result<Class, Decline> {
    if shape.fed {
        Err(Decline::Fed)
    } else if !shape.owned {
        Err(Decline::Mirrored)
    } else if shape.pieces {
        Ok(Class::Piece)
    } else if shape.uploaded {
        Ok(Class::Object)
    } else if shape.taken {
        Ok(Class::Taken)
    } else {
        Ok(Class::Owned)
    }
}

/// Per frame, since the last line: asks resolved to a card copy outside the
/// graphics heap and their bytes, by [`Class`]; declined asks by [`Decline`].
static RES_ASKS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static RES_BYTES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static RES_DECLINED: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
/// Declines since the start, to say each reason's first few.
static RES_DECLINED_TOTAL: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// A copy [`inside`] answered with, kept alive. A native view names a copy's
/// GPU address and holds no reference to it, and the lists that name a copy
/// (which keep it alive on the old path) do not name it. So the first answer
/// pins the copy; a sweep lets it go (through `host::retire`, behind the
/// submissions running) some frames after the table stopped answering with it.
struct Pin {
    copy: Arc<Shadow>,
    /// The frame the sweep first found it not registered; 0 while it is.
    gone: u64,
}

static PINS: LazyLock<RwLock<HashMap<u64, Pin>>> = LazyLock::new(Default::default);

/// Frames a pin stays after its copy left the table: lists recorded before the
/// release may still be waiting to be submitted.
const PIN_GRACE: u64 = 8;
/// Frames between sweeps of the pins.
const PIN_SWEEP: u64 = 16;
static PIN_LAST_SWEEP: AtomicU64 = AtomicU64::new(0);

/// Pins alive, and let go since the start.
static PINS_ALIVE: AtomicUsize = AtomicUsize::new(0);
static PINS_LET_GO: AtomicU64 = AtomicU64::new(0);

/// Makes sure `copy` is pinned.
fn pin(copy: &Arc<Shadow>) {
    let id = copy.id();
    if PINS.read().unwrap_or_else(|e| e.into_inner()).contains_key(&id) {
        return;
    }
    let mut all = PINS.write().unwrap_or_else(|e| e.into_inner());
    all.entry(id).or_insert_with(|| Pin { copy: copy.clone(), gone: 0 });
    PINS_ALIVE.store(all.len(), Ordering::Relaxed);
}

/// Lets go of the pins whose copy the table no longer answers with, once
/// [`PIN_GRACE`] frames have passed. Every [`PIN_SWEEP`] frames.
fn sweep(frame: u64) {
    if frame < PIN_LAST_SWEEP.load(Ordering::Relaxed) + PIN_SWEEP {
        return;
    }
    PIN_LAST_SWEEP.store(frame, Ordering::Relaxed);
    let copies: Vec<(u64, Arc<Shadow>)> =
        PINS.read().unwrap_or_else(|e| e.into_inner()).iter().map(|(&id, p)| (id, p.copy.clone())).collect();
    let alive: Vec<(u64, bool)> = copies.iter().map(|(id, copy)| (*id, crate::shadow::registered(copy))).collect();
    drop(copies);
    let mut let_go = Vec::new();
    {
        let mut all = PINS.write().unwrap_or_else(|e| e.into_inner());
        for (id, registered) in alive {
            let Some(entry) = all.get_mut(&id) else { continue };
            if registered {
                entry.gone = 0;
            } else if entry.gone == 0 {
                entry.gone = frame;
            } else if frame >= entry.gone + PIN_GRACE {
                let_go.extend(all.remove(&id).map(|p| p.copy));
            }
        }
        PINS_ALIVE.store(all.len(), Ordering::Relaxed);
    }
    PINS_LET_GO.fetch_add(let_go.len() as u64, Ordering::Relaxed);
    for copy in let_go {
        crate::host::retire(copy);
    }
}

/// 12-20. Where title memory that no registered buffer holds lies. Such a
/// range has no creation the layer sees (no resource, no buffer object), so no
/// copy can be made for it when it is created, nor any announced write keep one
/// current: this says which memory it is, to name what would have to announce it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// The write-combined heap the title suballocates buffers from.
    WcHeap,
    /// A reservation labelled GPU coherent.
    Coherent,
    /// The first 64 KiB, which nothing maps.
    Null,
    /// Any other title memory.
    Other,
}

const PLACES: [&str; 4] = ["write-combined heap", "GPU-coherent heap", "first 64 KiB", "other title memory"];

/// The [`Place`] of a range, given where the layer's tables say it lies.
fn place_of(wc_heap: bool, coherent: bool, null: bool) -> Place {
    if null {
        Place::Null
    } else if wc_heap {
        Place::WcHeap
    } else if coherent {
        Place::Coherent
    } else {
        Place::Other
    }
}

/// Per frame, since the last line: asks that no registered buffer holds, by
/// [`Place`]; and since the start, to say each place's first few.
static NO_BUFFER_PLACE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static NO_BUFFER_PLACE_TOTAL: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Where the title memory `[address, address + len)` lies.
fn place_of_ask(address: u64, len: u64) -> Place {
    let (at, bytes) = (address as usize, len.max(1) as usize);
    place_of(
        crate::regions::in_wc_heap(at, bytes),
        crate::regions::in_coherent(at, bytes),
        crate::shadow::in_null_page(address),
    )
}

/// 12-20. Of the asks no registered buffer holds, per place since the last
/// line, the ones a native write-combined chunk answered (`crate::wcnative`):
/// those are not declines, though the line used to count them as such and
/// leave the places at 0.
static NO_BUFFER_RESOLVED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// 12-20 (`LARP_NATIVE_RETRY`). Title memory that became native since the
/// views over it were last retried (`crate::descriptor::native::retry_tick`):
/// a chunk imported, a native range added, a buffer registered or its card
/// copy made. The ranges are kept up to [`GROWN_MAX`]; past that only the
/// fact is kept ([`Grown::Everywhere`]). `GROWTH` counts the notices, so a
/// reader can tell with one load that there is nothing to take.
static GROWTH: AtomicU64 = AtomicU64::new(0);
static GROWN: Mutex<(Vec<(usize, usize)>, bool)> = Mutex::new((Vec::new(), false));
const GROWN_MAX: usize = 256;

/// What [`take_grown`] found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Grown {
    Nothing,
    /// Only memory in these ranges (start, end) became native.
    Ranges(Vec<(usize, usize)>),
    /// So many notices that the ranges were not kept: any memory may have.
    Everywhere,
}

/// Notes that `[from, to)` may be native memory now where it was not. A cheap
/// no-op unless `LARP_NATIVE_RETRY=1`.
pub(crate) fn grew(from: usize, to: usize) {
    if from < to && crate::descriptor::native::retry_enabled() {
        note_grown(from, to);
    }
}

fn note_grown(from: usize, to: usize) {
    let mut grown = GROWN.lock().unwrap_or_else(|e| e.into_inner());
    // A range already noted (or inside one) says nothing new.
    if grown.0.iter().any(|&(a, b)| a <= from && to <= b) {
        return;
    }
    if grown.0.len() >= GROWN_MAX {
        grown.1 = true;
    } else {
        grown.0.push((from, to));
    }
    GROWTH.fetch_add(1, Ordering::Release);
}

/// How many notices there have been so far.
pub(crate) fn growth() -> u64 {
    GROWTH.load(Ordering::Acquire)
}

/// The growth since the last call, taken (the list starts again).
pub(crate) fn take_grown() -> Grown {
    let mut grown = GROWN.lock().unwrap_or_else(|e| e.into_inner());
    let everywhere = std::mem::take(&mut grown.1);
    let ranges = std::mem::take(&mut grown.0);
    if everywhere {
        Grown::Everywhere
    } else if ranges.is_empty() {
        Grown::Nothing
    } else {
        Grown::Ranges(ranges)
    }
}

/// The card copy of title memory outside the graphics heap that holds all of
/// `[address, address + len)`, if it is one of the [`Class`]es, counted by
/// class; a decline is counted with its reason, the first few said. The copy
/// is pinned.
fn resident_inside(address: u64, len: u64) -> Option<Arc<Shadow>> {
    match crate::shadow::resident(address, len) {
        Ok((copy, class)) => {
            pin(&copy);
            RES_ASKS[class as usize].fetch_add(1, Ordering::Relaxed);
            RES_BYTES[class as usize].fetch_add(len.max(1), Ordering::Relaxed);
            Some(copy)
        }
        Err(why) => {
            if why == Decline::NoBuffer {
                // 12-20. Said where the memory lies before anything answers:
                // the places count every ask no registered buffer holds, and
                // the ones a write-combined chunk answers are counted beside
                // them, not as declines.
                let place = place_of_ask(address, len);
                NO_BUFFER_PLACE[place as usize].fetch_add(1, Ordering::Relaxed);
                // 12-20 (`LARP_NATIVE_WC`): memory of the write-combined heap
                // no buffer holds is the chunk the card opened in place.
                if let Some(copy) = crate::wcnative::resolve(address, len) {
                    NO_BUFFER_RESOLVED[place as usize].fetch_add(1, Ordering::Relaxed);
                    return Some(copy);
                }
                if NO_BUFFER_PLACE_TOTAL[place as usize].fetch_add(1, Ordering::Relaxed) < 4 {
                    tracing::info!("native memory: no registered buffer holds {address:#x}+{len:#x}, in the {}", PLACES[place as usize]);
                }
            }
            RES_DECLINED[why as usize].fetch_add(1, Ordering::Relaxed);
            if RES_DECLINED_TOTAL[why as usize].fetch_add(1, Ordering::Relaxed) < 4 {
                tracing::info!("native memory: no card copy for {address:#x}+{len:#x}: {}", DECLINES[why as usize]);
            }
            None
        }
    }
}

/// Per frame, since the last line: asks resolved to the fed buffer and their
/// bytes, and the fallbacks (outside the heap, not yet fed).
static FED_ASKS: AtomicU64 = AtomicU64::new(0);
static FED_BYTES: AtomicU64 = AtomicU64::new(0);
static FED_OUTSIDE: AtomicU64 = AtomicU64::new(0);
static FED_NOT_FED: AtomicU64 = AtomicU64::new(0);
static FED_LAST_FRAME: AtomicU64 = AtomicU64::new(0);

/// The fed heap's copy if it holds all of title memory `[address, address +
/// len)` (a `len` of 0 is one byte), counted. The copy's buffer is the card
/// buffer of the whole heap, the card-owned frame heaps included, so the host
/// GPU address of a title address is the buffer's address by its offset from
/// the heap's start (`Shadow::gpu`). Made once and never let go.
fn fed_inside(address: u64, len: u64) -> Option<&'static Arc<Shadow>> {
    let len = len.max(1);
    let copy = crate::heapfeed::copy_holding_resource(address, len);
    let in_heap = || {
        let from = address as usize;
        from.checked_add(len as usize).is_some_and(|to| crate::regions::in_graphics_heap(from, to))
    };
    let class = fed_class(copy.is_some(), crate::heapfeed::made(), copy.is_none() && in_heap());
    fed_tick();
    match class {
        Fed::Bound => {
            FED_ASKS.fetch_add(1, Ordering::Relaxed);
            FED_BYTES.fetch_add(len, Ordering::Relaxed);
        }
        Fed::NotFed => {
            FED_NOT_FED.fetch_add(1, Ordering::Relaxed);
        }
        // Outside the heap altogether is not counted here: [`inside`] asks
        // the other card copies next.
        Fed::Outside if in_heap() => {
            FED_OUTSIDE.fetch_add(1, Ordering::Relaxed);
        }
        Fed::Outside => {}
    }
    copy
}

/// 12-20 (`LARP_NATIVE_BIND` with `LARP_NATIVE_MEM_FED`). The whole graphics
/// heap as one window a shader reads and writes by title address: the host GPU
/// address of its first byte, the title address of that byte and the length.
/// Not counted as an ask of the feed: it is bound to a program, not to a
/// range. None without the fed switch or before the heap's card buffer is
/// made, and for a heap a 32-bit offset cannot reach the end of (the import's
/// windows are many and small, so a shader has no one window for them).
pub(crate) fn fed_window() -> Option<(u64, u64, u64)> {
    if !fed_on() {
        return None;
    }
    let (start, end) = crate::heapfeed::range()?;
    let len = end.checked_sub(start)?;
    // A shader reads sixteen bytes at most, and keeps the length in 32 bits.
    if len < 16 || len > u64::from(u32::MAX) {
        return None;
    }
    let copy = crate::heapfeed::copy_holding_resource(start, len)?;
    Some((copy.gpu(start), start, len))
}

/// The first ask of a new frame says the last frame's fed asks: resolved,
/// their bytes, fallbacks. Debug each frame, info every 300th.
fn fed_tick() {
    let frame = crate::frame::current();
    let last = FED_LAST_FRAME.swap(frame, Ordering::Relaxed);
    if last == frame {
        return;
    }
    sweep(frame);
    let res: [(u64, u64); 4] =
        std::array::from_fn(|i| (RES_ASKS[i].swap(0, Ordering::Relaxed), RES_BYTES[i].swap(0, Ordering::Relaxed)));
    let declined: [u64; 8] = std::array::from_fn(|i| RES_DECLINED[i].swap(0, Ordering::Relaxed));
    let by_class: Vec<String> =
        CLASSES.iter().zip(res).map(|(name, (asks, bytes))| format!("{name} {asks} ({bytes} bytes)")).collect();
    let by_reason: Vec<String> = DECLINES.iter().zip(declined).map(|(why, n)| format!("{why} {n}")).collect();
    let places: Vec<String> = PLACES
        .iter()
        .zip(NO_BUFFER_PLACE.iter().zip(&NO_BUFFER_RESOLVED))
        .map(|(name, (n, done))| format!("{name} {} (answered by a native chunk {})", n.swap(0, Ordering::Relaxed), done.swap(0, Ordering::Relaxed)))
        .collect();
    let line = format!(
        "native memory (fed heap), frame {last}: asks resolved to the fed buffer {}, bytes {}, fallbacks (in the heap and not \
         held {}, not yet fed {}); asks resolved to another card copy: {}; declined: {}; of those held by no registered \
         buffer, by place: {}; pins {} (let go {}){}",
        FED_ASKS.swap(0, Ordering::Relaxed),
        FED_BYTES.swap(0, Ordering::Relaxed),
        FED_OUTSIDE.swap(0, Ordering::Relaxed),
        FED_NOT_FED.swap(0, Ordering::Relaxed),
        by_class.join(", "),
        by_reason.join(", "),
        places.join(", "),
        PINS_ALIVE.load(Ordering::Relaxed),
        PINS_LET_GO.load(Ordering::Relaxed),
        crate::wcnative::line()
    );
    if frame % 300 == 0 {
        tracing::info!("{line}");
    } else {
        tracing::debug!("{line}");
    }
}

/// Whether `LARP_NATIVE_MEM_HOT=1` and the import is on: the transient pool's
/// pages go in write-combined sections. Alone it does nothing, since pages the
/// card does not read in place would then be read back by the processor
/// through write-combined mappings, which is slow.
#[inline]
pub(crate) fn hot_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let want = std::env::var("LARP_NATIVE_MEM_HOT").is_ok_and(|v| v.trim() == "1");
        let enabled = want && on();
        if enabled {
            tracing::info!("native memory: the transient pool's pages in write-combined sections (LARP_NATIVE_MEM_HOT=1)");
        } else if want {
            tracing::warn!("LARP_NATIVE_MEM_HOT=1 does nothing without LARP_NATIVE_MEM_UPLOAD=1");
        }
        enabled
    })
}

/// The bits of a physical allocation's XMem flags that mark pages the title
/// only writes and the card reads, from `LARP_NATIVE_MEM_HOT_FLAGS` (hex, 0 or
/// unset: no allocation). 12-20.
fn hot_mask() -> u64 {
    static MASK: OnceLock<u64> = OnceLock::new();
    *MASK.get_or_init(|| {
        let text = std::env::var("LARP_NATIVE_MEM_HOT_FLAGS").unwrap_or_default();
        let digits = text.trim().trim_start_matches("0x");
        u64::from_str_radix(digits, 16).unwrap_or(0)
    })
}

/// 12-20 (`LARP_NATIVE_MEM_HOT_ALLOC=1`, with `LARP_NATIVE_MEM_HOT=1`): whether
/// physical pages allocated with these XMem `flags` are made in a
/// write-combined section from the start. Only those carrying every bit of
/// `LARP_NATIVE_MEM_HOT_FLAGS`: pages the title did not ask this for stay in
/// ordinary cached sections (it may read or lock them from the processor). Each
/// allocation's flags are said once, to choose the bits by.
pub(crate) fn hot_alloc(flags: u64, pages: usize) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| hot_on() && std::env::var("LARP_NATIVE_MEM_HOT_ALLOC").is_ok_and(|v| v.trim() == "1"));
    if !on {
        return false;
    }
    let mask = hot_mask();
    let hot = mask != 0 && flags & mask == mask;
    tracing::info!(
        flags = format_args!("{flags:#x}"),
        mask = format_args!("{mask:#x}"),
        pages,
        hot,
        "native memory: physical allocation (LARP_NATIVE_MEM_HOT_ALLOC)"
    );
    hot
}

/// Whether the section `handle` is write-combined.
fn is_hot(handle: usize) -> bool {
    HOT_SECTIONS.lock().unwrap_or_else(|e| e.into_inner()).contains(&handle)
}

/// A range stays on the old path for this reason (counted per frame; the
/// first four of each reason said).
pub(crate) fn fallback(why: Why, detail: &dyn std::fmt::Display) {
    FALLBACKS[why as usize].fetch_add(1, Ordering::Relaxed);
    if FALLBACKS_TOTAL[why as usize].fetch_add(1, Ordering::Relaxed) < 4 {
        tracing::info!("native memory: the old path stays for a range, {}: {detail}", WHYS[why as usize]);
    }
}

fn sections() -> std::sync::MutexGuard<'static, HashMap<usize, State>> {
    SECTIONS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The runtime made the section `handle` of `bytes` bytes for physical pages
/// (`whole`: all its pages are committed from the start; `hot`: it was made
/// write-combined). It is opened as a heap now if the host device exists, else
/// at its first view.
pub(crate) fn section(handle: usize, bytes: u64, whole: bool, hot: bool) {
    if !on() {
        return;
    }
    if hot {
        HOT_SECTIONS.lock().unwrap_or_else(|e| e.into_inner()).insert(handle);
    }
    let state = if !whole {
        // Pages not committed cannot be imported: the alias pool's section
        // (never read from title memory) or one made short of memory.
        fallback(Why::Refused, &format_args!("section {handle:#x}, {bytes:#x} bytes: not committed whole"));
        State::Refused
    } else if crate::descriptor::direct::tables_on() {
        fallback(Why::DirectTables, &format_args!("section {handle:#x}, {bytes:#x} bytes"));
        State::Refused
    } else {
        State::Pending
    };
    sections().insert(handle, state);
    ready(handle);
}

/// The runtime let go of the section `handle`, whose views are all gone: its
/// windows are forgotten, so that a section given the same handle later is
/// not taken for it. (The windows themselves, and with them the heap, are
/// never freed: the card may still be reading them.)
pub(crate) fn section_gone(handle: usize) {
    if !on() {
        return;
    }
    sections().remove(&handle);
    HOT_SECTIONS.lock().unwrap_or_else(|e| e.into_inner()).remove(&handle);
    WINDOWS.write().unwrap_or_else(|e| e.into_inner()).retain(|key, _| key.0 != handle);
}

/// What [`ready`] found.
#[derive(PartialEq, Eq)]
enum Ready {
    /// Not an imported section.
    No,
    /// Imported earlier.
    Yes,
    /// Imported by this very call.
    Now,
}

/// Whether the section `handle` is imported, opening it if it was waiting
/// for the host device and that exists now.
fn ready(handle: usize) -> Ready {
    let mut all = sections();
    let Some(state) = all.get_mut(&handle) else {
        return Ready::No;
    };
    match *state {
        State::Ready(_) => Ready::Yes,
        State::Refused => Ready::No,
        State::Pending => {
            let Some(host) = crate::host::host() else {
                return Ready::No;
            };
            match host.imported_section_heap(handle) {
                Ok(heap) => {
                    // SAFETY: a live heap.
                    let bytes = unsafe { heap.GetDesc() }.SizeInBytes;
                    IMPORTED.fetch_add(1, Ordering::Relaxed);
                    IMPORTED_BYTES.fetch_add(bytes, Ordering::Relaxed);
                    if is_hot(handle) {
                        IMPORTED_HOT.fetch_add(1, Ordering::Relaxed);
                        IMPORTED_HOT_BYTES.fetch_add(bytes, Ordering::Relaxed);
                        // What the runtime says of the heap made over a write-combined
                        // section (the processor's page property and the pool): the
                        // sign of whether the card's side took the section's kind.
                        // SAFETY: a live heap.
                        let props = unsafe { heap.GetDesc() }.Properties;
                        tracing::info!(
                            section = format_args!("{handle:#x}"),
                            kind = props.Type.0,
                            page = props.CPUPageProperty.0,
                            pool = props.MemoryPoolPreference.0,
                            "native memory: a write-combined section imported, its heap's properties"
                        );
                    }
                    tracing::info!(section = format_args!("{handle:#x}"), bytes, "native memory: a section of physical pages imported once, no copy");
                    *state = State::Ready(Heap(heap));
                    Ready::Now
                }
                Err(why) => {
                    *state = State::Refused;
                    fallback(Why::Refused, &format_args!("section {handle:#x}: {why}"));
                    Ready::No
                }
            }
        }
    }
}

/// The heap of the section `handle`, if it is imported.
fn heap_of(handle: usize) -> Option<ID3D12Heap> {
    match sections().get(&handle) {
        Some(State::Ready(heap)) => Some(heap.0.clone()),
        _ => None,
    }
}

/// What lay in `[from, to)` may be answered by another copy from now on.
fn changed(from: usize, to: usize) {
    GENERATION.fetch_add(1, Ordering::Release);
    grew(from, to);
    crate::shadow::forget_kept();
    crate::descriptor::stage::changed(from as u64, to as u64);
}

/// The runtime mapped a view of `section` at `[at, at + len)`
/// (`crate::titleviews::title_memory_view`, after the table has it).
pub(crate) fn viewed(at: usize, len: usize, section: usize) {
    if !on() {
        return;
    }
    let found = ready(section);
    if found == Ready::Now {
        // The section was waiting for the device: its views so far (this one
        // among them) become native together.
        for (start, bytes) in crate::titleviews::views_of_section(section) {
            if crate::regions::in_graphics_heap(start, start.saturating_add(bytes)) {
                add(start, bytes);
            }
        }
        return;
    }
    if found == Ready::Yes && len > 0 && crate::regions::in_graphics_heap(at, at.saturating_add(len)) {
        add(at, len);
    } else {
        remove(at);
    }
}

/// The runtime took the view `[base, base + bytes)` away
/// (`crate::titleviews::views_gone`).
pub(crate) fn gone(base: usize, bytes: usize) {
    let _ = bytes;
    if ALIVE.load(Ordering::Acquire) != 0 {
        remove(base);
    }
}

/// A native range is `[at, at + len)` from now on.
fn add(at: usize, len: usize) {
    let old = {
        let mut all = NATIVE.write().unwrap_or_else(|e| e.into_inner());
        let old = all.insert(at, len);
        ALIVE.store(all.len(), Ordering::Release);
        ALIVE_BYTES.fetch_add(len as u64, Ordering::Relaxed);
        if let Some(old) = old {
            ALIVE_BYTES.fetch_sub(old as u64, Ordering::Relaxed);
        }
        old
    };
    changed(at, at.saturating_add(len.max(old.unwrap_or(0))));
}

/// The native range that starts at `at`, if there is one, is no more.
fn remove(at: usize) {
    let old = {
        let mut all = NATIVE.write().unwrap_or_else(|e| e.into_inner());
        let old = all.remove(&at);
        ALIVE.store(all.len(), Ordering::Release);
        if let Some(old) = old {
            ALIVE_BYTES.fetch_sub(old as u64, Ordering::Relaxed);
        }
        old
    };
    if let Some(old) = old {
        changed(at, at.saturating_add(old));
    }
}

/// The part of a run of a section (its bytes from section offset `first`,
/// `run` of them) a window covers for an ask at section offset `at` of `len`
/// bytes: the 256 MiB chunk the ask starts in, cut to the run; or, where the
/// ask reaches past the chunk's end, the pages of the ask itself, cut to the
/// run. `None` if the ask is not all in the run.
fn window_span(first: u64, run: u64, at: u64, len: u64) -> Option<(u64, u64)> {
    let last = first.checked_add(run)?;
    let end = at.checked_add(len)?;
    if at < first || end > last {
        return None;
    }
    let chunk = at / CHUNK * CHUNK;
    let (lo, hi) = (chunk.max(first), (chunk + CHUNK).min(last));
    if end <= hi {
        return Some((lo, hi));
    }
    Some((at & !(PAGE - 1), end.next_multiple_of(PAGE).min(last)))
}

/// The window answering `[address, address + len)`: a copy whose buffer is
/// placed in the section's heap over the bytes the title's pages show there.
/// `Err(None)` is no native memory at all (not asked of us); `Err(Some(why))`
/// is a native range that cannot be answered.
fn window(address: u64, len: u64) -> Result<(&'static Arc<Shadow>, bool), Option<Why>> {
    let from = address as usize;
    let Some(to) = from.checked_add(len.max(1) as usize) else {
        return Err(None);
    };
    if !touches(from, to) {
        return Err(None);
    }
    let run = crate::titleviews::run_around(from).ok_or(Some(Why::Unmapped))?;
    let Some(heap) = heap_of(run.section) else {
        return Err(None);
    };
    let bytes = (to - from) as u64;
    let at = run.offset + (from - run.start) as u64;
    let Some((lo, hi)) = window_span(run.offset, run.len as u64, at, bytes) else {
        return Err(Some(if crate::titleviews::shown(from, to - from) { Why::NotContiguous } else { Why::Unmapped }));
    };
    if lo % PAGE != 0 {
        return Err(Some(Why::Refused));
    }
    let start = run.start + (lo - run.offset) as usize;
    let key: Key = (run.section, lo, start, (hi - lo) as usize);
    if let Some(&made) = WINDOWS.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return made.ok_or(Some(Why::Refused));
    }
    let Some(host) = crate::host::host() else {
        return Err(Some(Why::Late));
    };
    let mut all = WINDOWS.write().unwrap_or_else(|e| e.into_inner());
    if let Some(&made) = all.get(&key) {
        return made.ok_or(Some(Why::Refused));
    }
    let hot = is_hot(run.section);
    let made = if all.len() >= MOST_WINDOWS {
        Err("too many windows".to_owned())
    } else {
        host.section_buffer(&heap, lo, hi - lo).map(|buffer| {
            crate::host::name(&buffer, || format!("title physical pages {start:#x}+{:#x}, section {:#x}+{lo:#x}", hi - lo, run.section));
            let copy: &'static Arc<Shadow> = Box::leak(Box::new(Shadow::section_window(buffer, start as u64, hi - lo)));
            (copy, hot)
        })
    };
    match made {
        Ok(made) => {
            all.insert(key, Some(made));
            Ok(made)
        }
        Err(why) => {
            all.insert(key, None);
            drop(all);
            fallback(Why::Refused, &format_args!("{start:#x}+{:#x}: {why}", hi - lo));
            Err(Some(Why::Refused))
        }
    }
}

/// The copy holding all of title memory `[address, address + len)`, if the
/// range is native (a `len` of 0 is one byte). A native range that cannot be
/// answered is counted as a fallback and finds none.
pub(crate) fn holding(address: u64, len: u64) -> Option<&'static Arc<Shadow>> {
    if ALIVE.load(Ordering::Acquire) == 0 {
        return None;
    }
    match window(address, len) {
        Ok((copy, hot)) => {
            tick();
            BOUND_ASKS.fetch_add(1, Ordering::Relaxed);
            if len > 1 {
                BOUND_BYTES.fetch_add(len, Ordering::Relaxed);
                (if hot { &BOUND_HOT } else { &BOUND_COLD }).fetch_add(len, Ordering::Relaxed);
            }
            Some(copy)
        }
        Err(Some(why)) => {
            tick();
            fallback(why, &format_args!("{address:#x}+{len:#x}"));
            None
        }
        Err(None) => None,
    }
}

/// `bytes` were bound natively by an ask that gave no length ([`holding`]):
/// a root view's, which reads on to its end.
pub(crate) fn bound(address: u64, bytes: u64) {
    if ALIVE.load(Ordering::Acquire) != 0 && touches(address as usize, (address as usize).saturating_add(1)) {
        BOUND_BYTES.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// Whether all of `[address, address + len)` is native, answered by a window
/// (uncounted).
pub(crate) fn covers(address: u64, len: u64) -> bool {
    ALIVE.load(Ordering::Acquire) != 0 && window(address, len).is_ok()
}

/// The copy of the window holding all of `[address, address + len)` (a `len`
/// of 0 is one byte), as [`holding`] finds it but uncounted: a native
/// descriptor (`crate::descriptor::native`) is made on the window's buffer at
/// the title's creation of the view, and is no ask of the feed.
pub(crate) fn inside(address: u64, len: u64) -> Option<Arc<Shadow>> {
    // 12-20 (`LARP_NATIVE_MEM_FED`): the fed heap's own card buffer answers
    // for the graphics heap; no native range exists beside it. Memory outside
    // the heap is answered by the card copy that holds it, where that kind is
    // kept current by itself ([`Class`]); else the old path, with the reason
    // counted.
    if fed_on() {
        if let Some(copy) = fed_inside(address, len) {
            return Some(copy.clone());
        }
        let from = address as usize;
        let in_heap = from.checked_add(len.max(1) as usize).is_some_and(|to| crate::regions::in_graphics_heap(from, to));
        return if in_heap { None } else { resident_inside(address, len) };
    }
    if ALIVE.load(Ordering::Acquire) == 0 {
        return None;
    }
    window(address, len).ok().map(|(copy, _)| copy.clone())
}

/// Whether any native range meets `[from, to)`.
#[inline]
pub(crate) fn touches(from: usize, to: usize) -> bool {
    if ALIVE.load(Ordering::Acquire) == 0 || from >= to {
        return false;
    }
    // Ranges do not overlap: of those that start below `to`, the last ends
    // furthest.
    NATIVE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .range(..to)
        .next_back()
        .is_some_and(|(&start, &len)| start.saturating_add(len) > from)
}

/// The native ranges as (start, end), by start, ranges that meet joined.
/// Kept from one change of them to the next.
pub(crate) fn ranges() -> Arc<Vec<(usize, usize)>> {
    let generation = GENERATION.load(Ordering::Acquire);
    let mut cached = MERGED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((of, merged)) = cached.as_ref()
        && *of == generation
    {
        return merged.clone();
    }
    let merged = Arc::new(merge(&NATIVE.read().unwrap_or_else(|e| e.into_inner())));
    *cached = Some((generation, merged.clone()));
    merged
}

/// `all` (start -> bytes) as ranges, those that meet joined.
fn merge(all: &BTreeMap<usize, usize>) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for (&start, &len) in all {
        match out.last_mut() {
            Some(last) if last.1 >= start => last.1 = last.1.max(start.saturating_add(len)),
            _ => out.push((start, start.saturating_add(len))),
        }
    }
    out
}

/// An announcement of `bytes` was left out of the feed.
pub(crate) fn skipped(bytes: usize) {
    SKIPPED_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
}

/// The first ask of a new frame says the last frame's counts: sections
/// imported, native ranges alive, windows made, bytes bound natively,
/// announcement bytes skipped, fallbacks by reason. Debug each frame, info
/// every 300th.
fn tick() {
    let frame = crate::frame::current();
    let last = LAST_FRAME.swap(frame, Ordering::Relaxed);
    if last == frame {
        return;
    }
    let (asks, bytes, skipped) =
        (BOUND_ASKS.swap(0, Ordering::Relaxed), BOUND_BYTES.swap(0, Ordering::Relaxed), SKIPPED_BYTES.swap(0, Ordering::Relaxed));
    let fall: [u64; 5] = std::array::from_fn(|i| FALLBACKS[i].swap(0, Ordering::Relaxed));
    let (hot, cold) = (BOUND_HOT.swap(0, Ordering::Relaxed), BOUND_COLD.swap(0, Ordering::Relaxed));
    let (alive, alive_bytes) = (ALIVE.load(Ordering::Relaxed), ALIVE_BYTES.load(Ordering::Relaxed));
    let windows = WINDOWS.read().unwrap_or_else(|e| e.into_inner()).len();
    let line = format!(
        "native memory, frame {last}: sections imported {} ({} bytes), native ranges {alive} ({alive_bytes} bytes), windows {windows}, \
         asks bound natively {asks}, bytes bound natively {bytes} (in write-combined sections {hot}, in cached \
         sections {cold}; write-combined sections imported {}, {} bytes), announcement bytes skipped {skipped}, fallbacks (direct \
         tables {}, refused {}, not contiguous {}, unmapped {}, late {})",
        IMPORTED.load(Ordering::Relaxed),
        IMPORTED_BYTES.load(Ordering::Relaxed),
        IMPORTED_HOT.load(Ordering::Relaxed),
        IMPORTED_HOT_BYTES.load(Ordering::Relaxed),
        fall[0],
        fall[1],
        fall[2],
        fall[3],
        fall[4]
    );
    if frame % 300 == 0 {
        tracing::info!("{line}");
    } else {
        tracing::debug!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_native_range_answers_nothing() {
        assert!(holding(0x1000, 16).is_none());
        assert!(!covers(0x1000, 16));
        assert!(inside(0x1000, 16).is_none());
        assert!(!touches(0, usize::MAX));
        assert!(ranges().is_empty());
    }

    #[test]
    fn fed_asks_are_bound_not_fed_or_outside() {
        assert_eq!(fed_class(true, true, false), Fed::Bound);
        // Not held, buffer not made, inside the graphics heap: not yet fed.
        assert_eq!(fed_class(false, false, true), Fed::NotFed);
        // Not held, buffer not made, elsewhere: outside.
        assert_eq!(fed_class(false, false, false), Fed::Outside);
        // Made, but the ask is not all in it (or in another memory).
        assert_eq!(fed_class(false, true, true), Fed::Outside);
        assert_eq!(fed_class(false, true, false), Fed::Outside);
    }

    #[test]
    fn the_fed_switch_is_off_without_the_variable() {
        // The unit test process sets neither switch: nothing is answered.
        assert!(!fed_on());
        assert!(inside(0x1000, 16).is_none());
    }

    #[test]
    fn a_copy_is_answered_only_in_a_class_the_card_keeps_current() {
        let owned = Shape { owned: true, ..Shape::default() };
        assert_eq!(class_of(owned), Ok(Class::Owned));
        assert_eq!(class_of(Shape { taken: true, ..owned }), Ok(Class::Taken));
        assert_eq!(class_of(Shape { uploaded: true, ..owned }), Ok(Class::Object));
        assert_eq!(class_of(Shape { pieces: true, ..owned }), Ok(Class::Piece));
        // A mirrored copy is refreshed at a bind: declined.
        assert_eq!(class_of(Shape::default()), Err(Decline::Mirrored));
        // The fed heap's copy is for the heap's range only.
        assert_eq!(class_of(Shape { fed: true, ..owned }), Err(Decline::Fed));
    }

    #[test]
    fn every_class_and_decline_has_words() {
        assert_eq!(CLASSES.len(), RES_ASKS.len());
        assert_eq!(Class::Owned as usize, CLASSES.len() - 1);
        assert_eq!(DECLINES.len(), RES_DECLINED.len());
        assert_eq!(Decline::Unavailable as usize, DECLINES.len() - 1);
    }

    #[test]
    fn nothing_resident_without_a_registered_buffer() {
        assert_eq!(crate::shadow::resident(0x4000_0000, 16).err(), Some(Decline::NoBuffer));
        assert_eq!(crate::shadow::resident(u64::MAX, 16).err(), Some(Decline::NoBuffer));
    }

    #[test]
    fn memory_no_buffer_holds_is_placed_by_where_the_tables_say_it_lies() {
        assert_eq!(place_of(true, false, false), Place::WcHeap);
        assert_eq!(place_of(false, true, false), Place::Coherent);
        assert_eq!(place_of(false, false, false), Place::Other);
        // Nothing is mapped in the first 64 KiB, whatever else says.
        assert_eq!(place_of(true, true, true), Place::Null);
        assert_eq!(Place::Other as usize, PLACES.len() - 1);
        assert_eq!(NO_BUFFER_PLACE.len(), PLACES.len());
    }

    #[test]
    fn native_growth_is_taken_once_with_its_ranges_and_overflows_to_everywhere() {
        // The only test that notes growth (the switch is off, so nothing else does).
        assert_eq!(take_grown(), Grown::Nothing);
        let before = growth();
        note_grown(0x1000, 0x2000);
        // A range inside one noted says nothing new.
        note_grown(0x1400, 0x1800);
        note_grown(0x9000, 0xa000);
        assert_eq!(growth(), before + 2);
        assert_eq!(take_grown(), Grown::Ranges(vec![(0x1000, 0x2000), (0x9000, 0xa000)]));
        assert_eq!(take_grown(), Grown::Nothing);
        for i in 0..=GROWN_MAX {
            note_grown(0x10_0000 + i * 0x100, 0x10_0000 + i * 0x100 + 0x10);
        }
        assert_eq!(take_grown(), Grown::Everywhere);
        assert_eq!(take_grown(), Grown::Nothing);
        // Off, nothing is noted.
        let now = growth();
        grew(0x1000, 0x2000);
        assert_eq!(growth(), now);
    }

    #[test]
    fn every_reason_has_words() {
        assert_eq!(WHYS.len(), FALLBACKS.len());
        assert_eq!(Why::Late as usize, WHYS.len() - 1);
    }

    #[test]
    fn a_window_is_the_chunk_of_the_ask_cut_to_the_run() {
        let mib = 1u64 << 20;
        // A run of 600 MiB from offset 1 GiB + 64 KiB.
        let first = (1 << 30) + PAGE;
        let run = 600 * mib;
        // An ask in the first chunk: the chunk's part of the run.
        assert_eq!(window_span(first, run, first + 5 * mib, 4096), Some((first, (1u64 << 30) + CHUNK)));
        // An ask in the second chunk: the whole chunk, cut at the run's end.
        let second = (1u64 << 30) + CHUNK + mib;
        assert_eq!(window_span(first, run, second, 4096), Some(((1 << 30) + CHUNK, (1 << 30) + 2 * CHUNK)));
        // An ask in the last, short chunk: cut to the run's end.
        let third = (1u64 << 30) + 2 * CHUNK + mib;
        assert_eq!(window_span(first, run, third, 4096), Some(((1 << 30) + 2 * CHUNK, first + run)));
        // An ask across a chunk's end: its own pages.
        let across = (1u64 << 30) + CHUNK - 0x1800;
        let page_below = (1u64 << 30) + CHUNK - PAGE;
        assert_eq!(window_span(first, run, across, 0x3000), Some((page_below, (1u64 << 30) + CHUNK + PAGE)));
        // Outside the run, or past its end.
        assert_eq!(window_span(first, run, first - 1, 2), None);
        assert_eq!(window_span(first, run, first + run - 1, 2), None);
        assert_eq!(window_span(first, run, u64::MAX, 2), None);
    }

    #[test]
    fn native_ranges_join_where_they_meet() {
        let mut all = BTreeMap::new();
        all.insert(0x10000, 0x10000);
        all.insert(0x20000, 0x8000);
        all.insert(0x40000, 0x10000);
        assert_eq!(merge(&all), vec![(0x10000, 0x28000), (0x40000, 0x50000)]);
        assert!(merge(&BTreeMap::new()).is_empty());
    }
}
