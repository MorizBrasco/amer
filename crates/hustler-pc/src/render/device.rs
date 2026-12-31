// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The engine's device: what its code takes for the console's (`docs/PC_RENDER.md`, "The device").
//!
//! The engine asks one object for everything it draws with: memory for buffers and textures, the records of views, pipelines, queues and lists. Its
//! graphics functions are replaced, and the card gets all that from us; so what it gets here is what its own code goes on with: sizes, addresses,
//! records it only copies, and objects it names things by. Nothing on the card is made in this file.
//!
//! It calls methods by their places in the console's table. Those that its code was found to call are here; if it calls another, the log says
//! which, and from where ([`super::objects::missing`]).
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIDevice1, IDXGIDevice2};
use windows::core::{GUID, Interface};

use super::created;
use super::files::{self, Asked, Files};
use super::met::Met;
use super::objects::{self, DEVICE, DISPLAY, DONE, HEAP, Head, Method, NOT_THERE, Objects, PIPELINE, Table, fine, given, kept, none, object, one_of, stays, thing};
use super::pace::Pace;
use super::resources::{self, Block, Give, Hears, Of, Take};
use super::sizes::{self, Size};
use super::views::Writer;

/// `E_INVALIDARG`, `E_OUTOFMEMORY`, `E_NOINTERFACE` and `S_FALSE`.
const REFUSED: i32 = 0x8007_0057_u32 as i32;
const NO_ROOM: i32 = 0x8007_000E_u32 as i32;
const NO_SUCH: i32 = 0x8000_4002_u32 as i32;
const TIME_IS_UP: i32 = 1;

/// Bytes the engine has for a record, by the type of its heap: views, samplers, targets, depth.
const RECORDS: [u32; 4] = [32, 16, 128, 128];
const VIEWS: u32 = 0;

/// See the module.
#[repr(C)]
pub(super) struct Device {
    head: Head,
    /// Where the card finds constants that are all noughts, for code of the console's runtime in the engine: none of it runs.
    no_constants: u64,
    /// The first says that calls come here which that code could answer by itself.
    console: [u32; 16],
    of: Parts,
}

const _: () = assert!(std::mem::offset_of!(Device, of) == 0x58);

/// What it is made of.
pub(super) struct Parts {
    pub(super) objects: Objects,
    /// Writes records of views.
    pub(super) writer: Writer,
    /// Has the textures of the game's files.
    pub(super) files: Arc<Files>,
    pub(super) hears: Arc<dyn Hears>,
    /// Is shown what the engine creates.
    pub(super) met: Arc<Met>,
    /// The title's functions for memory.
    pub(super) memory: (Take, Give),
    pub(super) pace: Pace,
}

static DEVICES: Table<160> = Table({
    let mut f = object::<Device, 160>(none!(DEVICE: 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15));
    f[0] = side as Method;
    f[2] = stays as Method;
    f[7] = one as Method; // 0x38: cards
    f[8] = queue as Method; // 0x40
    f[9] = memory_of_lists as Method; // 0x48
    f[13] = feature as Method; // 0x68
    f[14] = heap as Method; // 0x70
    f[15] = record_size as Method; // 0x78
    f[16] = root_signature as Method; // 0x80
    f[17] = constants as Method; // 0x88
    f[18] = shader_view as Method; // 0x90
    f[19] = unordered_view as Method; // 0x98
    f[20] = target_view as Method; // 0xa0
    f[21] = depth_view as Method; // 0xa8
    f[24] = copies as Method; // 0xc0
    f[25] = sizes_of as Method; // 0xc8
    f[26] = kind_of_heap as Method; // 0xd0
    f[27] = own_memory as Method; // 0xd8
    f[36] = fence as Method; // 0x120
    f[39] = queries as Method; // 0x138
    f[41] = command_signature as Method; // 0x148
    f[48] = queue as Method; // 0x180: with the engine it is on
    f[57] = from_library as Method; // 0x1c8
    f[61] = sampler as Method; // 0x1e8
    f[62] = compute_pipeline as Method; // 0x1f0
    f[67] = from_library as Method; // 0x218
    f[69] = fine as Method; // 0x228: which errors are worth a word
    f[70] = placed_shader_view as Method; // 0x230
    f[71] = placed_unordered_view as Method; // 0x238
    f[73] = list as Method; // 0x248
    f[76] = own_memory as Method; // 0x260: with the console's compression
    f[78] = frames_every as Method; // 0x270
    f[79] = fine as Method; // 0x278: when in a frame its events are
    f[80] = waits as Method; // 0x280
    f[81] = statistics as Method; // 0x288
    f[86] = pipeline as Method; // 0x2b0
    f[108] = sizes_of_each as Method; // 0x360
    f[127] = own_memory_laid_out as Method; // 0x3f8
    f[133] = at_address as Method; // 0x428
    f
});

impl Device {
    /// The textures of the game's files, and those the processor writes.
    pub(super) fn files(&self) -> &Files {
        &self.of.files
    }

    /// (The engine never lets go of its device: whoever gives it this one keeps it for good.)
    pub(super) fn new(of: Parts) -> Box<Device> {
        let mut console = [0; 16];
        console[0] = 1;
        Box::new(Device { head: Head::new(&DEVICES), no_constants: 0, console, of })
    }

    pub(super) fn address(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }

    pub(super) fn line(&self) -> String {
        debug_assert!(self.no_constants == 0 && self.console[0] == 1);
        format!("device: {}; {}; {}", self.of.pace.line(), resources::line(), self.of.met.line())
    }
}

/// Gives the engine what it asked for.
fn answer(out: *mut usize, object: usize) -> i32 {
    if out.is_null() {
        return REFUSED;
    }
    // SAFETY: the engine's place for a pointer.
    unsafe { out.write_unaligned(object) };
    DONE
}

/// What the engine describes something with, if it does.
///
/// # Safety
/// `at`: null, or the engine's words.
unsafe fn words<T: Copy>(at: *const T) -> Option<T> {
    // SAFETY: the caller's.
    (!at.is_null()).then(|| unsafe { at.read_unaligned() })
}

extern "system" fn one(_: &Device) -> u32 {
    1
}

// ---------------------------------------------------------------------------
// What the console can do.
// ---------------------------------------------------------------------------

/// Everything the engine's data and programs are made for. (What the card here cannot do, our programs do another way.)
extern "system" fn feature(_: &Device, which: u32, data: *mut u32, bytes: u32) -> i32 {
    const OPTIONS: u32 = 0;
    const ARCHITECTURE: u32 = 1;
    const LEVELS: u32 = 2;
    const FORMAT: u32 = 3;
    const SAMPLES: u32 = 4;
    /// `D3D12_FEATURE_DATA_D3D12_OPTIONS` with a word of the console's own.
    const CAN: [u32; 16] = [1, 1, 2, 3, 3, 1, 1, 1, 3, 40, 0, 0, 0, 0, 1, 2];
    const BEST: u32 = 0xc200;
    /// `DXGI_ERROR_UNSUPPORTED`.
    const NONE_OF_THEM: i32 = 0x887A_0004_u32 as i32;
    let size = match which {
        OPTIONS => 64,
        ARCHITECTURE | SAMPLES => 16,
        LEVELS => 24,
        FORMAT => 12,
        _ => {
            tracing::warn!("PC renderer: the engine asks its device for feature {which}, which ours does not know");
            return NOT_THERE;
        }
    };
    if data.is_null() || bytes != size {
        return REFUSED;
    }
    // SAFETY: so many bytes of the engine's; the levels' pointer names as many as stand in front of it.
    unsafe {
        match which {
            OPTIONS => data.cast::<[u32; 16]>().write_unaligned(CAN),
            ARCHITECTURE => {
                if data.read() != 0 {
                    return REFUSED;
                }
                // (It draws at once, not in tiles; the processor shares all of its memory, caches and all.)
                data.add(1).cast::<[u32; 3]>().write_unaligned([0, 1, 1]);
            }
            LEVELS => {
                let (count, levels) = (data.read(), data.add(2).cast::<*const u32>().read_unaligned());
                if levels.is_null() {
                    return REFUSED;
                }
                match (0..count as usize).map(|i| levels.add(i).read()).filter(|&l| l <= BEST).max() {
                    Some(level) => data.add(4).write(level),
                    None => return NONE_OF_THEM,
                }
            }
            // (Every use there is of every format.)
            FORMAT => data.add(1).cast::<[u32; 2]>().write_unaligned([0x7fff_ffff, 0xffff]),
            _ => data.add(3).write(matches!(data.add(1).read(), 1 | 2 | 4 | 8).into()),
        }
    }
    DONE
}

/// A heap of a type D3D12 has a name for, spelled out.
extern "system" fn kind_of_heap(out: *mut [u32; 5], _: &Device, cards: u32, kind: u32) -> *mut [u32; 5] {
    const SPELLED_OUT: u32 = 4;
    /// `D3D12_CPU_PAGE_PROPERTY`: the processor cannot reach it, and it can as its own.
    const PAGES: [u32; 2] = [1, 3];
    let pages = match kind {
        1 => PAGES[0],
        2 | 3 => PAGES[1],
        _ => 0,
    };
    let cards = cards.max(1);
    // SAFETY: the engine's place for them.
    unsafe { out.write_unaligned([SPELLED_OUT, pages, (pages != 0).into(), cards, cards]) };
    out
}

extern "system" fn sizes_of(out: *mut Size, _: &Device, _cards: u32, count: u32, of: *const [u32; 14]) -> *mut Size {
    // SAFETY: as many descriptions of the engine's, and its place for the answer.
    unsafe {
        let all = if of.is_null() { &[] } else { std::slice::from_raw_parts(of, count as usize) };
        out.write_unaligned(sizes::in_a_row(all.iter(), |_, _, _| {}));
    }
    out
}

/// (Each description has four words more, and the answer for each says where it would lie.)
extern "system" fn sizes_of_each(out: *mut Size, _: &Device, _cards: u32, count: u32, of: *const [u32; 18], each: *mut [u64; 3]) -> *mut Size {
    // SAFETY: as above; `each` has as many places, if there is one.
    unsafe {
        let all = if of.is_null() { &[] } else { std::slice::from_raw_parts(of, count as usize) };
        let all = all.iter().map(|d| d.first_chunk::<14>().expect("eighteen are more"));
        let said = |i: usize, at: u64, s: Size| {
            if !each.is_null() {
                each.add(i).write_unaligned([at, s.step, s.bytes]);
            }
        };
        out.write_unaligned(sizes::in_a_row(all, said));
    }
    out
}

// ---------------------------------------------------------------------------
// Records of views.
// ---------------------------------------------------------------------------

/// `D3D12_DESCRIPTOR_HEAP_DESC`, and behind it where the engine wants the records to be.
#[repr(C)]
#[derive(Clone, Copy)]
struct Wanted {
    desc: [u32; 4],
    at: u64,
    bytes: u64,
}

#[repr(align(64))]
#[derive(Clone, Copy)]
struct Line {
    _bytes: [u8; 64],
}

/// Memory for records: the engine's, or some of ours.
#[repr(C)]
struct Records {
    head: Head,
    desc: [u32; 4],
    first: u64,
    /// (Nobody looks at them through this.)
    _ours: Box<[Line]>,
}

static HEAPS: Table<20> = Table({
    let mut f = object::<Records, 20>(none!(HEAP: 0 1));
    f[8] = heap_description as Method; // 0x40
    f[9] = first_record as Method; // 0x48: for the processor
    f[10] = first_record as Method; // 0x50: for the card
    f
});

extern "system" fn heap(_: &Device, wanted: *const Wanted, _: usize, out: *mut usize) -> i32 {
    // SAFETY: the engine's description. (Where it says no place there is memory of its stack.)
    let Some(w) = (unsafe { words(wanted) }) else { return REFUSED };
    let [kind, count, ..] = w.desc;
    let Some(size) = RECORDS.get(kind as usize).map(|&r| u64::from(r) * u64::from(count.max(1))) else { return REFUSED };
    let theirs = w.at != 0 && w.bytes == size;
    let ours = vec![Line { _bytes: [0; 64] }; if theirs { 0 } else { size.div_ceil(64) as usize }].into_boxed_slice();
    let first = if theirs { w.at } else { ours.as_ptr() as u64 };
    answer(out, given(Records { head: Head::new(&HEAPS), desc: w.desc, first, _ours: ours }))
}

extern "system" fn heap_description(this: &Records, out: *mut [u32; 4]) {
    if !out.is_null() {
        // SAFETY: the engine's place for it.
        unsafe { out.write_unaligned(this.desc) };
    }
}

extern "system" fn first_record(this: &Records) -> u64 {
    this.first
}

extern "system" fn record_size(_: &Device, kind: u32) -> u32 {
    RECORDS.get(kind as usize).copied().unwrap_or(0)
}

/// `D3D12_CONSTANT_BUFFER_VIEW_DESC`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Bytes {
    address: u64,
    size: u32,
}

extern "system" fn constants(this: &Device, of: *const Bytes, record: u64) {
    // SAFETY: the engine's description.
    let of = unsafe { words(of) }.unwrap_or_default();
    this.of.writer.constants(record, of.address, of.size);
}

extern "system" fn shader_view(this: &Device, object: usize, desc: *const [u32; 10], record: u64) {
    // SAFETY: the engine's description.
    this.of.writer.of_object(record, false, object, unsafe { words(desc) }.as_ref());
}

/// (The object with the count of what was appended is one the engine does without.)
extern "system" fn unordered_view(this: &Device, object: usize, _count: usize, desc: *const [u32; 10], record: u64) {
    // SAFETY: the engine's description.
    this.of.writer.of_object(record, true, object, unsafe { words(desc) }.as_ref());
}

extern "system" fn placed_shader_view(this: &Device, of: *const [u32; 14], desc: *const [u32; 16], record: u64) {
    this.placed(false, of, desc, record);
}

extern "system" fn placed_unordered_view(this: &Device, of: *const [u32; 14], desc: *const [u32; 16], record: u64) {
    this.placed(true, of, desc, record);
}

impl Device {
    fn placed(&self, unordered: bool, of: *const [u32; 14], desc: *const [u32; 16], record: u64) {
        // SAFETY: the engine's descriptions.
        if let (Some(of), Some(desc)) = unsafe { (words(of), words(desc)) } {
            self.of.writer.placed(record, unordered, &of, &desc);
        }
    }
}

extern "system" fn target_view(_: &Device, object: usize, desc: *const [u32; 6], record: u64) {
    of_target(false, object, desc, record);
}

extern "system" fn depth_view(_: &Device, object: usize, desc: *const [u32; 6], record: u64) {
    of_target(true, object, desc, record);
}

fn of_target(depth: bool, object: usize, desc: *const [u32; 6], record: u64) {
    if record != 0 {
        // SAFETY: the engine's description, and its place for the record.
        unsafe { super::targets::write(record, depth, object, words(desc).as_ref()) };
    }
}

extern "system" fn sampler(this: &Device, desc: *const [u32; 27], record: u64) {
    // SAFETY: the engine's description.
    if let Some(desc) = unsafe { words(desc) } {
        this.of.writer.sampler(record, &desc);
    }
}

extern "system" fn copies(this: &Device, count: u32, to: u64, from: u64, kind: u32) {
    let Some(&size) = RECORDS.get(kind as usize) else { return };
    if to == 0 || from == 0 {
        return;
    }
    if kind == VIEWS {
        return this.of.writer.copied(to, from, count);
    }
    // SAFETY: as many records of the engine's.
    unsafe { std::ptr::copy(from as *const u8, to as *mut u8, size as usize * count as usize) };
}

// ---------------------------------------------------------------------------
// Buffers and textures.
// ---------------------------------------------------------------------------

impl Device {
    /// One with memory of its own, for a heap of this kind.
    fn with_memory(&self, heap: *const [u32; 5], flags: u32, desc: *const [u32; 14], out: *mut usize) -> i32 {
        // SAFETY: the engine's descriptions.
        let (Some(heap), Some(desc)) = (unsafe { (words(heap), words(desc)) }) else { return REFUSED };
        let Some(size) = sizes::of(&desc) else {
            tracing::warn!("PC renderer: the engine wants something with memory that nobody knows the size of: {desc:x?}");
            return REFUSED;
        };
        let Some(memory) = Block::take(self.of.memory, size, heap[0]) else {
            tracing::warn!("PC renderer: the title's allocator has no {} KiB for {desc:x?}", size.bytes >> 10);
            return NO_ROOM;
        };
        self.made(Of { desc, heap, flags, address: memory.address(), _memory: Some(memory) }, out)
    }

    fn made(&self, mut of: Of, out: *mut usize) -> i32 {
        // (Gaps of the description: whatever was on the engine's stack.)
        (of.desc[1], of.desc[13]) = (0, 0);
        answer(out, resources::make(of, Some(&self.of.hears)))
    }
}

extern "system" fn own_memory(this: &Device, heap: *const [u32; 5], flags: u32, desc: *const [u32; 14], _state: u32, _clear: usize, _: usize, out: *mut usize) -> i32 {
    this.with_memory(heap, flags, desc, out)
}

#[allow(clippy::too_many_arguments)] // the console's
extern "system" fn own_memory_laid_out(
    this: &Device,
    heap: *const [u32; 5],
    flags: u32,
    desc: *const [u32; 14],
    _layout: u32,
    _clear: usize,
    _protected: usize,
    _others: u32,
    _formats: usize,
    _: usize,
    out: *mut usize,
) -> i32 {
    this.with_memory(heap, flags, desc, out)
}

/// One in memory the engine has already, or for a texture of the files that it has by a name.
extern "system" fn at_address(this: &Device, address: u64, desc: *const [u32; 14], _layout: u32, _clear: usize, _: usize, out: *mut usize) -> i32 {
    /// Memory only the card reaches.
    const FOR_THE_CARD: [u32; 5] = [1, 0, 0, 1, 1];
    // SAFETY: the engine's description.
    let Some(desc) = (unsafe { words(desc) }).filter(|_| address != 0) else { return REFUSED };
    if files::is_handle(address) {
        match this.of.files.object_asked(address, &desc) {
            Asked::Given => {}
            Asked::Nothing => return answer(out, 0),
            Asked::Refused => {
                answer(out, 0);
                return NO_ROOM;
            }
        }
    }
    let is_tex = desc[0] != 1 && !files::is_handle(address);
    let mut of = Of { desc, heap: FOR_THE_CARD, flags: 0, address, _memory: None };
    (of.desc[1], of.desc[13]) = (0, 0);
    let cleaned = of.desc;
    let obj = resources::make(of, Some(&this.of.hears));
    if is_tex && crate::system::memory::pool_range_of(address as usize).is_some()
        && let Some(size) = sizes::of(&cleaned)
    {
        super::poolheap::member(obj, address as usize, (address as usize).saturating_add(size.bytes as usize), &cleaned);
    }
    answer(out, obj)
}

// ---------------------------------------------------------------------------
// Pipelines.
// ---------------------------------------------------------------------------

/// A pipeline: the engine's description of it, written down ([`created`]).
#[repr(C)]
struct Described {
    head: Head,
    /// Where the console's has a packet that sets it, for code of the engine's that does not run.
    console: [u64; 14],
    words: Arc<[u8]>,
}

static PIPELINES: Table<30> = Table(object::<Described, 30>(none!(PIPELINE: 0 1 2)));

/// How the engine described the pipeline at `object`.
pub(super) fn described(object: usize) -> Option<Arc<[u8]>> {
    // SAFETY: the engine names objects it holds.
    unsafe { one_of::<Described, 30>(object, &PIPELINES) }.map(|p| p.words.clone())
}

fn with_description(this: &Device, words: Vec<u8>, out: *mut usize) -> i32 {
    let words: Arc<[u8]> = words.into();
    this.of.met.pipeline(&words);
    answer(out, given(Described { head: Head::new(&PIPELINES), console: [0; 14], words }))
}

/// `D3D12_COMPUTE_PIPELINE_STATE_DESC`, and settings for the console's card.
extern "system" fn compute_pipeline(this: &Device, desc: *const u8, _settings: u32, _: usize, _: usize, out: *mut usize) -> i32 {
    if desc.is_null() {
        return REFUSED;
    }
    // SAFETY: the engine's description, there for the call with all it names.
    let words = unsafe { created::of_compute(desc, &mut |stage, hash, code| this.of.met.program(stage, hash, code)) };
    with_description(this, words, out)
}

/// `D3D12_PIPELINE_STATE_STREAM_DESC`.
extern "system" fn pipeline(this: &Device, desc: *const (usize, *const u8), _: usize, out: *mut usize) -> i32 {
    // SAFETY: the engine's description, there for the call with all it names.
    unsafe {
        let Some((bytes, stream)) = words(desc).filter(|d| !d.1.is_null()) else { return REFUSED };
        let words = created::of_stream(stream, bytes, &mut |stage, hash, code| this.of.met.program(stage, hash, code));
        with_description(this, words, out)
    }
}

/// The console has the engine's pipelines ready-made in a file. (It has nothing for this card: the engine then describes them.)
extern "system" fn from_library(_: &Device, _which: usize, _: usize, out: *mut usize) -> i32 {
    answer(out, 0);
    NOT_THERE
}

// ---------------------------------------------------------------------------
// What it submits its work with.
// ---------------------------------------------------------------------------

extern "system" fn queue(this: &Device, desc: *const u32, _: usize, out: *mut usize) -> i32 {
    // SAFETY: the engine's description, which begins with the type of its lists.
    let Some(kind) = (unsafe { words(desc) }) else { return REFUSED };
    match this.of.objects.queue(kind) {
        Some(q) => answer(out, q),
        None => {
            tracing::warn!("PC renderer: the engine wants a queue for lists of type {kind}, which ours does not have");
            NOT_THERE
        }
    }
}

extern "system" fn memory_of_lists(this: &Device, _kind: u32, _: usize, out: *mut usize) -> i32 {
    answer(out, this.of.objects.memory())
}

extern "system" fn list(this: &Device, desc: *const u32, memory: usize, _pipeline: usize, _: usize, out: *mut usize) -> i32 {
    // SAFETY: the engine's description, which begins with the type.
    let Some(kind) = (unsafe { words(desc) }).filter(|_| memory != 0) else { return REFUSED };
    answer(out, this.of.objects.list(kind))
}

extern "system" fn fence(_: &Device, value: u64, _how: u32, _: usize, out: *mut usize) -> i32 {
    answer(out, objects::fence(value))
}

/// (Our pipelines have signatures of their own.)
extern "system" fn root_signature(_: &Device, _cards: u32, words: usize, bytes: usize, _: usize, out: *mut usize) -> i32 {
    if words == 0 || bytes == 0 { REFUSED } else { answer(out, thing()) }
}

extern "system" fn queries(_: &Device, _: usize, _: usize, out: *mut usize) -> i32 {
    answer(out, thing())
}

extern "system" fn command_signature(_: &Device, _: usize, _root: usize, _: usize, out: *mut usize) -> i32 {
    answer(out, thing())
}

// ---------------------------------------------------------------------------
// Frames.
// ---------------------------------------------------------------------------

extern "system" fn frames_every(this: &Device, _screen: usize, microseconds: u32, _pictures: u32, _how: u32) -> i32 {
    this.of.pace.set(microseconds);
    DONE
}

extern "system" fn waits(this: &Device, event: u32, milliseconds: u32, _screen: usize, how: u32, frame: *mut u64) -> i32 {
    let (came, begins) = this.of.pace.wait(event, milliseconds, how);
    if begins.is_some() {
        super::reflex::submits();
    }
    if let Some(number) = begins.filter(|_| !frame.is_null()) {
        // SAFETY: the engine's place for it.
        unsafe { frame.write_unaligned(number) };
    }
    if came { DONE } else { TIME_IS_UP }
}

/// None are kept.
extern "system" fn statistics(_: &Device, _frame: u64, _which: u32, count: *mut u32, _: usize) -> i32 {
    if !count.is_null() {
        // SAFETY: the engine's place for their number.
        unsafe { count.write_unaligned(0) };
    }
    DONE
}

// ---------------------------------------------------------------------------
// The screen, as the engine asks for it: the device's other side, the card, and what is plugged into it.
// ---------------------------------------------------------------------------

#[repr(C)]
struct Display(Head);

const fn display(mut f: [Method; 30]) -> Table<30> {
    f[2] = stays as Method;
    Table(f)
}

static SIDES: Table<30> = display({
    let mut f = object::<Display, 30>(none!(DISPLAY: 0 1 2));
    f[7] = its_card as Method; // 0x38
    f
});
static CARDS: Table<30> = display({
    let mut f = object::<Display, 30>(none!(DISPLAY: 0 1 2));
    f[7] = its_screen as Method; // 0x38
    f
});
static SCREENS: Table<30> = display({
    let mut f = object::<Display, 30>(none!(DISPLAY: 0 1 2));
    f[21] = pictures as Method; // 0xa8
    f
});
static SIDE: Display = Display(Head::new(&SIDES));
static CARD: Display = Display(Head::new(&CARDS));
static SCREEN: Display = Display(Head::new(&SCREENS));

fn shown(d: &'static Display, out: *mut usize) -> i32 {
    kept(&d.0);
    answer(out, std::ptr::from_ref(d) as usize)
}

extern "system" fn side(this: &Device, which: *const GUID, out: *mut usize) -> i32 {
    const DEVICE: [GUID; 12] = [
        ID3D12Device::IID,
        ID3D12Device1::IID,
        ID3D12Device2::IID,
        ID3D12Device3::IID,
        ID3D12Device4::IID,
        ID3D12Device5::IID,
        ID3D12Device6::IID,
        ID3D12Device7::IID,
        ID3D12Device8::IID,
        ID3D12Device9::IID,
        ID3D12Device10::IID,
        ID3D12Device11::IID,
    ];
    const SHOWS: [GUID; 3] = [IDXGIDevice::IID, IDXGIDevice1::IID, IDXGIDevice2::IID];
    // SAFETY: the engine's name for an interface.
    let Some(which) = (unsafe { words(which) }) else { return REFUSED };
    if DEVICE.contains(&which) {
        kept(&this.head);
        return answer(out, std::ptr::from_ref(this) as usize);
    }
    if SHOWS.contains(&which) {
        return shown(&SIDE, out);
    }
    tracing::warn!("PC renderer: the engine asks its device for {which:?}, which ours is not");
    answer(out, 0);
    NO_SUCH
}

extern "system" fn its_card(_: &Display, out: *mut usize) -> i32 {
    shown(&CARD, out)
}

extern "system" fn its_screen(_: &Display, which: u32, out: *mut usize) -> i32 {
    /// `DXGI_ERROR_NOT_FOUND`.
    const NO_MORE: i32 = 0x887A_0002_u32 as i32;
    if which != 0 {
        return NO_MORE;
    }
    shown(&SCREEN, out)
}

/// The pictures the screen can show: one, as large as a console's, 60 times a second. (The engine looks whether there is one 120 times a second and
/// would change its own settings for it. How often it really shows one is [`super::pace`]'s, how large the picture is the player's setting.)
extern "system" fn pictures(_: &Display, _format: u32, _how: u32, count: *mut u32, out: *mut [u32; 8]) -> i32 {
    /// `DXGI_ERROR_MORE_DATA`.
    const MORE: i32 = 0x887A_0003_u32 as i32;
    /// Width, height, how often (over), format, lines one after the other, and two noughts.
    const ONLY: [u32; 8] = [3840, 2160, 60, 1, 0, 1, 0, 0];
    if count.is_null() {
        return REFUSED;
    }
    // SAFETY: the engine's places: for their number, and for as many as that says.
    unsafe {
        if !out.is_null() {
            if count.read_unaligned() < 1 {
                return MORE;
            }
            out.write_unaligned(ONLY);
        }
        count.write_unaligned(1);
    }
    DONE
}
