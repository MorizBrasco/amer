// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The textures of the game's files, from their bytes to the slots that show them (`docs/PC_RENDER.md`, "The files' textures").
//!
//! The engine decides by itself which levels of a texture it wants, asks the storage queue for their bytes and writes the views. Where it kept
//! the address of the levels' memory it has a **handle** now ([`super::handles`]: the functions in which it took, grew and gave back that memory
//! are replaced for good). Here are the books of those handles ([`Files`]): which levels a texture has, which are on their way, which slots
//! show it.
//!
//! The levels a handle is to have next are a [`Change`]. The bytes of its reads land in buffers of ours; the thread that brings the last of one
//! lays the levels in it out in rows. When all are there, a texture for just these levels is filled by the card's copying queue: with the rows,
//! and with the levels the older one has already. Then the handle's slots are written anew, and the older texture goes when no list reads it.
//! So the picture never waits for a texture, and what it shows is always whole. Only work that would read one that is on its way, and may be done
//! only once, waits for it ([`Files::wait`]).
//!
//! A texture nobody shows any more stays on the card as long as there is room ([`Store`]): when the engine wants it again, nothing is read.
//!
//! The few textures the title fills itself lie in memory of its own, at an address. Their handles are ours alone ([`Files::plain`]); every time the
//! title says that it wrote one, what lies there becomes a new texture, which takes the place of the one before ([`Plain`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant};

use larp_formats::texture::Layout;
use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Resource};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Threading::GetCurrentProcess;

use super::fast::Map;
use super::files_card::{self, Card, Done, Job, Made, Tex, Upload, Worker};
use super::files_tiles::{self as tiles, Key, Read, Rows};
use super::handles::{self, Content, CpuImage, HANDLE, Kind, Loaded, Range};
use super::slow::{self, On};

/// Whether the engine has a handle where it had an address.
pub(crate) use super::handles::is_handle;

/// Frames after which no list reads a slot any more that belonged to a handle the engine gave up.
const FRAMES: u64 = 6;
/// Of the card's memory, how much textures nobody shows may keep even when it is nearly full, as long as [`CLOSE`] stays free.
/// (Ported from Visix Hustler `3062cda`; scaled down cleanly on 4/6 GB cards so active VRAM stays below the WDDM budget.)
const FLOOR: u64 = 384 << 20;
const FLOOR_TIGHT: u64 = 160 << 20;
/// Smaller idle kept-texture floor on 4 GB (`< 5 GiB`) cards (`+80 MiB` local VRAM headroom; 0% effect on 6 GB+).
const FLOOR_4GB: u64 = 80 << 20;
/// How much of the card's memory stays free for everything else while [`FLOOR`] applies.
const CLOSE: u64 = 256 << 20;
const CLOSE_TIGHT: u64 = 224 << 20;
/// The same if Windows does not say how much there is: bytes of such textures.
const UNTOLD: u64 = 1 << 30;

/// Dynamic headroom reserve for `budget` (`1/8` clamped to `512 MiB..1 GiB`).
fn reserve_for(budget: u64) -> u64 {
    (budget / 8).clamp(512 << 20, 1 << 30)
}

/// How many bytes of textures nobody shows may stay on the card: what is past the reserve and is not needed by others, or
/// up to `floor` while `close` of the card stays free (Visix Hustler's kept floor).
fn may_stay(budget: u64, others: u64, floor: u64, close: u64) -> u64 {
    let plenty = budget.saturating_sub(reserve_for(budget)).saturating_sub(others);
    let least = floor.min(budget.saturating_sub(close).saturating_sub(others));
    plenty.max(least)
}

/// `LARP_KEPT_FLOOR_MB`: how much may stay while the card is nearly full; 0 turns it off, the most is 4096.
fn floor_from(value: Option<&str>, default: u64) -> u64 {
    value.and_then(|v| v.trim().parse::<u64>().ok()).map_or(default, |mib| mib.min(4096) << 20)
}

fn default_floor_for(is_4gb: bool, is_tight: bool) -> u64 {
    if is_4gb {
        FLOOR_4GB
    } else if is_tight {
        FLOOR_TIGHT
    } else {
        FLOOR
    }
}

fn floor() -> u64 {
    static MOST: OnceLock<u64> = OnceLock::new();
    let default = default_floor_for(super::card::is_4gb(), super::card::is_tight());
    *MOST.get_or_init(|| floor_from(std::env::var("LARP_KEPT_FLOOR_MB").ok().as_deref(), default))
}
/// Bytes of loaded textures that wait for a thread to lay them out. (Past it whoever brings one does it himself.)
const STAGED: usize = 256 << 20;
/// Memory for reads that is kept for the next ones, in blocks of two to the power of so much and more.
const BLOCKS: usize = 96 << 20;
const LEAST: u32 = 12;
const CLASSES: usize = 16;
/// How long the processor waits for a texture it wants to look into.
const LOOK: Duration = Duration::from_secs(2);
/// So often somebody looks after the textures in the title's memory ([`Files::look_over`]), at so many bytes of it at the most.
const ROUND: Duration = Duration::from_millis(250);
const ROUND_BYTES: u64 = 8 << 20;
/// Frames after which one of them that no slot shows is forgotten.
const ALONE: u64 = 600;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tests: the card is through with a texture so long after its first bytes at the soonest (`LARP_PC_RENDER_LATE_FILES`, milliseconds).
fn late_files() -> Duration {
    static LATE: OnceLock<Duration> = OnceLock::new();
    *LATE.get_or_init(|| Duration::from_millis(std::env::var("LARP_PC_RENDER_LATE_FILES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)))
}

/// A texture of the files as a view shows it.
#[derive(Clone)]
pub(crate) struct FileTexture {
    /// The view's words, with the levels as the texture has them.
    pub(crate) words: [u32; 10],
    /// (Whoever shows it holds the place it lies in.)
    there: Arc<Made>,
}

impl FileTexture {
    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.there.resource
    }

    pub(crate) fn named_by_passes(&self) {
        self.there.named_by_passes();
    }
}

/// Who writes the views of the files' textures into slots. A slot has a turn, which ends when something else is written into it.
///
/// Nobody hands a slot what it is to show: he says that there is something new, and `now` answers what there is at that moment. It is asked while
/// the slot is nobody else's. So whoever is held up on his way to a slot never brings it something older than it has.
pub(crate) trait Shows: Send + Sync {
    /// The slot is still in this turn.
    fn there(&self, slot: u32, turn: u32) -> bool;
    /// There is something new for it, or what was on its way came to nothing.
    fn arrived(&self, slot: u32, turn: u32, now: &dyn Fn() -> Seen);
    /// The engine gave up what it shows some frames ago.
    fn left(&self, slot: u32, turn: u32);
    /// The title wrote what it shows. If that is still on its way (`now`), whoever reads the slot from now on waits for it.
    fn awaited(&self, slot: u32, turn: u32, now: &dyn Fn() -> bool);
}

/// What a resource object that the engine asks for with a handle in the address's place is to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// One of the texture behind the handle.
    Given,
    /// None: the handle is of a texture the engine streams, or of none any more.
    Nothing,
    Refused,
}

/// What there is to show of a handle just now.
pub(crate) enum Seen {
    /// This (`None`: the texture has no such view). `coming`: what the view is meant for is still on its way.
    Here { what: Option<FileTexture>, coming: bool },
    /// Nothing yet, but the card is about to have it.
    Coming,
    Nothing,
}

/// Blocks of memory reads go into, by size.
#[derive(Default)]
struct Blocks(Mutex<([Vec<usize>; CLASSES], usize)>);

/// One of them.
struct Block {
    at: usize,
    class: usize,
    blocks: Arc<Blocks>,
}

impl Blocks {
    fn layout(class: usize) -> std::alloc::Layout {
        std::alloc::Layout::from_size_align(1 << (LEAST as usize + class), 64).expect("a power of two")
    }

    fn take(self: &Arc<Self>, bytes: usize) -> Block {
        let class = (bytes.next_power_of_two().trailing_zeros().max(LEAST) - LEAST) as usize;
        let free = {
            let mut b = lock(&self.0);
            let free = b.0.get_mut(class).and_then(Vec::pop);
            b.1 -= if free.is_some() { Self::layout(class).size() } else { 0 };
            free
        };
        let at = free.unwrap_or_else(|| {
            let layout = Self::layout(class);
            // SAFETY: a layout of some size. (Noughts: nobody ever sees what somebody else left there.)
            let at = unsafe { std::alloc::alloc_zeroed(layout) };
            if at.is_null() {
                std::alloc::handle_alloc_error(layout);
            }
            at as usize
        });
        Block { at, class, blocks: self.clone() }
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        let bytes = Blocks::layout(self.class).size();
        {
            let mut b = lock(&self.blocks.0);
            if self.class < CLASSES && b.1 + bytes <= BLOCKS {
                b.0[self.class].push(self.at);
                b.1 += bytes;
                return;
            }
        }
        // SAFETY: a block of this layout nobody else has.
        unsafe { std::alloc::dealloc(self.at as *mut u8, Blocks::layout(self.class)) };
    }
}

/// Where bytes of the game's files go that somebody wants at an address.
pub(crate) enum Landing {
    /// There.
    There,
    /// Into what the bytes of a texture's levels are read into, from this one of them on.
    Texture(Arc<Buffer>, usize),
    /// Partly into that: nowhere.
    Across,
}

/// Where the bytes of one read land.
pub(crate) struct Buffer {
    block: Block,
    bytes: usize,
    handle: u64,
    /// The change they are for (`None`: for nobody).
    change: Option<u64>,
    /// Where they lie in the texture's bytes.
    offset: u64,
    landed: Mutex<Landed>,
}

#[derive(Default)]
struct Landed {
    /// What is there: from, to. No two of them touch.
    pieces: BTreeMap<usize, usize>,
    bytes: usize,
    failed: bool,
}

impl Landed {
    /// These are there as well. (Some may come twice.)
    fn add(&mut self, from: usize, to: usize) {
        let touching: Vec<(usize, usize)> = self.pieces.range(..=to).rev().take_while(|&(_, &end)| end >= from).map(|(&a, &b)| (a, b)).collect();
        let (mut all, mut before) = ((from, to), 0);
        for (a, b) in touching {
            self.pieces.remove(&a);
            before += b - a;
            all = (all.0.min(a), all.1.max(b));
        }
        self.pieces.insert(all.0, all.1);
        self.bytes += all.1 - all.0 - before;
    }
}

/// What a texture is called in the game's files, and its first level: the same name is the same picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Name {
    path: u32,
    index: u32,
    first: u32,
}

/// A whole texture on the card.
struct Stored {
    tex: Arc<Tex>,
    key: Key,
    /// Handles that have it, or are about to. With none it is kept since then ([`Store::kept`]).
    users: u32,
    since: u64,
    bytes: u64,
}

/// Every whole texture of a name.
#[derive(Default)]
struct Store {
    named: HashMap<Name, Stored>,
    /// Those nobody has, the one that was let go first in front.
    kept: BTreeMap<u64, Name>,
    kept_bytes: u64,
    times: u64,
}

impl Store {
    fn find(&mut self, name: Name, key: &Key) -> Option<Arc<Tex>> {
        let s = self.named.get_mut(&name).filter(|s| s.key == *key)?;
        if s.users == 0 {
            self.kept.remove(&s.since);
            self.kept_bytes -= s.bytes;
            s.tex.set_nobodys(false);
        }
        s.users += 1;
        Some(s.tex.clone())
    }

    /// A new one has this name from now on, and one that has it. `false`: another in use has the name already.
    fn enter(&mut self, name: Name, key: Key, tex: &Arc<Tex>) -> bool {
        if let Some(s) = self.named.get(&name) {
            if s.users > 0 {
                return false;
            }
            self.kept.remove(&s.since);
            self.kept_bytes -= s.bytes;
        }
        self.named.insert(name, Stored { tex: tex.clone(), key, users: 1, since: 0, bytes: 0 });
        true
    }

    /// One less has it.
    fn leave(&mut self, name: Name, tex: &Arc<Tex>) {
        let Some(s) = self.named.get_mut(&name).filter(|s| Arc::ptr_eq(&s.tex, tex)) else { return };
        s.users -= 1;
        if s.users == 0 {
            self.times += 1;
            (s.since, s.bytes) = (self.times, tex.bytes());
            self.kept.insert(s.since, name);
            self.kept_bytes += s.bytes;
            tex.set_nobodys(true);
        }
    }

    /// There is nothing in this one, whoever has it: nobody finds it any more. (That happens too seldom to keep its name with it.)
    fn forget(&mut self, tex: &Arc<Tex>) {
        let Some((&name, s)) = self.named.iter().find(|(_, s)| Arc::ptr_eq(&s.tex, tex)) else { return };
        if s.users == 0 {
            self.kept.remove(&s.since);
            self.kept_bytes -= s.bytes;
        }
        self.named.remove(&name);
    }

    /// Lets go of those nobody has, but for so many bytes. How many went.
    fn trim(&mut self, bytes: u64) -> u64 {
        let mut n = 0;
        while self.kept_bytes > bytes
            && let Some((_, name)) = self.kept.pop_first()
        {
            if let Some(s) = self.named.remove(&name) {
                self.kept_bytes -= s.bytes;
                n += 1;
            }
        }
        n
    }
}

/// The levels a handle is to have next: from `first` on, of which `new` (from, up to) come with reads of their own.
struct Change {
    id: u64,
    first: u32,
    new: (u32, u32),
    tex: Option<Arc<Tex>>,
    /// Reads not all of whose bytes are laid out.
    open: u32,
    /// All of its reads are asked for.
    issued: bool,
    /// Levels and slices that are laid out, and their rows.
    done: BTreeSet<(u32, u32)>,
    uploads: Vec<Upload>,
    name: Option<Name>,
    /// Its texture was on the card already.
    found: bool,
    since: Option<Instant>,
}

/// What a loaded texture has beside the others: it came whole with its resource and never changes.
struct Loading {
    /// The title's texture names the handle, and whether anybody has said so.
    named: bool,
    told: bool,
    /// Resource objects of the title's that stand for it.
    objects: u32,
    /// The beginning of its bytes, for the title's function that reads rows.
    start: Arc<[u8]>,
}

/// What a texture in memory of the title's own has beside the others: the title writes it as often as it likes.
struct Plain {
    address: u64,
    /// The [`sum`] of what it was made from the last time, and another one that was seen in its memory since.
    sum: Option<u64>,
    seen: Option<u64>,
    /// It was written while the one before was on its way.
    again: bool,
    /// The object it belonged to is gone: what lies in the memory now may be anything.
    left: bool,
    /// No slot has shown it since this frame.
    alone: Option<u64>,
}

/// A slot, its turn, and the words of its view (`None`: all of the texture).
type Ask = (u32, u32, Option<[u32; 10]>);

struct Record {
    key: Key,
    layout: Option<Arc<Layout>>,
    kind: Kind,
    cpu_read: bool,
    shifted: bool,
    content: Option<Content>,
    changes: VecDeque<Change>,
    changed: u64,
    /// The first level of the last change.
    target: u32,
    /// The texture after every change that is complete, the name it has in the store, and whether nothing is missing in it.
    latest: Option<Arc<Tex>>,
    name: Option<Name>,
    whole: bool,
    /// The one the card is through with, and how many are on their way there.
    shown: Option<Arc<Tex>>,
    flying: u32,
    /// Goes up with everything that came, or came to nothing.
    came: u32,
    /// The slots that show it: the slot's turn, and the view's words (`None`: all of the texture).
    slots: Map<u32, (u32, Option<[u32; 10]>)>,
    look_at: usize,
    /// The finest level for the processor: its slices so far, and all of them.
    plain: BTreeMap<u32, Vec<u8>>,
    image: Option<CpuImage>,
    loaded: Option<Loading>,
    own: Option<Plain>,
}

impl Record {
    fn new(key: Key, layout: Option<Arc<Layout>>, kind: Kind) -> Record {
        Record {
            key,
            layout,
            kind,
            cpu_read: false,
            shifted: false,
            content: None,
            changes: VecDeque::new(),
            changed: 0,
            target: 0,
            latest: None,
            name: None,
            whole: false,
            shown: None,
            flying: 0,
            came: 0,
            slots: Map::default(),
            look_at: 64,
            plain: BTreeMap::new(),
            image: None,
            loaded: None,
            own: None,
        }
    }

    /// The slots that show it.
    fn asks(&self) -> Vec<Ask> {
        self.slots.iter().map(|(&slot, &(turn, words))| (slot, turn, words)).collect()
    }

    /// Whether what a view with these words shows of `tex` is about to be replaced.
    fn coming(&self, words: Option<&[u32; 10]>, tex: &Tex) -> bool {
        self.flying > 0 && (self.own.is_some() || finer(words, tex))
    }

    fn mips(&self) -> u32 {
        self.layout.as_ref().map_or(0, |l| l.desc.mips)
    }

    /// The levels a change to `first` brings itself: those the last one did not have. A part of a volume's bytes is worth nothing by itself; if one
    /// before it may have come to nothing, a volume's change has to bring all.
    fn brings(&self, first: u32) -> (u32, u32) {
        let before = self.target;
        if first < before
            && self.layout.as_ref().is_some_and(|l| tiles::volume(l))
            && (!self.whole || self.latest.as_ref().is_none_or(|t| t.held > before) || self.changes.iter().any(|c| c.first > before))
        {
            return (first, self.mips().max(first));
        }
        (first, before.max(first))
    }
}

/// Keep adjacent releases from one frame together. A slot can return in a different turn, so keep every pair in release order.
#[derive(Default)]
struct Leaving {
    batches: VecDeque<(u64, Vec<(u32, u32)>)>,
}

impl Leaving {
    const BATCH: usize = 4096;

    fn add(&mut self, frame: u64, slots: impl ExactSizeIterator<Item = (u32, u32)>) {
        if slots.len() == 0 {
            return;
        }
        if let Some((last, batch)) = self.batches.back_mut()
            && *last == frame
            && batch.len() + slots.len() <= Self::BATCH
        {
            batch.extend(slots);
        } else {
            self.batches.push_back((frame, slots.collect()));
        }
    }

    fn front_frame(&self) -> u64 {
        self.batches.front().map_or(u64::MAX, |l| l.0)
    }

    fn due(&mut self, now: u64) -> Option<impl Iterator<Item = Vec<(u32, u32)>> + use<>> {
        let mut ready = std::iter::from_fn(|| {
            let (since, _) = self.batches.front()?;
            if since + FRAMES > now {
                return None;
            }
            self.batches.pop_front().map(|(_, slots)| slots)
        });
        let first = ready.next()?;
        let others: Vec<_> = ready.collect();
        Some(std::iter::once(first).chain(others))
    }
}

struct Books {
    /// By a handle's number: which generation of it is the one there is, and that.
    all: Vec<(u16, Option<Box<Record>>)>,
    free: VecDeque<u32>,
    /// The handles of the textures in the title's own memory, by address and description.
    plain: BTreeMap<(u64, Key), u64>,
    store: Store,
    /// Slots of handles that were given up, batched per frame.
    leaving: Leaving,
}

fn record(all: &mut [(u16, Option<Box<Record>>)], handle: u64) -> Option<&mut Record> {
    let (n, generation) = handles::parts(handle)?;
    let (is, r) = all.get_mut(n as usize)?;
    if *is == generation { r.as_deref_mut() } else { None }
}

impl Books {
    fn get(&mut self, handle: u64) -> Option<&mut Record> {
        record(&mut self.all, handle)
    }

    fn insert(&mut self, r: Record) -> Option<u64> {
        let n = match self.free.pop_front() {
            Some(n) => n,
            None if self.all.len() < 1 << 24 => {
                self.all.push((1, None));
                self.all.len() as u32 - 1
            }
            None => return None,
        };
        let (generation, place) = &mut self.all[n as usize];
        *place = Some(Box::new(r));
        Some(handles::handle_of(n, *generation))
    }

    /// The handle names nothing any more: what it had is let go, and its slots are emptied when no list reads them.
    fn remove(&mut self, handle: u64, frame: u64) -> Option<Box<Record>> {
        self.get(handle)?;
        let (n, _) = handles::parts(handle)?;
        let (generation, place) = &mut self.all[n as usize];
        let r = place.take()?;
        *generation = generation.wrapping_add(1).max(1);
        self.free.push_back(n);
        if let Some(p) = &r.own {
            self.plain.remove(&(p.address, r.key));
        }
        for c in r.changes.iter().filter(|c| c.found) {
            if let (Some(name), Some(tex)) = (c.name, &c.tex) {
                self.store.leave(name, tex);
            }
        }
        if let (Some(name), Some(tex)) = (r.name, &r.latest) {
            self.store.leave(name, tex);
        }
        self.leaving.add(frame, r.slots.iter().map(|(&slot, &(turn, _))| (slot, turn)));
        Some(r)
    }
}

/// A texture that waits for a thread to lay it out.
struct Load {
    handle: u64,
    tex: Arc<Tex>,
    layout: Arc<Layout>,
    bytes: Bytes,
}

enum Bytes {
    /// Of a loaded one.
    Kept(Vec<u8>),
    /// In the title's memory, from here on.
    At(u64),
}

#[derive(Default)]
struct Counts {
    /// Handles given out for whole ranges, for ranges that grow in place, and for loaded textures; given up.
    whole: AtomicU64,
    in_place: AtomicU64,
    loaded: AtomicU64,
    released: AtomicU64,
    grown: AtomicU64,
    shrunk: AtomicU64,
    /// Changes that were answered from the card, and the bytes nobody had to read for them.
    found: AtomicU64,
    saved: AtomicU64,
    reads: AtomicU64,
    read: AtomicU64,
    failed: AtomicU64,
    /// Bytes laid out in rows, and microseconds that took.
    laid: AtomicU64,
    laying: AtomicU64,
    /// Changes after which the texture stayed as it was, and textures with pieces nobody brought.
    refused: AtomicU64,
    patched: AtomicU64,
    /// Textures shown, microseconds from their first bytes until then, in all and at the most.
    shown: AtomicU64,
    way: AtomicU64,
    way_most: AtomicU64,
    /// Uses of handles there are not (any more).
    stale: AtomicU64,
    trimmed: AtomicU64,
    images: AtomicU64,
    starts: AtomicU64,
    objects: AtomicU64,
    /// Of the textures in the title's memory: read, of these the same as before; writes the title told of, and those it did not; forgotten.
    plain: AtomicU64,
    same: AtomicU64,
    written: AtomicU64,
    unsaid: AtomicU64,
    alone: AtomicU64,
}

/// See the module.
pub(crate) struct Files {
    card: Arc<Card>,
    books: Mutex<Books>,
    /// Reads whose bytes are not all there, by the address of their memory; how many.
    buffers: RwLock<BTreeMap<usize, Arc<Buffer>>>,
    reading: AtomicUsize,
    blocks: Arc<Blocks>,
    layouts: Mutex<HashMap<Key, Option<Arc<Layout>>>>,
    tell: OnceLock<Weak<dyn Shows>>,
    /// Goes up with every texture the card is through with.
    done: (Mutex<u64>, Condvar),
    loads: (Mutex<VecDeque<Load>>, Condvar),
    staged: AtomicUsize,
    /// When somebody looked after the textures in the title's memory, and where he stopped.
    round: Mutex<(Instant, usize)>,
    frame: AtomicU64,
    /// Earliest frame currently queued in `books.leaving`, or `u64::MAX` when empty.
    first_left: AtomicU64,
    counts: Counts,
    odd: Mutex<BTreeMap<&'static str, u64>>,
}

/// A sum of bytes, to see whether they changed.
fn sum(bytes: &[u8]) -> u64 {
    const ODD: u64 = 0x9e37_79b9_7f4a_7c15;
    let mix = |s: u64, w: &[u8]| (s ^ u64::from_le_bytes(w.try_into().expect("eight"))).wrapping_mul(ODD).rotate_left(29);
    let mut s = [bytes.len() as u64, 1, 2, 3];
    let mut rows = bytes.chunks_exact(32);
    for row in &mut rows {
        for (s, w) in s.iter_mut().zip(row.chunks_exact(8)) {
            *s = mix(*s, w);
        }
    }
    let mut last = [0; 32];
    last[..rows.remainder().len()].copy_from_slice(rows.remainder());
    for (s, w) in s.iter_mut().zip(last.chunks_exact(8)) {
        *s = mix(*s, w);
    }
    s.iter().fold(0, |all, s| mix(all, &s.to_le_bytes()))
}

/// Copies the title's memory from `address` on into `to`. `false`: there is not so much of it (any more).
pub(super) fn copied(address: u64, to: &mut [u8]) -> bool {
    // SAFETY: Windows reads our own process, and says so if it cannot; `to` has room for as much.
    unsafe { ReadProcessMemory(GetCurrentProcess(), address as *const _, to.as_mut_ptr().cast(), to.len(), None) }.is_ok()
}

/// The word at `address` in the title's memory, if there is memory.
///
/// (Windows can also be asked what there is ([`super::buffers::readable`]). But it says how far that goes on, too, and looks at every page for
/// it: on a gigabyte that is two milliseconds. This is one microsecond.)
pub(super) fn word(address: u64) -> Option<u64> {
    let mut bytes = [0; 8];
    copied(address, &mut bytes).then(|| u64::from_le_bytes(bytes))
}

thread_local! {
    /// What a thread copies the title's memory into.
    static COPY: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Shows a copy of the title's memory (`None`: it cannot be read), and says its [`sum`].
fn with_copy<R>(address: u64, bytes: usize, look: impl FnOnce(Option<(u64, &[u8])>) -> R) -> R {
    /// So much is kept for the next one.
    const KEEP: usize = 8 << 20;
    COPY.with_borrow_mut(|copy| {
        copy.resize(bytes, 0);
        let done = copied(address, copy);
        let r = look(done.then(|| (sum(copy), &copy[..])));
        if copy.capacity() > KEEP {
            *copy = Vec::new();
        }
        r
    })
}

/// What a texture shows with a view's words.
fn shown(tex: &Arc<Tex>, words: Option<&[u32; 10]>) -> Option<FileTexture> {
    Some(FileTexture { words: tex.view(words)?, there: tex.there()? })
}

/// A view asks for finer levels than the texture has.
fn finer(words: Option<&[u32; 10]>, tex: &Tex) -> bool {
    words.map_or(0, |w| w[4]) < tex.held
}

impl Files {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Arc<Files>, String> {
        Ok(Arc::new(Files {
            card: Card::new(device)?,
            books: Mutex::new(Books { all: Vec::new(), free: VecDeque::new(), plain: BTreeMap::new(), store: Store::default(), leaving: Leaving::default() }),
            buffers: RwLock::default(),
            reading: AtomicUsize::new(0),
            blocks: Arc::default(),
            layouts: Mutex::default(),
            tell: OnceLock::new(),
            done: Default::default(),
            loads: Default::default(),
            staged: AtomicUsize::new(0),
            round: Mutex::new((Instant::now(), 0)),
            frame: AtomicU64::new(0),
            first_left: AtomicU64::new(u64::MAX),
            counts: Counts::default(),
            odd: Mutex::default(),
        }))
    }

    /// Who writes the slots. (Once.)
    pub(crate) fn shown_by(&self, who: Weak<dyn Shows>) {
        let _ = self.tell.set(who);
    }

    fn books(&self) -> MutexGuard<'_, Books> {
        lock(&self.books)
    }

    /// Counts something that should not be, and says the first of its kind whole.
    fn odd(&self, what: &'static str, whole: impl FnOnce() -> String) {
        let n = {
            let mut all = lock(&self.odd);
            let n = all.entry(what).or_default();
            *n += 1;
            *n
        };
        if n <= 3 {
            tracing::info!(what, "PC renderer: a file's texture: {}", whole());
        }
    }

    fn stale(&self, what: &'static str, handle: u64) {
        self.counts.stale.fetch_add(1, Relaxed);
        self.odd(what, || format!("of {handle:#x}, which there is not"));
    }

    fn layout(&self, key: &Key) -> Option<Arc<Layout>> {
        let mut all = lock(&self.layouts);
        if let Some(l) = all.get(key) {
            return l.clone();
        }
        let l = tiles::layout(key).map(Arc::new);
        if l.is_none() {
            self.odd("a description nobody knows how it lies in memory", || format!("{key:x?}"));
        }
        all.insert(*key, l.clone());
        l
    }

    // ---- What the engine wants.

    fn open(&self, store: &mut Store, r: &mut Record, first: u32, new: (u32, u32)) {
        let name = r.content.filter(|_| !r.cpu_read && r.layout.is_some()).map(|c| Name { path: c.path, index: c.index, first });
        let found = name.and_then(|n| store.find(n, &r.key));
        self.counts.found.fetch_add(u64::from(found.is_some()), Relaxed);
        let tex = found.clone().or_else(|| r.layout.as_ref().map(|l| Tex::new(&self.card, &r.key, l, first)));
        r.changed += 1;
        r.target = first;
        r.changes.push_back(Change {
            id: r.changed,
            first,
            new,
            tex,
            open: 0,
            issued: false,
            done: BTreeSet::new(),
            uploads: Vec::new(),
            name,
            found: found.is_some(),
            since: None,
        });
    }

    /// Completes what is complete, in the order it was asked for.
    fn advance(&self, books: &mut Books, handle: u64) {
        let Books { all, store, .. } = books;
        let Some(r) = record(all, handle) else { return };
        while r.changes.front().is_some_and(|c| c.issued && c.open == 0) {
            let c = r.changes.pop_front().expect("just seen");
            self.complete(store, handle, r, c);
        }
    }

    fn complete(&self, store: &mut Store, handle: u64, r: &mut Record, c: Change) {
        let (Some(l), Some(tex)) = (r.layout.clone(), c.tex) else { return };
        let since = c.since.unwrap_or_else(Instant::now);
        let mut name = c.name;
        let (mut whole, mut uploads, mut kept) = (true, c.uploads, None);
        if c.found {
            // (It was sent to the card before this: nothing is to be done but to wait for its turn.)
            if let (Some(n), Some(t)) = (c.name, &r.latest)
                && Arc::ptr_eq(t, &tex)
            {
                return store.leave(n, &tex);
            }
        } else {
            let (mips, slices, volume) = (l.desc.mips, tiles::slices(&l), tiles::volume(&l));
            let before = r.latest.as_ref().map(|t| t.held);
            let shrinks = c.new.0 == c.new.1;
            // Levels it counts on that never came, or none of those it brings.
            let lacks = c.new.1 < mips && before.is_none_or(|first| first > c.new.1);
            let nothing = !shrinks && !c.done.iter().any(|&(level, _)| (c.new.0..c.new.1).contains(&level));
            if shrinks && before == Some(c.first) {
                return;
            }
            if lacks || nothing || c.first >= mips {
                self.counts.refused.fetch_add(1, Relaxed);
                return self.odd("levels that came to nothing", || format!("{handle:#x} from {} on, new {:?}, it has {before:?} of {mips}", c.first, c.new));
            }
            let pieces = |levels: &mut dyn Iterator<Item = u32>| -> Vec<(u32, u32)> { levels.flat_map(|level| (0..slices).map(move |s| (level, s))).collect() };
            let is_new = |level: &u32| (c.new.0..c.new.1).contains(level);
            let mut missing: Vec<(u32, u32)> = pieces(&mut (c.new.0..c.new.1.min(mips))).into_iter().filter(|p| !c.done.contains(p)).collect();
            let older = pieces(&mut (c.first..mips).filter(|level| !is_new(level)));
            whole = missing.is_empty();
            if !older.is_empty()
                && let Some(old) = &r.latest
            {
                whole &= r.whole;
                let mut parts = Vec::with_capacity(older.len());
                for (level, slice) in older {
                    match Card::common(old, &tex, level, slice) {
                        Some(p) => parts.push(p),
                        None => missing.push((level, slice)),
                    }
                }
                kept = Some((old.clone(), parts));
            }
            if !missing.is_empty() {
                whole = false;
                // (What is whole is not given up for something that is not.)
                if volume || r.whole {
                    self.counts.refused.fetch_add(1, Relaxed);
                    return self.odd("levels with pieces missing", || format!("{handle:#x} from {} on, new {:?}: {:?}", c.first, c.new, &missing[..missing.len().min(4)]));
                }
                self.counts.patched.fetch_add(1, Relaxed);
                uploads.extend(self.card.blank(&tex, &l, &missing));
            }
            name = name.filter(|&n| whole && store.enter(n, r.key, &tex));
            tex.whole.store(whole, Relaxed);
        }
        r.flying += 1;
        self.card.send(Job { handle, into: tex.clone(), uploads, kept, since });
        if let (Some(n), Some(old)) = (r.name.take(), r.latest.take()) {
            store.leave(n, &old);
        }
        (r.latest, r.name, r.whole) = (Some(tex), name, whole);
    }

    // ---- Bytes.

    /// Bytes of a buffer are there. The thread that brings the last of them lays them out.
    /// Where bytes go that somebody wants there.
    pub(super) fn landing(&self, at: usize, bytes: usize) -> Landing {
        if self.reading.load(Relaxed) == 0 {
            return Landing::There;
        }
        let end = at.saturating_add(bytes);
        let all = self.buffers.read().unwrap_or_else(|e| e.into_inner());
        let around = all.range(..=at).next_back().filter(|&(&a, b)| a + b.bytes > at);
        let within = all.range(at..end).next().is_some_and(|(&a, _)| a > at);
        match around {
            Some((&a, b)) if end <= a + b.bytes => Landing::Texture(b.clone(), at - a),
            None if !within => Landing::There,
            _ => {
                self.odd("a request past the end of a buffer", || format!("{bytes} bytes at {at:#x}"));
                Landing::Across
            }
        }
    }

    pub(super) fn bytes_landed(&self, b: &Arc<Buffer>, from: usize, bytes: usize, ok: bool) {
        let failed = {
            let mut l = lock(&b.landed);
            let was = l.bytes;
            l.add(from, (from + bytes).min(b.bytes));
            l.failed |= !ok;
            if l.bytes < b.bytes || was == b.bytes {
                return;
            }
            l.failed
        };
        self.buffers.write().unwrap_or_else(|e| e.into_inner()).remove(&b.block.at);
        self.reading.fetch_sub(1, Relaxed);
        if failed {
            self.counts.failed.fetch_add(1, Relaxed);
            self.odd("a read that failed", || format!("{} bytes at {:#x} of {:#x}", b.bytes, b.offset, b.handle));
        }
        let (layout, image, tex, new, plain) = {
            let mut books = self.books();
            let Some(r) = books.get(b.handle) else { return };
            let front = r.changes.front().map(|c| c.id);
            let (cpu_read, shifted, kind, key, held) = (r.cpu_read, r.shifted, r.kind, r.key, r.latest.as_ref().map(|t| t.held));
            let Some(c) = r.changes.iter_mut().find(|c| Some(c.id) == b.change) else { return };
            c.since.get_or_insert_with(Instant::now);
            match (r.layout.clone(), c.tex.clone()) {
                (Some(l), Some(tex)) if !failed => {
                    let image = (shifted && c.first > 0).then(|| tiles::from_level(&key, c.first).map(|l| (l, c.first))).flatten();
                    // A read of the whole texture for a few new levels: it also brings those an earlier change should have, if that came to nothing or may.
                    let all = b.offset == 0 && b.bytes as u64 >= l.size && kind == Kind::InPlace && !shifted && !tiles::volume(&l);
                    let more = all && c.new.0 < c.new.1 && c.new.1 < l.desc.mips && (held.is_none_or(|h| h > c.new.1) || front != Some(c.id));
                    let new = if more { (c.first, l.desc.mips) } else { c.new };
                    (l, image, tex, new, cpu_read)
                }
                _ => {
                    // (There is nothing to lay out: the change goes on without it.)
                    c.open -= 1;
                    return self.advance(&mut books, b.handle);
                }
            }
        };
        let began = Instant::now();
        // SAFETY: every byte of it is there, and nobody writes to it any more: requests that brought them are over.
        let bytes = unsafe { std::slice::from_raw_parts(b.block.at as *const u8, b.bytes) };
        let read = match &image {
            Some((l, shift)) => Read { bytes, offset: b.offset, image: l, shift: *shift },
            None => Read { bytes, offset: b.offset, image: &layout, shift: 0 },
        };
        let (pieces, partly) = read.pieces(new);
        if partly {
            self.odd("a read with levels cut in two", || format!("{} bytes at {:#x} of {:#x} for {new:?} of {:?}, slices of {:#x}", b.bytes, b.offset, b.handle, layout.desc, layout.slice_size));
        }
        let laid = if pieces.is_empty() { None } else { self.card.lay(&tex, &read, &pieces) };
        // (During loading screens, make placed resources in parallel on loader workers; once in-world with
        // `LARP_PC_FILE_NEW_MS > 0`, defer `CreatePlacedResource2` to `files_card` so `NewPace` caps per-frame spikes.)
        if !self.card.paces_new() {
            let _ = tex.there();
        }
        let slices: Vec<(u32, Vec<u8>)> = if plain { pieces.iter().filter(|p| p.0 == 0).filter_map(|&p| Some((p.1, plain_rows(&read, p)?))).collect() } else { Vec::new() };
        self.counts.laid.fetch_add(b.bytes as u64, Relaxed);
        self.counts.laying.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        let mut books = self.books();
        let Some(r) = books.get(b.handle) else { return };
        r.plain.extend(slices);
        if plain && r.image.is_none() && r.plain.len() as u32 >= tiles::slices(&layout) {
            let bytes: Vec<u8> = std::mem::take(&mut r.plain).into_values().flatten().collect();
            r.image = Some(picture(&layout, 0, bytes));
        }
        let Some(c) = r.changes.iter_mut().find(|c| Some(c.id) == b.change) else { return };
        if let Some((upload, done)) = laid {
            c.uploads.push(upload);
            c.done.extend(done);
        }
        if new.1 > c.new.1 && (new.0..new.1).all(|level| (0..tiles::slices(&layout)).all(|s| c.done.contains(&(level, s)))) {
            c.new = new;
        }
        c.open -= 1;
        self.advance(&mut books, b.handle);
    }

    /// Lays a loaded texture out and sends it to the card.
    fn load(&self, handle: u64, tex: &Arc<Tex>, layout: &Arc<Layout>, bytes: &[u8]) {
        let began = Instant::now();
        let read = Read { bytes, offset: 0, image: layout, shift: 0 };
        let (pieces, partly) = read.pieces((0, layout.desc.mips));
        let (mut uploads, done) = match (!pieces.is_empty()).then(|| self.card.lay(tex, &read, &pieces)).flatten() {
            Some((upload, done)) => (vec![upload], done),
            None => (Vec::new(), Vec::new()),
        };
        let all = (0..layout.desc.mips).flat_map(|level| (0..tiles::slices(layout)).map(move |s| (level, s)));
        let missing: Vec<(u32, u32)> = all.filter(|p| !done.contains(p)).collect();
        if partly || !missing.is_empty() {
            self.odd("a loaded texture whose bytes are not all there", || format!("{handle:#x}: {} bytes of {:?} ({}), {} pieces missing", bytes.len(), layout.desc, layout.size, missing.len()));
            self.counts.patched.fetch_add(1, Relaxed);
            uploads.extend(self.card.blank(tex, layout, &missing));
        }
        self.counts.laid.fetch_add(bytes.len() as u64, Relaxed);
        self.counts.laying.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        // (As in `bytes_landed`: defer in-world when `NewPace` is active.)
        if !self.card.paces_new() {
            let _ = tex.there();
        }
        self.card.send(Job { handle, into: tex.clone(), uploads, kept: None, since: began });
    }

    // ---- The title's own memory.

    /// The handle of the texture of this description in memory of the title's own. (Nobody asked for it before: what lies there is on its way now.)
    pub(crate) fn plain(&self, address: u64, desc: &[u32; 14]) -> Option<u64> {
        let key = tiles::key(desc);
        let layout = self.layout(&key).filter(|_| address != 0)?;
        let mut books = self.books();
        let handle = match books.plain.get(&(address, key)) {
            Some(&handle) => handle,
            None => {
                let mut r = Record::new(key, Some(layout), Kind::Whole);
                r.own = Some(Plain { address, sum: None, seen: None, again: false, left: true, alone: None });
                let handle = books.insert(r)?;
                books.plain.insert((address, key), handle);
                handle
            }
        };
        let r = books.get(handle)?;
        let p = r.own.as_mut()?;
        p.alone = None;
        if std::mem::take(&mut p.left) {
            self.read_again(handle, r);
        }
        Some(handle)
    }

    /// The same if somebody asked for it before.
    pub(crate) fn known(&self, address: u64, desc: &[u32; 14]) -> Option<u64> {
        self.books().plain.get(&(address, tiles::key(desc))).copied()
    }

    /// What lies in the title's memory now is on its way to the card: at once, or behind the one that is.
    fn read_again(&self, handle: u64, r: &mut Record) {
        let (Some(p), Some(layout)) = (&mut r.own, &r.layout) else { return };
        p.again = r.flying > 0;
        if p.again {
            return;
        }
        r.flying = 1;
        let tex = Tex::new(&self.card, &r.key, layout, 0);
        tex.came_whole();
        let load = Load { handle, tex, layout: layout.clone(), bytes: Bytes::At(p.address) };
        lock(&self.loads.0).push_back(load);
        self.loads.1.notify_one();
    }

    /// Lays out what lies in the title's memory, if it is not what is shown already.
    fn load_plain(&self, l: &Load, address: u64) {
        self.counts.plain.fetch_add(1, Relaxed);
        with_copy(address, l.layout.size as usize, |copy| {
            let new = {
                let mut books = self.books();
                let Some(p) = books.get(l.handle).and_then(|r| r.own.as_mut()) else { return };
                p.seen = None;
                match copy {
                    Some((sum, _)) => p.sum.replace(sum) != Some(sum),
                    None => false,
                }
            };
            match copy {
                Some((_, bytes)) if new => self.load(l.handle, &l.tex, &l.layout, bytes),
                Some(_) => {
                    self.counts.same.fetch_add(1, Relaxed);
                    self.arrive(l.handle, None);
                }
                None => {
                    self.odd("a texture in memory that is not there", || format!("{address:#x}: {:?}", l.layout.desc));
                    self.arrive(l.handle, None);
                }
            }
        });
    }

    /// Looks after the textures in the title's memory, a part of them at a time. Those no slot shows any more are forgotten. The memory of the others is
    /// compared with what they were made from: a write the title said nothing of is found so. (Twice the same, or it is being written.)
    fn look_over(&self) {
        let who = self.tell.get().and_then(Weak::upgrade);
        let now = self.frame.load(Relaxed);
        let mut looks = Vec::new();
        {
            let mut round = lock(&self.round);
            let mut books = self.books();
            let all: Vec<u64> = books.plain.values().copied().collect();
            let (mut bytes, first) = (0, round.1);
            for n in 0..all.len() {
                let handle = all[(first + n) % all.len()];
                let Some(r) = books.get(handle) else { continue };
                if let Some(who) = &who {
                    r.slots.retain(|&slot, &mut (turn, _)| who.there(slot, turn));
                }
                let (Some(p), Some(layout)) = (&mut r.own, &r.layout) else { continue };
                if r.slots.is_empty() {
                    if now >= *p.alone.get_or_insert(now) + ALONE && r.flying == 0 {
                        self.counts.alone.fetch_add(1, Relaxed);
                        self.remove_handle(&mut books, handle, now);
                    }
                    continue;
                }
                p.alone = None;
                if r.flying == 0 && !p.left && (looks.is_empty() || bytes + layout.size <= ROUND_BYTES) {
                    bytes += layout.size;
                    looks.push((handle, p.address, layout.size as usize));
                    round.1 = (first + n + 1) % all.len();
                }
            }
            round.0 = Instant::now();
        }
        for (handle, address, bytes) in looks {
            let Some(sum) = with_copy(address, bytes, |copy| copy.map(|c| c.0)) else { continue };
            let mut books = self.books();
            let Some(r) = books.get(handle).filter(|r| r.flying == 0) else { continue };
            let Some(p) = r.own.as_mut() else { continue };
            if p.sum == Some(sum) {
                p.seen = None;
            } else if p.seen.replace(sum) == Some(sum) {
                self.counts.unsaid.fetch_add(1, Relaxed);
                let what = format!("{address:#x}: {:?}", r.layout.as_ref().map(|l| l.desc));
                self.read_again(handle, r);
                drop(books);
                self.odd("a texture in memory the title wrote without a word", || what);
            }
        }
    }

    // ---- The card's end.

    fn done(&self, what: Done) {
        match what {
            Done::Filled(job) => self.publish(job),
            Done::Moved(tex) => self.moved(&tex),
        }
    }

    /// A texture lies elsewhere from now on: the slots that show it are written anew. (Lists that read them have the other place until they have run.)
    fn moved(&self, tex: &Arc<Tex>) {
        let handles = lock(&tex.by).clone();
        for handle in handles {
            let told = self.books().get(handle).filter(|r| r.shown.as_ref().is_some_and(|t| Arc::ptr_eq(t, tex))).map_or(Vec::new(), |r| r.asks());
            self.tell(handle, told);
        }
    }

    /// Slots that show a handle are to look what there is to show now.
    fn tell(&self, handle: u64, slots: Vec<Ask>) {
        if let Some(who) = self.tell.get().and_then(Weak::upgrade) {
            for (slot, turn, words) in slots {
                who.arrived(slot, turn, &|| self.seen(handle, words.as_ref()));
            }
        }
    }

    /// The card is through with a texture: every slot that shows its handle shows it.
    fn publish(&self, job: Job) {
        // (What the rows lay in is free again at once.)
        let Job { handle, into: tex, uploads, kept, since } = job;
        drop((uploads, kept));
        let filled = tex.is_filled();
        if !filled {
            self.refuse(handle, &tex);
        }
        let late = late_files();
        if !late.is_zero() {
            std::thread::sleep(late.saturating_sub(since.elapsed()));
        }
        self.arrive(handle, filled.then_some(&tex));
        let (c, way) = (&self.counts, since.elapsed().as_micros() as u64);
        c.shown.fetch_add(1, Relaxed);
        c.way.fetch_add(way, Relaxed);
        c.way_most.fetch_max(way, Relaxed);
    }

    /// The card had no memory for a texture for too long, or for one it was to take levels over from: in the books the handle has what it shows again, as
    /// after a read that failed, so that nothing is made of the one that is not there.
    fn refuse(&self, handle: u64, tex: &Arc<Tex>) {
        self.counts.refused.fetch_add(1, Relaxed);
        self.odd("a texture that came to nothing", || format!("{handle:#x} from {} on", tex.held));
        let mut books = self.books();
        let Books { all, store, .. } = &mut *books;
        let Some(r) = record(all, handle) else { return };
        store.forget(tex);
        if r.latest.as_ref().is_some_and(|t| Arc::ptr_eq(t, tex)) {
            r.latest = r.shown.clone();
            r.name = None;
            r.whole = r.latest.as_ref().is_some_and(|t| t.whole.load(Relaxed));
        }
        // (What lies in the title's memory is taken for new the next time somebody looks.)
        if let Some(p) = r.own.as_mut().filter(|_| !tex.is_never()) {
            p.sum = None;
        }
    }

    /// What was on its way to a handle is there, or came to nothing.
    fn arrive(&self, handle: u64, tex: Option<&Arc<Tex>>) {
        let told = {
            let mut books = self.books();
            if let Some(tex) = tex {
                // (Those that show something else by now are forgotten from time to time.)
                let mut by = lock(&tex.by);
                if by.len() >= 16 && by.len().is_power_of_two() {
                    by.retain(|&h| books.get(h).is_some_and(|r| r.shown.as_ref().is_some_and(|t| Arc::ptr_eq(t, tex))));
                }
                if !by.contains(&handle) {
                    by.push(handle);
                }
            }
            books.get(handle).map_or(Vec::new(), |r| {
                r.flying -= 1;
                r.came = r.came.wrapping_add(1);
                if tex.is_some() {
                    r.shown = tex.cloned();
                }
                if r.own.as_ref().is_some_and(|p| p.again) {
                    self.read_again(handle, r);
                }
                // (A slot whose handle never had anything keeps what it showed before.)
                if r.shown.is_some() || r.own.is_some() { r.asks() } else { Vec::new() }
            })
        };
        self.tell(handle, told);
        *lock(&self.done.0) += 1;
        self.done.1.notify_all();
    }

    /// Sends textures to the card and shows them when they are there, until the process ends.
    pub(crate) fn work(&self) {
        super::strayed::begin(self.card.luid());
        let mut worker = Worker::default();
        loop {
            if worker.turn(&self.card, &mut |d| self.done(d)) {
                self.trim();
            }
            worker.wait(&self.card);
        }
    }

    /// The next one that waits for a thread to lay it out is through when this returns.
    #[cfg(test)]
    pub(crate) fn once(&self) {
        let next = lock(&self.loads.0).pop_front();
        if let Some(l) = next {
            self.lay(&l);
        }
        let mut worker = Worker::default();
        loop {
            worker.turn(&self.card, &mut |d| self.done(d));
            if worker.idle(&self.card) {
                break;
            }
            worker.wait(&self.card);
        }
    }

    /// Everything that was asked for is done when this returns.
    #[cfg(test)]
    pub(crate) fn settle(&self) {
        loop {
            let Some(l) = lock(&self.loads.0).pop_front() else { break };
            self.lay(&l);
        }
        let mut worker = Worker::default();
        loop {
            worker.turn(&self.card, &mut |d| self.done(d));
            if worker.idle(&self.card) {
                break;
            }
            worker.wait(&self.card);
        }
        // (One that was written while it was on its way comes again.)
        if !lock(&self.loads.0).is_empty() {
            self.settle();
        }
    }

    fn lay(&self, l: &Load) {
        match &l.bytes {
            Bytes::Kept(bytes) => {
                self.load(l.handle, &l.tex, &l.layout, bytes);
                self.staged.fetch_sub(bytes.len(), Relaxed);
            }
            Bytes::At(address) => self.load_plain(l, *address),
        }
    }

    /// Lays loaded textures and those in the title's memory out, and looks after the latter, until the process ends.
    pub(crate) fn work_loads(&self) {
        loop {
            let load = {
                let mut all = lock(&self.loads.0);
                loop {
                    match all.pop_front() {
                        Some(l) => break Some(l),
                        // (One at a time is enough for that.)
                        None if self.round.try_lock().is_ok_and(|r| r.0.elapsed() >= ROUND) => break None,
                        None => all = self.loads.1.wait_timeout(all, ROUND).unwrap_or_else(|e| e.into_inner()).0,
                    }
                }
            };
            match load {
                Some(l) => self.lay(&l),
                None => self.look_over(),
            }
        }
    }

    /// Textures nobody shows go when the card has no room for them.
    fn trim(&self) {
        let budget = self.card.budget();
        let (_, spare) = self.card.memory();
        let mut books = self.books();
        let kept = books.store.kept_bytes;
        let close = if super::card::is_tight() { CLOSE_TIGHT } else { CLOSE };
        let most = budget.map_or(UNTOLD, |(budget, used)| {
            let others = used.saturating_sub(spare + kept);
            let allowed = may_stay(budget, others, floor(), close);
            // Only wipe kept textures to 0 when the card actually failed an allocation AND headroom is below `close`,
            // preventing transient single-allocation failures from triggering a 178k texture re-read thrash storm.
            if self.card.is_full() && used.saturating_add(close) > budget { 0 } else { allowed }
        });
        let most = most.min(super::promise::may_stay(kept, spare));
        let gone = books.store.trim(most);
        self.counts.trimmed.fetch_add(gone, Relaxed);
    }

    // ---- Views.

    /// The view of a handle is written into a slot in this turn: what there is to show, and it is told of everything that comes.
    pub(crate) fn view(&self, handle: u64, slot: u32, turn: u32, words: Option<&[u32; 10]>) -> Seen {
        {
            let mut books = self.books();
            let Some(r) = books.get(handle) else {
                drop(books);
                self.stale("a view", handle);
                return Seen::Nothing;
            };
            if r.slots.len() >= r.look_at {
                if let Some(who) = self.tell.get().and_then(Weak::upgrade) {
                    r.slots.retain(|&s, &mut (turn, _)| who.there(s, turn));
                }
                r.look_at = (2 * r.slots.len()).max(64);
            }
            r.slots.insert(slot, (turn, words.copied()));
        }
        self.seen(handle, words)
    }

    /// What there is to show of a handle just now with these words.
    fn seen(&self, handle: u64, words: Option<&[u32; 10]>) -> Seen {
        let (tex, coming) = {
            let mut books = self.books();
            match books.get(handle) {
                Some(r) => match &r.shown {
                    Some(t) => (t.clone(), r.coming(words, t)),
                    None if r.flying > 0 => return Seen::Coming,
                    None => return Seen::Nothing,
                },
                None => return Seen::Nothing,
            }
        };
        Seen::Here { what: shown(&tex, words), coming }
    }

    /// What the books say of the textures a slot shows, for the log.
    pub(crate) fn said_of(&self, slot: u32) -> String {
        let books = self.books();
        let of = books.all.iter().filter_map(|(_, r)| r.as_deref()).filter_map(|r| r.slots.get(&slot).map(|s| (r, s.0)));
        let all: Vec<String> = of
            .map(|(r, turn)| {
                let own = r.own.as_ref().map(|p| format!(", the title's own at {:#x} (again: {}, left: {})", p.address, p.again, p.left));
                let shown = r.shown.as_ref().map(|t| t.held);
                let (what, open) = (&r.key[2..10], r.changes.iter().map(|c| (c.first, c.open, c.issued)).collect::<Vec<_>>());
                format!("turn {turn}, {what:?} shown from {shown:?}, {} on their way, {} came, changes {open:?}{}", r.flying, r.came, own.unwrap_or_default())
            })
            .collect();
        if all.is_empty() { "of nobody's".into() } else { all.join("; ") }
    }

    /// What a handle shows with these words right now, for work that is about to read it: one that is on its way is waited for.
    pub(crate) fn now(&self, handle: u64, words: Option<&[u32; 10]>, limit: Duration) -> Option<FileTexture> {
        let mut first = None;
        let mut ready = || {
            let mut books = self.books();
            let Some(r) = books.get(handle) else { return true };
            let first = *first.get_or_insert(r.came);
            // (One the title writes faster than it is brought: the next may have been read before the last write, the one behind it was not.)
            let enough = r.own.is_some() && r.came.wrapping_sub(first) >= 2;
            enough || r.flying == 0 || r.shown.as_ref().is_some_and(|t| !r.coming(words, t))
        };
        if !ready() {
            self.wait(limit, ready);
        }
        let tex = self.books().get(handle)?.shown.clone()?;
        shown(&tex, words)
    }

    /// Work waits for what is on its way to a slot: that goes before everything else.
    pub(crate) fn first(&self, slot: u32) {
        let mut books = self.books();
        let mut its = |handle: u64| books.get(handle).is_some_and(|r| r.slots.contains_key(&slot));
        files_card::to_the_front(&mut lock(&self.loads.0), |l| its(l.handle));
        self.card.first(&mut its);
    }

    /// Waits until something is so that textures which arrive make so. Whether it is.
    pub(crate) fn wait(&self, limit: Duration, mut so: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + limit;
        let mut done = lock(&self.done.0);
        loop {
            if so() {
                return true;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            done = self.done.1.wait_timeout(done, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    fn remove_handle(&self, books: &mut Books, handle: u64, frame: u64) -> Option<Box<Record>> {
        let removed = books.remove(handle, frame);
        if removed.is_some() {
            self.first_left.store(books.leaving.front_frame(), Relaxed);
        }
        removed
    }

    pub(crate) fn frame(&self) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        self.card.frame(now);
        if now < self.first_left.load(Relaxed).saturating_add(FRAMES) {
            return;
        }
        let gone = {
            let mut books = self.books();
            let due = books.leaving.due(now);
            self.first_left.store(books.leaving.front_frame(), Relaxed);
            due
        };
        if let Some(gone) = gone
            && let Some(who) = self.tell.get().and_then(Weak::upgrade)
        {
            gone.flatten().for_each(|(slot, turn)| who.left(slot, turn));
        }
    }

    /// A loaded texture nothing of the title's names any more goes.
    fn unnamed(&self, books: &mut Books, handle: u64) {
        let over = books.get(handle).and_then(|r| r.loaded.as_ref()).is_some_and(|l| l.told && !l.named && l.objects == 0);
        if over {
            self.counts.released.fetch_add(1, Relaxed);
            self.remove_handle(books, handle, self.frame.load(Relaxed));
        }
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let (there, slots, flying, open, kept, kept_bytes, plain) = {
            let b = self.books();
            let all = b.all.iter().filter_map(|(_, r)| r.as_ref());
            let (there, slots, flying, open) = all.fold((0, 0, 0, 0), |(t, s, f, o), r| (t + 1, s + r.slots.len(), f + r.flying, o + r.changes.len()));
            (there, slots, flying, open, b.store.kept.len(), b.store.kept_bytes, b.plain.len())
        };
        let odd: Vec<String> = lock(&self.odd).iter().map(|(k, n)| format!("{k} ({n})")).collect();
        let shown = n(&c.shown).max(1);
        format!(
            "files: {there} handles in {slots} slots ({} whole, {} that grow, {} loaded so far; {} given up), {} times finer, {} coarser, {open} changes open, {flying} on their way; \
             {} reads with {} MiB ({} failed), {} answered from the card ({} MiB not read); {} MiB laid out in {:.0} ms; {} shown, {:.2} ms after their first bytes, {:.0} at the most; \
             {} came to nothing, {} patched; {kept} kept with {} MiB, {} let go; the processor looked into {}, took {} beginnings; {} objects; {} stale; in the title's own memory {plain}: written {} times, and {} without a word; {} read, {} the same as before, {} \
             forgotten; {}{}",
            n(&c.whole),
            n(&c.in_place),
            n(&c.loaded),
            n(&c.released),
            n(&c.grown),
            n(&c.shrunk),
            n(&c.reads),
            n(&c.read) >> 20,
            n(&c.failed),
            n(&c.found),
            n(&c.saved) >> 20,
            n(&c.laid) >> 20,
            n(&c.laying) as f64 / 1000.0,
            n(&c.shown),
            n(&c.way) as f64 / 1000.0 / shown as f64,
            n(&c.way_most) as f64 / 1000.0,
            n(&c.refused),
            n(&c.patched),
            kept_bytes >> 20,
            n(&c.trimmed),
            n(&c.images),
            n(&c.starts),
            n(&c.objects),
            n(&c.stale),
            n(&c.written),
            n(&c.unsaid),
            n(&c.plain),
            n(&c.same),
            n(&c.alone),
            self.card.line(),
            if odd.is_empty() { String::new() } else { format!("; odd: {}", odd.join(", ")) },
        )
    }
}

/// A piece's rows without gaps.
fn plain_rows(read: &Read<'_>, piece: (u32, u32)) -> Option<Vec<u8>> {
    let r = Rows::of(read.image, piece.0 - read.shift, 1);
    let mut to = vec![0; r.bytes() as usize];
    read.lay(&[piece], &[(0, r)], &mut to)[0].then_some(to)
}

/// A level's rows, slice after slice, as the title's readers get them.
fn picture(l: &Layout, level: u32, bytes: Vec<u8>) -> CpuImage {
    let r = Rows::of(l, level, 1);
    let of = |n: u32| (n >> level).max(1);
    let depth = if tiles::volume(l) { of(l.desc.depth) } else { tiles::slices(l) };
    CpuImage { bytes: bytes.into(), width: of(l.desc.width), height: of(l.desc.height), depth, row_bytes: r.row, rows: r.rows }
}

/// What the functions in place of the engine's streaming ask ([`super::handles`], which says what each is for).
impl Files {
    pub(super) fn hand_out(&self, range: &Range) -> u64 {
        match range.kind {
            Kind::Whole => &self.counts.whole,
            Kind::InPlace => &self.counts.in_place,
        }
        .fetch_add(1, Relaxed);
        let key = tiles::key(&range.desc);
        let mut r = Record::new(key, self.layout(&key), range.kind);
        (r.cpu_read, r.shifted, r.content) = (range.cpu_read, range.shifted, range.content);
        let new = (range.first, r.mips().max(range.first));
        let mut books = self.books();
        self.open(&mut books.store, &mut r, range.first, new);
        books.insert(r).unwrap_or(HANDLE)
    }

    pub(super) fn set_levels(&self, handle: u64, first: u32) {
        let mut books = self.books();
        let Books { all, store, .. } = &mut *books;
        let Some(r) = record(all, handle).filter(|r| r.loaded.is_none()) else {
            drop(books);
            return self.stale("levels", handle);
        };
        if first < r.target { &self.counts.grown } else { &self.counts.shrunk }.fetch_add(1, Relaxed);
        let new = r.brings(first);
        self.open(store, r, first, new);
    }

    pub(super) fn wants_reads(&self, handle: u64) -> bool {
        self.books().get(handle).and_then(|r| r.changes.back()).is_none_or(|c| c.issued || !c.found)
    }

    pub(super) fn not_read(&self, bytes: u64) {
        self.counts.saved.fetch_add(bytes, Relaxed);
    }

    pub(super) fn read_into(&self, handle: u64, offset: u64, bytes: u64) -> *mut u8 {
        self.counts.reads.fetch_add(1, Relaxed);
        self.counts.read.fetch_add(bytes, Relaxed);
        let block = self.blocks.take(bytes as usize);
        let at = block.at;
        let change = {
            let mut books = self.books();
            let open = books.get(handle).and_then(|r| r.changes.back_mut()).filter(|c| !c.issued && !c.found);
            open.map(|c| {
                c.open += 1;
                c.id
            })
        };
        if change.is_none() {
            self.stale("a read", handle);
        }
        let b = Arc::new(Buffer { block, bytes: bytes as usize, handle, change, offset, landed: Mutex::default() });
        self.buffers.write().unwrap_or_else(|e| e.into_inner()).insert(at, b);
        self.reading.fetch_add(1, Relaxed);
        at as *mut u8
    }

    pub(super) fn issued(&self, handle: u64) {
        let mut books = self.books();
        match books.get(handle).and_then(|r| r.changes.iter_mut().rev().find(|c| !c.issued)) {
            Some(c) => c.issued = true,
            None => {
                drop(books);
                return self.stale("the end of its reads", handle);
            }
        }
        self.advance(&mut books, handle);
    }

    pub(super) fn reads_pending(&self, handle: u64) -> bool {
        self.books().get(handle).is_some_and(|r| r.changes.iter().any(|c| c.open > 0))
    }

    pub(super) fn release(&self, handle: u64) {
        let gone = {
            let mut books = self.books();
            self.remove_handle(&mut books, handle, self.frame.load(Relaxed))
        };
        match gone {
            Some(r) => {
                self.counts.released.fetch_add(1, Relaxed);
                if r.changes.iter().any(|c| c.open > 0) {
                    self.odd("given up with reads on their way", || format!("{handle:#x}"));
                }
            }
            None => self.stale("the end", handle),
        }
    }

    pub(super) fn cpu_image(&self, handle: u64) -> Option<CpuImage> {
        self.books().get(handle)?.image.clone()
    }

    pub(super) fn hand_out_loaded(&self, l: &Loaded) -> u64 {
        self.counts.loaded.fetch_add(1, Relaxed);
        let key = tiles::key(&l.desc);
        let layout = self.layout(&key);
        let bytes: &[u8] = if l.memory == 0 || l.size == 0 {
            &[]
        } else {
            // SAFETY: the title has read all of the texture before it puts it in its place.
            unsafe { std::slice::from_raw_parts(l.memory as *const u8, l.size as usize) }
        };
        let tex = layout.as_ref().filter(|_| !bytes.is_empty()).map(|l| {
            let t = Tex::new(&self.card, &key, l, 0);
            t.came_whole();
            t
        });
        let mut r = Record::new(key, layout.clone(), Kind::Whole);
        (r.latest, r.whole, r.flying) = (tex.clone(), true, u32::from(tex.is_some()));
        r.loaded = Some(Loading { named: false, told: false, objects: 0, start: bytes[..l.row_prefix_len.min(bytes.len())].into() });
        let Some(handle) = self.books().insert(r) else { return HANDLE };
        let (Some(tex), Some(layout)) = (tex, layout) else {
            self.odd("a loaded texture with nothing to show", || format!("{} bytes of {key:x?}", l.size));
            return handle;
        };
        // (Its memory may go as soon as it is in its place: what waits is a copy.)
        if self.staged.fetch_add(bytes.len(), Relaxed) + bytes.len() <= STAGED {
            lock(&self.loads.0).push_back(Load { handle, tex, layout, bytes: Bytes::Kept(bytes.to_vec()) });
            self.loads.1.notify_one();
        } else {
            self.staged.fetch_sub(bytes.len(), Relaxed);
            self.load(handle, &tex, &layout, bytes);
        }
        handle
    }

    pub(super) fn is_loaded(&self, handle: u64) -> bool {
        self.books().get(handle).is_some_and(|r| r.loaded.is_some())
    }

    pub(super) fn field_names(&self, handle: u64, names: bool) {
        let mut books = self.books();
        if let Some(l) = books.get(handle).and_then(|r| r.loaded.as_mut()) {
            (l.named, l.told) = (names, true);
            self.unnamed(&mut books, handle);
        }
    }

    pub(super) fn level_image(&self, handle: u64, level: u32) -> Option<CpuImage> {
        self.counts.images.fetch_add(1, Relaxed);
        let began = Instant::now();
        let image = self.read_level(handle, level);
        slow::spent(On::Images, began.elapsed());
        image
    }

    fn read_level(&self, handle: u64, level: u32) -> Option<CpuImage> {
        self.wait(LOOK, || self.books().get(handle).is_none_or(|r| r.flying == 0));
        let (tex, layout) = {
            let mut books = self.books();
            // (One with an object may be another by now: the title draws and copies into those.)
            let r = books.get(handle).filter(|r| r.loaded.as_ref().is_some_and(|l| l.objects == 0))?;
            (r.shown.clone()?, r.layout.clone()?)
        };
        Some(picture(&layout, level, self.card.read(&tex, &layout, level)?))
    }

    pub(super) fn memory_start(&self, handle: u64, bytes: usize) -> Result<Arc<[u8]>, String> {
        self.counts.starts.fetch_add(1, Relaxed);
        let mut books = self.books();
        let l = books.get(handle).and_then(|r| r.loaded.as_ref()).ok_or("no loaded texture")?;
        // (All that the title can reach of a texture this wide, or all there is.)
        if l.start.is_empty() && bytes > 0 { Err("nothing of its bytes is kept".into()) } else { Ok(l.start.clone()) }
    }

}

/// What the engine's objects of textures say ([`super::resources`]).
impl Files {
    /// It asks for one with a handle in the address's place, and describes the texture.
    pub(super) fn object_asked(&self, handle: u64, desc: &[u32; 14]) -> Asked {
        let mut books = self.books();
        let Some(r) = books.get(handle) else {
            drop(books);
            self.stale("an object", handle);
            return Asked::Nothing;
        };
        let Some(l) = r.loaded.as_mut() else { return Asked::Nothing };
        // (Whatever is in its gaps says nothing. How it lies in memory is left out where the title's own function made the description.)
        let same = (0..desc.len()).all(|i| matches!(i, 1 | 13) || desc[i] == r.key[i] || i == 11 && desc[i] == 0);
        if r.latest.is_none() || !same {
            self.odd("an object that is not like its texture", || format!("{handle:#x}: {desc:x?}, not {:x?}", r.key));
            return Asked::Refused;
        }
        l.objects += 1;
        self.counts.objects.fetch_add(1, Relaxed);
        Asked::Given
    }

    /// One of a handle is gone.
    pub(super) fn object_gone(&self, handle: u64) {
        let mut books = self.books();
        if let Some(l) = books.get(handle).and_then(|r| r.loaded.as_mut()) {
            l.objects = l.objects.saturating_sub(1);
            self.unnamed(&mut books, handle);
        }
    }

    /// The title made one whose memory of its own begins at `address`, or has written all it wanted into the textures there.
    pub(super) fn memory_written(&self, address: u64) {
        let mut told = Vec::new();
        {
            let mut books = self.books();
            let all: Vec<u64> = books.plain.range((address, [0; 14])..=(address, [u32::MAX; 14])).map(|(_, &h)| h).collect();
            for handle in all {
                let Some(r) = books.get(handle) else { continue };
                let Some(p) = r.own.as_mut() else { continue };
                self.counts.written.fetch_add(1, Relaxed);
                p.left = false;
                self.read_again(handle, r);
                told.extend(r.slots.iter().map(|(&slot, &(turn, _))| (handle, slot, turn)));
            }
        }
        if let Some(who) = self.tell.get().and_then(Weak::upgrade) {
            for (handle, slot, turn) in told {
                who.awaited(slot, turn, &|| self.books().get(handle).is_some_and(|r| r.flying > 0));
            }
        }
    }

    /// One whose memory begins there is gone.
    pub(super) fn memory_left(&self, address: u64) {
        let mut books = self.books();
        let all: Vec<u64> = books.plain.range((address, [0; 14])..=(address, [u32::MAX; 14])).map(|(_, &h)| h).collect();
        for handle in all {
            if let Some(p) = books.get(handle).and_then(|r| r.own.as_mut()) {
                p.left = true;
            }
        }
    }
}

#[cfg(test)]
#[path = "files_tests.rs"]
pub(super) mod tests;
