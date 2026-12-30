//! What the recorder needs of the engine: where this build keeps the state of a context, and the functions of its own that stay in use.
//!
//! A **context** is what a thread of the engine records into: one for the graphics queue, one for each compute queue, the same structure.
//! A pass stores what it wants into it and raises bits of a mask; the engine's flushes turn that into commands. The flushes are ours
//! ([`super::recorder`]), so these are plain reads of what passes stored. Offsets are from the start of the context unless said otherwise.
//!
//! Read in the engine's code, function by function (`docs/PC_RENDER.md`, "The engine's state").

use crate::title::get;

/// Places in a context.
pub(crate) mod at {
    /// The compute program's record.
    pub(crate) const PROGRAM: usize = 0x10;
    /// Bits raised since the last flush.
    pub(crate) const PENDING: usize = 0x20;
    /// What is bound to each engine slot: objects with their view's record ([`super::VIEW_RECORD`], [`super::CONSTANT_RECORD`]).
    pub(crate) const SHADER: usize = 0x40;
    pub(crate) const UNORDERED: usize = 0x39c0;
    pub(crate) const CONSTANT: usize = 0x5540;
    /// How many bytes a slot has that the engine still has to bring to the card (u16 each; 0: the slot has an object).
    pub(crate) const SHADER_LAZY: usize = 0x6200;
    pub(crate) const CONSTANT_LAZY: usize = 0x70c0;
    /// The word with the context's status, the arena segment's "something was recorded" and whether passes may be called back.
    pub(crate) const STATUS: usize = 0x12198;
    pub(crate) const WORKED: usize = 0x121a4;
    /// Memory of the arena segment, the segment, and the first query of each of its kinds.
    pub(crate) const SEGMENT_ROOM: usize = 0x121b0;
    pub(crate) const SEGMENT: usize = 0x121f0;
    pub(crate) const QUERIES: usize = 0x12210;
    pub(crate) const CALLBACK: usize = 0x122c0;
    pub(crate) const CALLBACK_DATA: usize = 0x122c8;
    pub(crate) const BLEND_FACTOR: usize = 0x12310;
    /// The pair the engine looks a pipeline up by, its second half the graphics programs' layout.
    pub(crate) const PIPELINE_KEY: usize = 0x12320;
    pub(crate) const LAYOUT: usize = 0x12328;
    /// The pipeline's record where a pass names one (else it is looked up).
    pub(crate) const PIPELINE: usize = 0x12330;
    /// x, y, width, height, depth from, depth to.
    pub(crate) const VIEWPORT: usize = 0x12338;
    /// x, y, width, height (whole numbers).
    pub(crate) const SCISSOR: usize = 0x12350;
    /// 16 sample bits for each of four pixels; all ones: none.
    pub(crate) const QUAD_MASK: usize = 0x12360;
    pub(crate) const STENCIL: usize = 0x12368;
    pub(crate) const RASTER: usize = 0x1236c;
    pub(crate) const DEPTH_STATE: usize = 0x1236e;
    pub(crate) const DEPTH_BOUNDS: usize = 0x12370;
    pub(crate) const BLEND_STATE: usize = 0x12378;
    pub(crate) const PIPELINE_BITS: usize = 0x1237a;
    pub(crate) const TOPOLOGY: usize = 0x1237d;
    pub(crate) const FORMATS: usize = 0x12410;
    pub(crate) const VERTEX: usize = 0x12420;
    /// Raised bits that wait for the next draw, and for the next dispatch.
    pub(crate) const DRAW_BITS: usize = 0x12520;
    pub(crate) const DISPATCH_BITS: usize = 0x12528;
    pub(crate) const VERTEX_COUNT: usize = 0x12530;
    pub(crate) const VERTEX_PLACE: usize = 0x12538;
    pub(crate) const INDEX: usize = 0x12638;
    pub(crate) const TARGETS: usize = 0x12640;
    pub(crate) const DEPTH: usize = 0x12680;
    pub(crate) const TARGET_COUNT: usize = 0x1268c;
    pub(crate) const PIPELINE_WAIT: usize = 0x126e2;
}

/// Places in a context's block of the queue it records for ([`GRAPHICS_BLOCK`], [`COMPUTE_BLOCK`]).
pub(crate) const GRAPHICS_BLOCK: usize = 0x12780;
pub(crate) const COMPUTE_BLOCK: usize = 0x12300;
pub(crate) mod block {
    /// The object the open list is of, or the next will be, and the page of the frames' memory it is noted on (see [`super::super::tokens`]).
    pub(crate) const OBJECT: usize = 8;
    pub(crate) const NOTED: usize = 0x10;
    /// The open list, or null.
    pub(crate) const LIST: usize = 0x48;
    /// The page of the frames' memory in use.
    pub(crate) const PAGE: usize = 0x88;
    /// Barrier groups ([`super::super::layouts`]) and their number.
    pub(crate) const GROUPS: usize = 0xa0;
    pub(crate) const GROUP_COUNT: usize = 0x1b1a0;
    pub(crate) const GROUP_ROOM: usize = 0x1b1b0;
}

/// Where the objects bound to slots keep the address of their view's record.
pub(crate) const VIEW_RECORD: usize = 0x18;
pub(crate) const CONSTANT_RECORD: usize = 0x38;

/// Raised bits that concern a draw, and a dispatch.
pub(crate) const DRAW_MASK: u64 = 0x3ff_fffd_ffff;
pub(crate) const DISPATCH_MASK: u64 = 0x372_0002_f0ff;
/// The bits both share: raised for one when the other used them up.
pub(crate) const SHARED: u64 = 0x70_0000_f0ff;
/// Bits a draw needs more than its root arguments for.
#[cfg(test)]
pub(crate) const MORE_THAN_ROOTS: u64 = 0xffff_ff8f_ffff_0f00;
/// The bits of table `i`.
pub(crate) const fn table_bits(i: usize) -> u64 {
    0x1011 << i
}
/// The passes want to be called before the flush.
pub(crate) const CALL_BACK: u64 = 0x300_0000_0000;
pub(crate) const TARGETS: u64 = 0x50_0000;
pub(crate) const PIPELINE: u64 = 0x80fd_0000;
/// The console's topologies the card has no name for: a rectangle of three corners, a fan, and four corners a piece (the engine draws the
/// last two with an index buffer of its own).
pub(crate) const RECTANGLES: u8 = 0x11;
pub(crate) const FAN: u8 = 6;
pub(crate) const QUADS: u8 = 0x13;

/// The three things a context sets root arguments for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pipe {
    Graphics,
    /// Dispatches between draws, on the graphics queue.
    Compute,
    /// Dispatches of a compute queue's context.
    Async,
}

/// A table's layout: what goes to which entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TableLayout(usize);

/// One line of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) slot: usize,
    pub(crate) entry: u32,
    /// Which of the engine's null views stands in for nothing.
    pub(crate) null: usize,
}

impl Entry {
    fn of(word: u32) -> Entry {
        Entry { slot: (word & 0x7ff) as usize, entry: (word >> 11 & 0x7fe0) / 32, null: if word & 0x8000 != 0 { 4 } else { (word >> 12 & 3) as usize } }
    }
}

impl TableLayout {
    /// # Safety
    /// The layout is the engine's (these live as long as their programs).
    unsafe fn byte(self, at: usize) -> usize {
        // SAFETY: the caller's.
        usize::from(unsafe { get::<u8>(self.0 + at) })
    }
    /// The entries of a table of this layout.
    ///
    /// # Safety
    /// As [`Self::byte`], for all of these.
    pub(crate) unsafe fn size(self) -> u32 {
        // SAFETY: the caller's.
        u32::from(unsafe { get::<u16>(self.0 + 8) })
    }
    /// Its lines: shader views, unordered views, constants, in this order, and how many each has.
    ///
    /// # Safety
    /// As [`Self::byte`].
    pub(crate) unsafe fn lines(self) -> ([usize; 3], impl Iterator<Item = Entry>) {
        // SAFETY: the caller's.
        unsafe {
            let counts = [self.byte(0xb), self.byte(0xd), self.byte(0xf)];
            let base = self.0 + 0x18;
            (counts, (0..counts.iter().sum::<usize>()).map(move |i| Entry::of(get::<u32>(base + 4 * i))))
        }
    }
    pub(crate) fn address(self) -> usize {
        self.0
    }
}

/// What the programs of a pipe take, by the root parameters of the title's signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct Roots {
    /// The layout and the root parameter of each table (0: none).
    pub(crate) tables: [(usize, u8); 4],
    /// Root constants: their parameter and number.
    pub(crate) constants: (u8, u8),
    /// Root views: the first parameter and their number.
    pub(crate) shader: (u8, u8),
    pub(crate) unordered: (u8, u8),
}

impl Pipe {
    /// Where the pipe's programs say it: the record's address in the context, the tables' layouts, their parameters, the constants, the
    /// shader and the unordered root views in the record.
    const fn places(self) -> (usize, usize, usize, usize, usize, usize) {
        match self {
            Pipe::Graphics => (at::LAYOUT, 0x30, 0x50, 0x56, 0x58, 0x5a),
            Pipe::Compute | Pipe::Async => (at::PROGRAM, 0xe8, 0x108, 0x10e, 0x110, 0x112),
        }
    }
    /// The finished tables passes bring, the root constants, the root shader and unordered views' addresses, in the context.
    pub(crate) const fn values(self) -> (usize, usize, usize, usize) {
        match self {
            Pipe::Graphics => (0x32160, 0x47a48, 0xda40, 0xda80),
            Pipe::Compute => (0x32160, 0x475a0, 0xdac0, 0xdb00),
            Pipe::Async => (0x31ce0, 0x47120, 0xdac0, 0xdb00),
        }
    }
    /// What the pipe's programs take. `None`: no programs are set.
    ///
    /// # Safety
    /// `ctx` is a context of the engine, on the thread that records into it.
    pub(crate) unsafe fn roots(self, ctx: usize) -> Option<Roots> {
        let (record, layouts, slots, constants, shader, unordered) = self.places();
        // SAFETY: the caller's; the record is the engine's and lives as long as its programs.
        unsafe {
            let r = get::<usize>(ctx + record);
            if r == 0 {
                return None;
            }
            let pair = |at: usize| (get::<u8>(r + at), get::<u8>(r + at + 1));
            Some(Roots {
                tables: std::array::from_fn(|i| {
                    let slot = get::<u8>(r + slots + i);
                    (if slot == 0xff { 0 } else { get::<usize>(r + layouts + 8 * i) }, slot)
                }),
                constants: pair(constants),
                shader: pair(shader),
                unordered: pair(unordered),
            })
        }
    }
}

impl Roots {
    pub(crate) fn layout(&self, i: usize) -> Option<TableLayout> {
        (self.tables[i].0 != 0).then_some(TableLayout(self.tables[i].0))
    }
    /// Which table a root parameter is.
    #[inline]
    pub(crate) fn table_at(&self, slot: u8) -> Option<usize> {
        self.tables.iter().position(|t| t.0 != 0 && t.1 == slot)
    }
}

type OfBlock = extern "system" fn(usize);
/// Context, slot, the bytes on the processor's side and how many: the slot's object.
type Resolve = extern "system" fn(usize, usize, usize, usize) -> usize;
/// Query object's places, query, the context's lists of them: the place of the query.
type OfQuery = extern "system" fn(usize, u32, usize) -> u32;

/// The engine's functions and variables in use, by address (a test puts stand-ins here).
#[derive(Clone, Copy)]
pub(crate) struct Engine {
    pub(crate) take: OfBlock,
    pub(crate) take_async: OfBlock,
    /// Brings the bytes a slot has instead of an object to the card and makes their view: shader and constant views, for the graphics
    /// context and for the others.
    pub(crate) resolve: [Resolve; 4],
    /// Looks a graphics pipeline up by the state in the context.
    pub(crate) pipeline: extern "system" fn(*const u8, u8) -> usize,
    /// The variable with the address of the first persistent view record, and with what lies between the processor's and the card's address
    /// of one.
    pub(crate) views: usize,
    pub(crate) views_delta: usize,
    /// The engine's null records: the variables with their addresses (shader views and unordered ones by kind, constants).
    pub(crate) nulls: [usize; 3],
    /// The table of depth states (pointers), to say whether depth bounds are on.
    pub(crate) depth_states: usize,
    /// Index buffers for quads and fans.
    pub(crate) quad_indices: usize,
    pub(crate) fan_indices: usize,
    /// The table of trackers of the engine's textures (what a clear's value is read from).
    pub(crate) trackers: usize,
    /// Where a level, slice and plane of a texture that lies in memory row by row is: a copy location of the API's, for a range of the
    /// engine's.
    pub(crate) location: extern "system" fn(*mut [u64; 6], *const [u16; 3], u32, u32, u32, usize),
    /// The title address of a buffer object's bytes.
    pub(crate) address_of: extern "system" fn(usize) -> u64,
    pub(crate) query_begins: OfQuery,
    pub(crate) query_ends: OfQuery,
    /// Notes in the arena segment that a query ended.
    pub(crate) query_ended: extern "system" fn(usize, usize, u32),
    /// The same for one of time.
    pub(crate) time_ended: extern "system" fn(usize, usize, u32),
}

/// Addresses in the image.
pub(crate) mod rva {
    pub(crate) const TAKE: usize = 0x18_8430;
    pub(crate) const TAKE_ASYNC: usize = 0x247_4A90;
    /// Takes memory for a buffer: the kind of access the card and the processor have, bytes, alignment. 0: there is none.
    pub(in crate::render) const MEMORY: usize = 0x247_4690;
    /// Takes room of the frames' memory (context, bytes, alignment), for either kind of context.
    pub(crate) const ROOM: usize = 0x4D9_F3E0;
    pub(crate) const ROOM_ASYNC: usize = 0x4E3_2420;
    pub(super) const RESOLVE: [usize; 4] = [0x4D9_F1F0, 0x4D9_F500, 0x4EE_CB20, 0x4EE_CB30];
    pub(super) const PIPELINE: usize = 0xB5_A5D0;
    pub(super) const VIEWS: usize = 0x75E_7398;
    pub(super) const VIEWS_DELTA: usize = 0x75E_73B0;
    /// The pool of places for single views, its first record, and which place is free next (below a count of the changes).
    pub(in crate::render) const VIEW_POOL: usize = 0x75E_74E0;
    pub(super) const NULLS: [usize; 3] = [0x75E_7540, 0x75E_7570, 0x75E_7598];
    pub(super) const DEPTH_STATES: usize = 0x75A_58D0;
    pub(super) const QUAD_INDICES: usize = 0x75E_77C8;
    pub(super) const FAN_INDICES: usize = 0x75E_77D0;
    pub(super) const TRACKERS: usize = 0xA94_3AC0;
    pub(super) const LOCATION: usize = 0x555_E9E0;
    pub(super) const ADDRESS_OF: usize = 0x4EC_C8F0;
    /// The block of the frames' data: where the processor finds its three parts (the arena's pages, frame heaps it only writes, frame heaps it
    /// reads too; +0x75df138 is the card's address of the first and stays), and their lengths. The engine counts places in all of it from the
    /// first one on, and copies the other two for its heaps later, at the end of +0x19f4df0.
    pub(super) const FRAMES: usize = 0x75D_F140;
    pub(super) const FRAMES_BYTES: usize = 0x75D_F168;
    /// How large the engine is to make the second and the third of them, which it reads as it lays the block out.
    pub(super) const FRAMES_WANTED: usize = 0xA94_3918;
    /// The frame heaps in the second and third part, six words (the first is none): bytes left << 32 | bytes in use.
    pub(in crate::render) const FRAME_HEAPS: usize = 0x77A_E340;
    /// The bytes of each.
    pub(in crate::render) const FRAME_HEAPS_BYTES: usize = 0x77A_E260;
    /// Where they begin, one address each.
    pub(in crate::render) const FRAME_HEAPS_AT: usize = 0x77A_E310;
    /// The pools of lasting data (of what is placed in the world, people and their hair): their address and bytes.
    pub(in crate::render) const LASTING: usize = 0x77A_E390;
    /// The pool of materials' constants: its address, its bytes, the place of the engine's search, the map (+0x18; a set bit is 16 free bytes),
    /// and the map's length in words and in bits.
    pub(in crate::render) const MATERIALS: usize = 0x760_E158;
    /// The allocators for command lists: their number, and for the graphics queue's and the compute queue's the first one's address and which
    /// is free next.
    pub(in crate::render) const OBJECTS_NUMBER: usize = 0x75D_F1C8;
    pub(in crate::render) const OBJECTS: [usize; 2] = [0x75D_F220, 0x75D_F240];
    pub(super) const QUERY_BEGINS: usize = 0x4F5_50C0;
    pub(super) const QUERY_ENDS: usize = 0x55A_CD50;
    pub(super) const QUERY_ENDED: usize = 0x4F3_DB50;
    pub(super) const TIME_ENDED: usize = 0x1F7_7E50;
    /// The address of the word the graphics queue waits for at the beginning of a frame, and the count the processor writes into it.
    pub(in crate::render) const COUNTED: usize = 0x75E_75D0;
    pub(in crate::render) const COUNT: usize = 0x689_1A00;
}

/// Has the engine make the part of the frames' data that the processor only writes larger by `more` bytes than it was to be.
///
/// # Safety
/// The image is the build [`crate::title::BUILD`], mapped at `base` for good, and the block is not laid out yet.
pub(crate) unsafe fn more_frames(base: usize, more: u64) -> Result<(), String> {
    let wanted = (base + rva::FRAMES_WANTED) as *mut u64;
    // SAFETY: the caller's: a variable of the engine's settings, which only this thread uses while it sets things up.
    unsafe {
        let was = wanted.read();
        if was == 0 || was >> 30 != 0 || was % 1024 != 0 {
            return Err(format!("{was:#x} is no size for the frames' data"));
        }
        wanted.write(was + more);
    }
    Ok(())
}

/// The places in the engine's code that led to the function we stand in for, the nearest first. For checks: it walks the stack.
pub(in crate::render) fn callers(base: usize) -> Vec<usize> {
    /// The engine's code ends before this.
    const CODE: usize = 0x5F4_1000;
    let mut frames = [std::ptr::null_mut(); 32];
    // SAFETY: walks this thread's own stack into the array it is given.
    let n = unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
    frames[..usize::from(n)].iter().map(|f| (*f as usize).wrapping_sub(base)).filter(|at| *at < CODE).collect()
}

/// The nearest of [`callers`] (0: none is found).
pub(in crate::render) fn called_from(base: usize) -> usize {
    callers(base).first().copied().unwrap_or(0)
}

/// Has the processor write the whole block of the frames' data elsewhere. `pages`: the address of the arena in it as the engine knows it. `to`
/// takes the block's address, its length, the arena's and how much lies before what the processor reads too, and says where. Returns the new place of the arena, and the block's length.
///
/// # Safety
/// The image is the build [`crate::title::BUILD`], mapped at `base` for good, and nothing has been put into the block yet.
pub(crate) unsafe fn move_frames(base: usize, pages: usize, to: impl FnOnce(u64, u64, u64, u64) -> Result<usize, String>) -> Result<(usize, u64), String> {
    let (at, bytes) = ((base + rva::FRAMES) as *mut [usize; 3], (base + rva::FRAMES_BYTES) as *const [usize; 3]);
    // SAFETY: the caller's: the engine's own variables, which only this thread uses while it sets them up.
    unsafe {
        let ([a, b, c], [first, second, third]) = (at.read(), bytes.read());
        if a != pages || b != a + first || c != b + second || first == 0 {
            return Err(format!("the frames' data lies in pieces: {a:#x}+{first:#x}, {b:#x}+{second:#x}, {c:#x}+{third:#x}, and {pages:#x} was named"));
        }
        let len = (first + second + third) as u64;
        let new = to(a as u64, len, first as u64, (first + second) as u64)?;
        at.write([new, new + first, new + first + second]);
        Ok((new, len))
    }
}

impl Engine {
    /// The engine's own, in the image at `base`.
    ///
    /// # Safety
    /// The image is the build [`crate::title::BUILD`], mapped at `base` for good.
    pub(crate) unsafe fn at(base: usize) -> Engine {
        // SAFETY: functions of that image with these signatures, as read in it.
        unsafe {
            let block = |rva: usize| std::mem::transmute::<usize, OfBlock>(base + rva);
            Engine {
                take: block(rva::TAKE),
                take_async: block(rva::TAKE_ASYNC),
                resolve: rva::RESOLVE.map(|r| std::mem::transmute::<usize, Resolve>(base + r)),
                pipeline: std::mem::transmute::<usize, extern "system" fn(*const u8, u8) -> usize>(base + rva::PIPELINE),
                views: base + rva::VIEWS,
                views_delta: base + rva::VIEWS_DELTA,
                nulls: rva::NULLS.map(|r| base + r),
                depth_states: base + rva::DEPTH_STATES,
                quad_indices: base + rva::QUAD_INDICES,
                fan_indices: base + rva::FAN_INDICES,
                trackers: base + rva::TRACKERS,
                location: std::mem::transmute::<usize, extern "system" fn(*mut [u64; 6], *const [u16; 3], u32, u32, u32, usize)>(base + rva::LOCATION),
                address_of: std::mem::transmute::<usize, extern "system" fn(usize) -> u64>(base + rva::ADDRESS_OF),
                query_begins: std::mem::transmute::<usize, OfQuery>(base + rva::QUERY_BEGINS),
                query_ends: std::mem::transmute::<usize, OfQuery>(base + rva::QUERY_ENDS),
                query_ended: std::mem::transmute::<usize, extern "system" fn(usize, usize, u32)>(base + rva::QUERY_ENDED),
                time_ended: std::mem::transmute::<usize, extern "system" fn(usize, usize, u32)>(base + rva::TIME_ENDED),
            }
        }
    }

    /// The record that stands for an entry with nothing bound: `kind` 0 shader views, 1 unordered ones, 2 constants.
    ///
    /// # Safety
    /// The engine has made its null views (it does before it records anything).
    pub(crate) unsafe fn null(&self, kind: usize, which: usize) -> u64 {
        // SAFETY: the caller's.
        unsafe { get::<u64>(self.nulls[kind] + if kind == 2 { 0 } else { 8 * which }) }
    }

    /// Whether a record is a copy of the one that stands for no constants.
    ///
    /// # Safety
    /// As [`Self::null`]; `record` is one of the engine's records.
    pub(crate) unsafe fn no_constants(&self, record: usize) -> bool {
        // SAFETY: the caller's.
        unsafe {
            let null = self.null(2, 0) as usize;
            null != 0 && record != 0 && get::<[u32; 3]>(null) == get::<[u32; 3]>(record)
        }
    }

    /// The record of what a table's line wants, the engine's view made if it was not.
    ///
    /// # Safety
    /// `ctx` is a context of the engine, on the thread that records into it.
    #[inline]
    pub(crate) unsafe fn record(&self, ctx: usize, pipe: Pipe, kind: usize, line: Entry) -> u64 {
        let (objects, lazy, record) = match kind {
            0 => (at::SHADER, Some((at::SHADER_LAZY, 0)), VIEW_RECORD),
            1 => (at::UNORDERED, None, VIEW_RECORD),
            _ => (at::CONSTANT, Some((at::CONSTANT_LAZY, 1)), CONSTANT_RECORD),
        };
        // SAFETY: the caller's: slots of the context, objects the engine bound there.
        unsafe {
            let place = ctx + objects + 8 * line.slot;
            let mut object = get::<usize>(place);
            // (Bytes that nobody has brought to the card yet: this many of them.)
            if let Some((sizes, which)) = lazy
                && let bytes @ 1.. = get::<u16>(ctx + sizes + 2 * line.slot)
            {
                ((ctx + sizes + 2 * line.slot) as *mut u16).write(0);
                let which = which + if pipe == Pipe::Async { 2 } else { 0 };
                object = self.resolve[which](ctx, line.slot, object, bytes.into());
                (place as *mut usize).write(object);
            }
            if object == 0 { self.null(kind, line.null) } else { get::<u64>(object + record) }
        }
    }

    /// The pipeline's record the context's state names (`bits`: what was raised). 0: none.
    ///
    /// # Safety
    /// As [`Self::record`].
    pub(crate) unsafe fn graphics_pipeline(&self, ctx: usize, bits: u64, last: usize) -> usize {
        // SAFETY: the caller's; the key is what the engine's own flush makes of the same places.
        unsafe {
            let named = get::<usize>(ctx + at::PIPELINE);
            if named != 0 {
                return named;
            }
            if bits & PIPELINE == 0 && last != 0 {
                return last;
            }
            let mut key = [0u8; 32];
            let mut put = |at: usize, bytes: &[u8]| key[at..at + bytes.len()].copy_from_slice(bytes);
            put(0, &get::<u64>(ctx + at::PIPELINE_KEY + 8).to_le_bytes());
            put(8, &get::<u64>(ctx + at::PIPELINE_KEY).to_le_bytes());
            put(16, &get::<u16>(ctx + at::BLEND_STATE).to_le_bytes());
            put(18, &get::<u16>(ctx + at::DEPTH_STATE).to_le_bytes());
            put(20, &[get::<u8>(ctx + at::RASTER), get::<u8>(ctx + at::PIPELINE_BITS) & 0x7f]);
            let topology = match get::<u8>(ctx + at::TOPOLOGY) {
                1 => 1,
                2 | 3 => 2,
                RECTANGLES => 0x11,
                t if t >= 0x20 => 0x20,
                _ => 4,
            };
            put(22, &[topology]);
            put(23, &get::<u64>(ctx + at::FORMATS).to_le_bytes());
            put(31, &[get::<u8>(ctx + at::FORMATS + 8)]);
            #[repr(align(16))]
            struct Key([u8; 32]);
            let key = Key(key);
            (self.pipeline)(key.0.as_ptr(), get::<u8>(ctx + at::PIPELINE_WAIT))
        }
    }

    /// Whether the depth state set in the context tests against depth bounds, and the bounds a draw gets.
    ///
    /// # Safety
    /// As [`Self::record`].
    pub(crate) unsafe fn depth_bounds(&self, ctx: usize) -> [f32; 2] {
        // SAFETY: the caller's; the table holds a state for every number the engine hands out.
        unsafe {
            let state = get::<usize>(self.depth_states + 8 * usize::from(get::<u16>(ctx + at::DEPTH_STATE)));
            if state != 0 && get::<u32>(state + 0x44) != 0 { get::<[f32; 2]>(ctx + at::DEPTH_BOUNDS) } else { [0.0, 1.0] }
        }
    }
}

/// The quad mask of a draw as the programs want it (a bit for each of four pixels), or `None` where every pixel is drawn. `samples`, `mask`:
/// the pipeline's.
pub(crate) fn quad_pixels(quad: u64, samples: u32, mask: u32) -> Option<u32> {
    if quad == u64::MAX {
        return None;
    }
    let all = if samples >= 16 { 0xffff } else { (1u32 << samples.max(1)) - 1 };
    let fields = [0, 1, 2, 3].map(|i| (quad >> (16 * i)) as u32 & all);
    if fields.iter().all(|&f| f == mask & all) {
        return None;
    }
    Some(fields.iter().enumerate().fold(0, |b, (i, &f)| b | u32::from(f != 0) << i))
}

/// The scissor rectangle of a draw: the pass's, no larger than the viewport (left, top, right, bottom).
pub(crate) fn scissor(pass: [i32; 4], viewport: [f32; 4]) -> [i32; 4] {
    let [x, y, w, h] = viewport;
    let (low, high) = ([x as i32, y as i32], [(w + x) as i32, (h + y) as i32]);
    let corner = |p: [i32; 2]| [0, 1].map(|i| if low[i] > p[i] { low[i] } else { p[i].min(high[i]) });
    let (a, b) = (corner([pass[0], pass[1]]), corner([pass[2].wrapping_add(pass[0]), pass[3].wrapping_add(pass[1])]));
    [a[0], a[1], b[0], b[1]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_frames_block_moves_as_one_piece() {
        // The variables as they lie in the image: three places, two others, three lengths.
        let was = [0x8010_0000usize, 0x8030_0000, 0x8070_0000, 7, 8, 0x20_0000, 0x40_0000, 0x10_0000];
        let mut v = was;
        let base = (v.as_mut_ptr() as usize).wrapping_sub(rva::FRAMES);
        // SAFETY: `base` is such that the engine's variables are `v`.
        let moved = unsafe {
            move_frames(base, was[0], |address, len, pages, read| {
                if [address, len, pages, read] == [0x8010_0000, 0x70_0000, 0x20_0000, 0x60_0000] { Ok(1 << 40) } else { Err("other bytes".into()) }
            })
        };
        assert_eq!(moved, Ok((1 << 40, 0x70_0000)));
        assert_eq!(v, [1 << 40, (1 << 40) + 0x20_0000, (1 << 40) + 0x60_0000, 7, 8, 0x20_0000, 0x40_0000, 0x10_0000]);
        // Another block than the one that was named, no memory, or a gap in it: everything stays.
        for (begin, pages) in [(was, was[0] + 1), (was, was[0]), ([was[0], was[1] + 0x1_0000, was[2], 7, 8, was[5], was[6], was[7]], was[0])] {
            v = begin;
            // SAFETY: as above.
            assert!(unsafe { move_frames(base, pages, |_, _, _, _| Err("no memory".into())) }.is_err());
            assert_eq!(v, begin);
        }
    }

    #[test]
    fn the_frames_data_is_made_larger_only_where_a_size_stands() {
        for (was, now) in [(47u64 << 20, Some(93 << 20)), (0, None), (1 << 30, None), ((47 << 20) + 1, None)] {
            let mut v = [was, 100 << 20];
            let base = (v.as_mut_ptr() as usize).wrapping_sub(rva::FRAMES_WANTED);
            // SAFETY: `base` is such that the engine's variable is the test's.
            assert_eq!(unsafe { more_frames(base, 46 << 20) }.is_ok(), now.is_some());
            assert_eq!(v, [now.unwrap_or(was), 100 << 20]);
        }
    }

    #[test]
    fn a_line_of_a_layout_names_its_slot_and_entry() {
        // Slot 0x123, entry 5 (byte 160 in units of the shift), the second null kind.
        let e = Entry::of(0x123 | 0x1000 | (5 * 32) << 11);
        assert_eq!((e.slot, e.entry), (0x123, 5));
        assert_eq!(Entry::of(0x8000 | 7).null, 4);
        assert_eq!(Entry::of(0x3000).null, 3);
    }

    #[test]
    fn the_quad_mask_is_a_bit_a_pixel_and_none_where_all_are_drawn() {
        assert_eq!(quad_pixels(u64::MAX, 1, 1), None);
        assert_eq!(quad_pixels(0x0001_0001_0001_0001, 1, u32::MAX), None);
        assert_eq!(quad_pixels(0x0000_0001_0001_0000, 1, u32::MAX), Some(0b0110));
        assert_eq!(quad_pixels(0, 1, u32::MAX), Some(0));
        assert_eq!(quad_pixels(0x000f_000f_0003_000f, 4, 0xf), Some(0b1111));
    }

    #[test]
    fn the_scissor_stays_in_the_viewport() {
        assert_eq!(scissor([0, 0, 4000, 4000], [0.0, 0.0, 2560.0, 1440.0]), [0, 0, 2560, 1440]);
        assert_eq!(scissor([10, 20, 100, 50], [0.0, 0.0, 2560.0, 1440.0]), [10, 20, 110, 70]);
        assert_eq!(scissor([-5, 0, 100, 50], [0.0, 0.0, 64.0, 64.0]), [0, 0, 64, 50]);
        assert_eq!(scissor([0, 0, 10, 10], [100.0, 100.0, 64.0, 64.0]), [100, 100, 100, 100]);
    }

    #[test]
    fn the_bits_are_the_engines() {
        assert_eq!((0..4).map(table_bits).fold(0, |a, b| a | b), 0xf0ff);
        // Root arguments alone: the tables, the root views and constants, and nothing else a draw is asked for.
        assert_eq!(DRAW_MASK & !MORE_THAN_ROOTS, SHARED);
    }
}
