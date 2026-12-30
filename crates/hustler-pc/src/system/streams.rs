//! The engine's streams of reads (docs/PC_SYSTEM.md, "Files"): it puts reads into one, hands them in together, and asks now and then whether all
//! of them are done. Each was a queue of the console's storage service. The engine only ever calls a stream's functions, so what a stream is made
//! of is ours.

use std::sync::Arc;
use std::time::Duration;

use super::files::GameFile;
use super::reads::{self, Left, Packing, Read, Source, Underway};

#[repr(C)]
struct Stream {
    tag: u64,
    /// 0, 1 or 2: the higher, the more urgent.
    urgent: i32,
    /// Whether its reads are from memory (1) or from files (0).
    memory: i32,
    /// The engine's object whose functions these are: it calls them through this.
    device: usize,
    _0: [u64; 9],
    room: u32,
    /// How many reads there are in it, and one more once they are handed in.
    count: u32,
    _1: [u64; 2],
    handed_in: bool,
    lane: usize,
    new: Vec<Underway>,
    left: Arc<Left>,
}

const _: () = {
    assert!(std::mem::offset_of!(Stream, device) == 0x10 && std::mem::offset_of!(Stream, room) == 0x60);
    assert!(std::mem::offset_of!(Stream, count) == 0x64 && std::mem::offset_of!(Stream, handed_in) == 0x78);
};

/// One of a file's pieces, as the engine describes it with a word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Piece {
    /// How many bytes it has in the file, and how far behind it the next one begins.
    stored: u32,
    step: u32,
    /// How many it has unpacked.
    bytes: u32,
    packed: bool,
}

impl Piece {
    fn of(word: u64, kind: u8) -> Piece {
        let long = |shift: u32| (word >> shift) as u32 & 0xFFF_FFF0;
        let (step, unused, bytes, how) = match kind {
            2 => (long(28), word >> 58 & 0xF, (word as u32 & 0xFF_FFFF) << 4, word >> 62),
            3 => {
                let half = |shift: u32| 0x1_0000 - ((word >> shift) as u32 & 0xFFFF);
                let unused = word >> 16 & 0xF;
                (half(16) + unused as u32, unused, half(0), word >> 60)
            }
            4 => (long(24), word >> 52 & 0xF, word as u32 & 0xFFF_FFFF, word >> 56),
            _ => (0, 0, 0, 0),
        };
        Piece { stored: step.saturating_sub(unused as u32), step, bytes, packed: how & 3 == 3 }
    }
}

/// # Safety
/// `stream` is one of [`make`]'s that has not ended, and this thread's for now.
unsafe fn stream<'a>(stream: *mut Stream) -> &'a mut Stream {
    // SAFETY: by the contract.
    unsafe { &mut *stream }
}

impl Stream {
    fn add(&mut self, read: Read) {
        self.new.push(Underway::new(read, self.left.clone()));
        self.count += 1;
    }

    /// One piece: from a file, or from memory.
    fn add_piece(&mut self, from: usize, at: u64, to: usize, piece: Piece) {
        let from = if self.memory != 0 {
            Source::Memory(from + at as usize)
        } else {
            // SAFETY: the engine's object of a file, which is there for good.
            Source::File(unsafe { &*(from as *const GameFile) }.file(), at)
        };
        let (packing, bytes) = if piece.packed { (Packing::Stream, piece.bytes) } else { (Packing::None, piece.stored) };
        self.add(Read { from, stored: piece.stored, packing, to, bytes });
    }

    fn reset(&mut self) {
        self.count = 0;
    }
}

extern "system" fn make(device: usize, room: u32, _pins: u8, urgent: i32, memory: i32) -> *mut Stream {
    let lane = match urgent {
        2 => reads::URGENT,
        _ if memory == 1 => reads::URGENT,
        1 => reads::SOON,
        _ => reads::SOMETIME,
    };
    Box::into_raw(Box::new(Stream {
        tag: 0x6D73_6473,
        urgent,
        memory,
        device,
        _0: [0; 9],
        room,
        count: 0,
        _1: [0; 2],
        handed_in: false,
        lane,
        new: Vec::new(),
        left: Arc::default(),
    }))
}

extern "system" fn end(_device: usize, stream: *mut Stream) {
    if !stream.is_null() {
        // SAFETY: made by `make`, and the engine is done with it.
        let stream = unsafe { Box::from_raw(stream) };
        stream.left.wait();
    }
}

/// One piece.
extern "system" fn read(_device: usize, this: *mut Stream, from: usize, at: u64, to: usize, further: usize, word: u64, kind: u8) -> u64 {
    // SAFETY: the engine's stream.
    unsafe { stream(this) }.add_piece(from, at, to + further, Piece::of(word, kind));
    1
}

/// Bytes of a file, by their places in what is unpacked.
extern "system" fn read_file(_device: usize, this: *mut Stream, file: *const GameFile, at: u64, to: usize, further: usize, bytes: u64) -> u64 {
    // SAFETY: the engine's stream, and its object of a file.
    let (stream, file) = unsafe { (stream(this), &*file) };
    match file.reads(at, to + further, bytes) {
        Some(reads) => reads.into_iter().for_each(|read| stream.add(read)),
        None => tracing::error!("files: {}: {bytes} bytes from {at:#x} on cannot be streamed", file.file().name),
    }
    1
}

/// Room for something: where, how many bytes.
#[repr(C)]
struct Range {
    at: usize,
    bytes: u64,
}

/// A list of the engine's.
#[repr(C)]
struct Listed<T> {
    first: *const T,
    count: u32,
}

/// Pieces that lie one behind the other, into ranges, each of which has room for some of them. Those before `first` are there already.
#[allow(clippy::too_many_arguments)]
extern "system" fn read_many(
    _device: usize,
    this: *mut Stream,
    from: usize,
    at: u64,
    first: u32,
    ranges: *const Listed<Range>,
    words: *const Listed<u64>,
    kind: u8,
) -> u64 {
    // SAFETY: the engine's stream and its lists.
    let (stream, words, ranges) = unsafe {
        let (words, ranges) = (&*words, &*ranges);
        if words.count == 0 {
            return 1;
        }
        (stream(this), std::slice::from_raw_parts(words.first, words.count as usize), std::slice::from_raw_parts(ranges.first, ranges.count as usize))
    };
    let (mut at, mut range, mut within) = (at, 0, 0u64);
    for (i, &word) in words.iter().enumerate() {
        let piece = Piece::of(word, kind);
        let Some(into) = ranges.get(range) else {
            tracing::error!("files: {} pieces, and room for {i} of them", words.len());
            break;
        };
        if i >= first as usize {
            stream.add_piece(from, at, into.at + within as usize, piece);
        }
        within += u64::from(piece.bytes);
        at += u64::from(piece.step);
        if within >= into.bytes {
            within = 0;
            range += 1;
        }
    }
    1
}

/// How many reads that takes.
extern "system" fn reads_for(_device: usize, _stream: *mut Stream, file: *const GameFile, at: u64, bytes: u64) -> u64 {
    // SAFETY: the engine's object of a file.
    unsafe { &*file }.reads(at, 0, bytes).map_or(0, |reads| reads.len() as u64)
}

extern "system" fn hand_in(_device: usize, this: *mut Stream) -> u64 {
    // SAFETY: the engine's stream.
    let stream = unsafe { stream(this) };
    if stream.count != 0 {
        let new = std::mem::take(&mut stream.new);
        stream.left.add(new.len());
        if !new.is_empty() {
            reads::start(stream.lane, new);
        }
        stream.count += 1;
    }
    stream.handed_in = true;
    1
}

/// Whether everything handed in is there. (The stream can take new reads then, but it counts as handed in until somebody waits for it.)
extern "system" fn done(_device: usize, this: *mut Stream) -> u8 {
    // SAFETY: the engine's stream.
    let stream = unsafe { stream(this) };
    if !stream.handed_in || !stream.left.none() {
        return 0;
    }
    stream.reset();
    1
}

/// Until everything is there.
extern "system" fn wait(_device: usize, this: *mut Stream) -> u64 {
    // (Somebody else may be about to hand it in.)
    // SAFETY: the engine's stream, a byte of it.
    while !unsafe { (&raw const (*this).handed_in).read_volatile() } {
        std::thread::sleep(Duration::from_millis(1));
    }
    // SAFETY: as above.
    let stream = unsafe { stream(this) };
    stream.left.wait();
    stream.reset();
    stream.handed_in = false;
    1
}

/// Orders to the console for its page tables go with a stream. There are none.
extern "system" fn pages(_device: usize, _stream: *mut Stream, _order: u32, _at: usize, _bytes: usize) -> u8 {
    1
}

/// # Safety
/// `base` is where the game's program is mapped, of the build this is for, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    let replace = |what: &str, rva: usize, entry: &[u8], ours: usize| {
        // SAFETY: a function of the build's, compared with how it begins, and ours takes what it takes.
        unsafe { larp_loader::replace(base + rva, entry, ours) }.map_err(|e| format!("the streams, {what} at +{rva:x}: {e}"))
    };
    const FIVE: [u8; 5] = [0x41, 0x56, 0x56, 0x57, 0x53];
    replace("a new one", 0x28C_9460, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57], make as *const () as usize)?;
    replace("the end of one", 0x28C_9610, &[0x56, 0x48, 0x83, 0xEC, 0x20], end as *const () as usize)?;
    replace("a piece", 0x28C_9680, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], read as *const () as usize)?;
    replace("a part of a file", 0x28C_9730, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53], read_file as *const () as usize)?;
    replace("many pieces", 0x28C_97C0, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], read_many as *const () as usize)?;
    replace("how many reads", 0x51D_2460, &[0x48, 0x8B, 0x4C, 0x24, 0x28], reads_for as *const () as usize)?;
    replace("handing in", 0xE_88F0, &FIVE, hand_in as *const () as usize)?;
    replace("waiting", 0xE_8960, &FIVE, wait as *const () as usize)?;
    replace("whether it is done", 0x4F6_5820, &FIVE, done as *const () as usize)?;
    replace("pages", 0x28C_9910, &FIVE, pages as *const () as usize)
}

#[cfg(test)]
#[path = "streams_tests.rs"]
mod tests;
