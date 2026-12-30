//! Where the engine's processor finds the rows of a texture it wants to read ("What the processor reads" in docs/PC_RENDER.md).
//!
//! The engine makes an item for each level it reads: what it looks like, where its rows are, how far they lie apart, how many bytes they have, and
//! the layout by which to find a pixel. For a texture from a file that is where the texture itself lies. What the card draws into has nothing in the
//! processor's memory on a PC: its item gets room of its own, plain rows, which the recorder has the card fill
//! ([`super::recorder::Recorder::copy_item`]).
use super::hooks;
use crate::title::{get, put};

mod at {
    /// A description: width, height, depth, dimension, format (as a texture has it from [`TEXTURE_LOOKS`] on).
    pub const LOOKS: usize = 0x8;
    pub const WIDTH: usize = 0x8;
    pub const HEIGHT: usize = 0xA;
    pub const DEPTH: usize = 0xC;
    pub const DIMENSION: usize = 0xE;
    pub const FORMAT: usize = 0xF;
    /// Where the processor reads, and how many bytes there are.
    pub const ROWS: usize = 0x18;
    pub const BYTES: usize = 0x24;
    pub const TEXTURE: usize = 0x30;
    /// The level and the slice.
    pub const LEVEL: usize = 0x40;
    pub const USAGE: usize = 0x48;
    /// Memory of the item's own, which goes with it.
    pub const OWN: usize = 0x50;
    pub const PITCH: usize = 0x58;

    /// In a texture: how many units its memory has and how large one is, what it may be bound as, the kind of its memory, the memory, the object
    /// of the API.
    pub const UNITS: usize = 0x8;
    pub const UNIT: usize = 0xC;
    pub const BIND: usize = 0xE;
    pub const KIND: usize = 0x10;
    pub const MEMORY: usize = 0x18;
    pub const OBJECT: usize = 0x20;
    pub const TEXTURE_LOOKS: usize = 0x38;
}

/// What the engine finds a layout by.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Asked {
    looks: [u8; 14],
    memory: u8,
    none: u8,
    level: u64,
    bind: u32,
    usage: u8,
    more: [u8; 3],
}

/// In a description: the order of the pixels in memory (0: row by row), and a byte of flags with one that forbids that order.
const ORDER: usize = 8;
const FLAGS: usize = 0xC;
const NEVER_BY_ROWS: u8 = 0x10;

/// The engine's functions in use.
struct Calls {
    /// The format of what a depth format is read as.
    read_as: extern "system" fn(u32) -> u32,
    /// So many pixels in whole blocks of a format, at a level.
    whole: extern "system" fn(u32, u32, u32) -> u32,
    bits: extern "system" fn(u32) -> u32,
    layout: extern "system" fn(*const Asked) -> usize,
    /// The item holds on to a layout.
    hold: extern "system" fn(usize, usize),
    allocate: extern "system" fn(u64) -> usize,
    /// The bytes of an item's rows, without a layout.
    bytes: extern "system" fn(usize) -> u32,
    /// Whether the card draws into a texture of the API.
    drawn: fn(usize) -> bool,
}

impl Calls {
    fn of(base: usize) -> Calls {
        // SAFETY (all of it): functions of the build this is for, with what they take.
        unsafe {
            Calls {
                read_as: std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(base + 0x248_4B20),
                whole: std::mem::transmute::<usize, extern "system" fn(u32, u32, u32) -> u32>(base + 0x515_1F10),
                bits: std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(base + 0x4D9_F3C0),
                layout: std::mem::transmute::<usize, extern "system" fn(*const Asked) -> usize>(base + 0x97_9BC0),
                hold: std::mem::transmute::<usize, extern "system" fn(usize, usize)>(base + 0x19_C380),
                allocate: std::mem::transmute::<usize, extern "system" fn(u64) -> usize>(base + 0x4F9_7130),
                bytes: std::mem::transmute::<usize, extern "system" fn(usize) -> u32>(base + 0x97_9820),
                drawn: hooks::draws,
            }
        }
    }

    /// # Safety
    /// `item` is one of the engine's, with its texture, and this call's.
    unsafe fn place(&self, item: usize) {
        /// The rows of an item's own begin on this.
        const ROWS: usize = 512;
        // SAFETY (all of it): the caller's, at the places the engine has these.
        unsafe {
            let mut format = get::<u8>(item + at::FORMAT);
            // (Depth, and the engine's own number for one of these.)
            if matches!(format, 20 | 40 | 55 | 118) {
                format = (self.read_as)(u32::from(format)) as u8;
                put(item + at::FORMAT, format);
            }
            // A row of blocks is four rows of pixels.
            let four = matches!(format, 70..=84 | 94..=99 | 121..=124);
            let [width, height] = [at::WIDTH, at::HEIGHT].map(|at| (self.whole)(u32::from(get::<u16>(item + at)), u32::from(format), 0));
            let bits = (self.bits)(u32::from(format)).wrapping_mul(width);
            let pitch = (if four { bits >> 1 } else { bits >> 3 }).next_multiple_of(256).max(256);
            let depth = if get::<u8>(item + at::DIMENSION) == 3 { u32::from(get::<u16>(item + at::DEPTH)) } else { 1 };
            let bytes = depth.wrapping_mul(height).wrapping_mul(if four { pitch >> 2 } else { pitch });
            put(item + at::PITCH, pitch);
            put(item + at::OWN, 0usize);

            let texture = get::<usize>(item + at::TEXTURE);
            let object = get::<usize>(texture + at::OBJECT);
            let drawn = (self.drawn)(object);
            let mut asked = Asked {
                looks: get(if drawn { item + at::LOOKS } else { texture + at::TEXTURE_LOOKS }),
                memory: get::<u8>(texture + at::KIND) & 3,
                none: 0,
                level: if drawn { 0 } else { get(item + at::LEVEL) },
                bind: u32::from(get::<u16>(texture + at::BIND)),
                usage: get(item + at::USAGE),
                more: [0; 3],
            };
            if drawn {
                asked.looks[ORDER] = 0;
                asked.looks[FLAGS] &= !NEVER_BY_ROWS;
            }
            let layout = (self.layout)(&asked);
            (self.hold)(item, layout);

            let (rows, bytes) = if drawn {
                let size = if layout == 0 { 0 } else { method::<extern "system" fn(usize) -> u64>(layout, 7)(layout) as u32 };
                let room = size.max(bytes) as usize + ROWS;
                let own = (self.allocate)(room as u64);
                // (Black, for whoever reads before the card has written.)
                (own as *mut u8).write_bytes(0, room);
                put(item + at::OWN, own);
                (own.next_multiple_of(ROWS), size)
            } else {
                let memory = match get::<usize>(texture + at::MEMORY) {
                    0 => method::<extern "system" fn(usize) -> usize>(object, 11)(object),
                    memory => memory,
                };
                let bytes = u32::from(get::<u16>(texture + at::UNIT) & 0xFFF).wrapping_mul(get::<u32>(texture + at::UNITS));
                (memory, if bytes == 0 { (self.bytes)(item + at::LOOKS) } else { bytes })
            };
            put(item + at::ROWS, rows);
            put(item + at::BYTES, bytes);
        }
    }
}

/// Method `i` of an object.
///
/// # Safety
/// `object` has a table with that many, and `F` is what the method is.
unsafe fn method<F: Copy>(object: usize, i: usize) -> F {
    // SAFETY: the caller's.
    unsafe { get::<F>(get::<usize>(object) + 8 * i) }
}

static CALLS: std::sync::OnceLock<Calls> = std::sync::OnceLock::new();

/// In the place of the engine's function for the memory of an item.
extern "system" fn item_placed(item: usize) {
    if let Some(calls) = CALLS.get() {
        // SAFETY: the engine's call, with an item it has just made.
        unsafe { calls.place(item) };
    }
}

/// # Safety
/// `base` is where the game's program is mapped, of the build this is for, and nothing of it runs yet.
pub(crate) unsafe fn install(base: usize) -> Result<(), String> {
    const ENTRY: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];
    let _ = CALLS.set(Calls::of(base));
    // SAFETY: the engine's function, compared with how it begins; ours takes what it takes.
    unsafe { larp_loader::replace(base + 0x97_99E0, ENTRY, item_placed as *const () as usize) }.map_err(|e| format!("the memory of what the processor reads: {e}"))
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    thread_local! {
        static ASKED: RefCell<Vec<Asked>> = const { RefCell::new(Vec::new()) };
        static LAYOUT: Cell<usize> = const { Cell::new(0) };
        static ROOM: Cell<u64> = const { Cell::new(0) };
    }

    const DRAWN: usize = 0x77;
    const CALLS: Calls = Calls {
        read_as: { extern "system" fn f(format: u32) -> u32 { format + 1 } f },
        whole: { extern "system" fn f(pixels: u32, format: u32, _: u32) -> u32 { if format == 71 { pixels.next_multiple_of(4) } else { pixels } } f },
        bits: { extern "system" fn f(format: u32) -> u32 { if format == 71 { 4 } else { 32 } } f },
        layout: {
            extern "system" fn f(asked: *const Asked) -> usize {
                // SAFETY: the caller's description.
                ASKED.with_borrow_mut(|all| all.push(unsafe { *asked }));
                LAYOUT.get()
            }
            f
        },
        hold: {
            extern "system" fn f(item: usize, layout: usize) {
                // SAFETY: the test's item.
                unsafe { put(item + 0x38, layout) }
            }
            f
        },
        allocate: {
            extern "system" fn f(bytes: u64) -> usize {
                ROOM.set(bytes);
                Box::leak(vec![[7u64; 2]; bytes.div_ceil(16) as usize].into_boxed_slice()).as_ptr() as usize
            }
            f
        },
        bytes: { extern "system" fn f(_: usize) -> u32 { 99 } f },
        drawn: |object| object == DRAWN,
    };

    /// An item of `[width, height]` in a format, over a texture with an object of the API and memory of so many bytes.
    fn item(looks: [u16; 2], format: u8, object: usize, memory: usize, bytes: u32) -> (Vec<u64>, Vec<u64>) {
        let (item, texture) = (vec![0u64; 13], vec![0u64; 13]);
        let (i, t) = (item.as_ptr() as usize, texture.as_ptr() as usize);
        // SAFETY: the test's own words.
        unsafe {
            for looks_at in [i + at::LOOKS, t + at::TEXTURE_LOOKS] {
                put(looks_at, looks);
                put(looks_at + 4, 1u16);
                put(looks_at + 6, [2u8, format, 0x1B]);
                put(looks_at + FLAGS, 0x53u8);
            }
            put(i + at::TEXTURE, t);
            put(i + at::LEVEL, [3u32, 5]);
            put(i + at::USAGE, 2u8);
            put(t + at::UNITS, bytes);
            put(t + at::UNIT, 0x5001u16);
            put(t + at::BIND, 0x28u16);
            put(t + at::KIND, 0x16u8);
            put(t + at::MEMORY, memory);
            put(t + at::OBJECT, object);
        }
        (item, texture)
    }

    #[test]
    fn a_files_texture_is_read_where_it_lies() {
        LAYOUT.set(0x1234);
        let (item, _texture) = item([100, 50], 71, 0x1000, 0xABC0_0000, 8192);
        let i = item.as_ptr() as usize;
        // SAFETY: the test's item.
        unsafe {
            CALLS.place(i);
            assert_eq!((get::<usize>(i + at::ROWS), get::<u32>(i + at::BYTES), get::<usize>(i + at::OWN)), (0xABC0_0000, 8192, 0));
            assert_eq!((get::<u32>(i + at::PITCH), get::<usize>(i + 0x38)), (256, 0x1234));
        }
        let asked = ASKED.take()[0];
        assert_eq!((asked.looks[ORDER], asked.looks[FLAGS], asked.memory, asked.level, asked.bind, asked.usage), (0x1B, 0x53, 2, 5 << 32 | 3, 0x28, 2));
    }

    #[test]
    fn what_the_card_draws_into_is_read_from_rows_of_the_items_own() {
        extern "system" fn size(_: usize) -> u64 {
            700_000
        }
        let methods = [0usize, 0, 0, 0, 0, 0, 0, size as *const () as usize];
        let layout = [methods.as_ptr() as usize];
        LAYOUT.set(layout.as_ptr() as usize);
        // (A depth format is read as another; that one's rows are 300 * 4 bytes, on 256.)
        let (item, _texture) = item([300, 200], 40, DRAWN, 0, 0);
        let i = item.as_ptr() as usize;
        // SAFETY: the test's item, and the memory it got.
        unsafe {
            CALLS.place(i);
            let (own, rows) = (get::<usize>(i + at::OWN), get::<usize>(i + at::ROWS));
            assert_eq!((get::<u8>(i + at::FORMAT), get::<u32>(i + at::PITCH), get::<u32>(i + at::BYTES), ROOM.get()), (41, 1280, 700_000, 700_512));
            assert!(rows.is_multiple_of(512) && rows >= own && rows + 700_000 <= own + 700_512);
            assert!(std::slice::from_raw_parts(own as *const u8, 700_512).iter().all(|&b| b == 0));
        }
        let asked = ASKED.take()[0];
        assert_eq!((asked.looks[ORDER], asked.looks[FLAGS], asked.looks[7], asked.level), (0, 0x43, 41, 0));
        // Without a layout there is room for the rows all the same.
        LAYOUT.set(0);
        let (item, _texture) = super::tests::item([16, 16], 28, DRAWN, 0, 0);
        // SAFETY: as above.
        unsafe { CALLS.place(item.as_ptr() as usize) };
        assert_eq!(ROOM.get(), 256 * 16 + 512);
        ASKED.take();
    }

    #[test]
    fn without_memory_or_size_the_texture_is_asked() {
        extern "system" fn address(object: usize) -> usize {
            object + 1
        }
        let methods = [address as *const () as usize; 12];
        let object = [methods.as_ptr() as usize];
        let object = object.as_ptr() as usize;
        let (item, _texture) = item([8, 8], 28, object, 0, 0);
        let i = item.as_ptr() as usize;
        // SAFETY: the test's item.
        unsafe {
            CALLS.place(i);
            assert_eq!((get::<usize>(i + at::ROWS), get::<u32>(i + at::BYTES)), (object + 1, 99));
        }
        ASKED.take();
    }
}
