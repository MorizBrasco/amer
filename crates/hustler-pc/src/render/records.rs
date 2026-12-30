//! The 32 bytes the engine keeps for a view, as ours are written (`docs/PC_RENDER.md`, "Records").
//!
//! The engine has its device write a view into 32 bytes and does not look into them: it copies them into its tables and binds them to its
//! contexts. On the console they are the card's own descriptor. Ours say all that the device was told, so whoever holds a record reads it
//! without asking anybody. A record says as well at which persistent place it was first written: a copy of it with the same bytes is the
//! same view, and needs none of its own.
//!
//! | word | constants | buffers | textures |
//! |---|---|---|---|
//! | 0 | [`TAG`] | | |
//! | 1 | kind, whether it has a description, the dimension, raw or not, the persistent place | | |
//! | 2, 3 | the address | the object's address (48 bits) and turn, or the memory's address | the same or the loader's name for it, and the number of the memory's description |
//! | 4 | the size | format, the first element's upper 8 bits, the stride | format, the order of the channels |
//! | 5, 6 | | the first element's lower 32 bits, the number of elements | levels and slices, 13 bits each |
//! | 7 | | the order of the channels | the least level |

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::{OnceLock, RwLock};

use super::fast::Sum;
use super::resources::Name;

/// The first word of ours.
pub(crate) const TAG: u32 = u32::from_le_bytes(*b"vwPC");
/// A record that was written to no persistent place.
pub(crate) const NOWHERE: u32 = (1 << 20) - 1;

const CONSTANTS: u32 = 1;
const SHADER: u32 = 2;
const UNORDERED: u32 = 3;
const PLACED_SHADER: u32 = 4;
const PLACED_UNORDERED: u32 = 5;
const DESCRIBED: u32 = 1 << 3;
const RAW: u32 = 1 << 8;

/// View dimensions, the same number for shader and unordered views where both have it.
const BUFFER: u32 = 1;
const STRUCTURE: u32 = 11;

pub(crate) type Words = [u32; 8];

/// What a record says. `desc`: the view's description, in D3D12's words (`None`: all of the object as it is).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Says {
    Constant { address: u64, size: u32 },
    /// Of the engine's object `resource` ([`super::resources`]).
    Shader { resource: Name, desc: Option<[u32; 10]> },
    Unordered { resource: Name, desc: Option<[u32; 10]> },
    /// Of memory without an object: `resource` describes what lies there; its address is in words 10 and 11 of `desc`.
    Placed { unordered: bool, resource: [u32; 14], desc: [u32; 16] },
}

impl Says {
    /// The address of the structure for rays that the view shows, if it shows one.
    pub(crate) fn structure(&self) -> Option<u64> {
        let words = match self {
            Says::Shader { desc: Some(d), .. } => &d[..],
            Says::Placed { unordered: false, desc, .. } => &desc[..],
            _ => return None,
        };
        (words[1] == STRUCTURE).then(|| u64::from(words[4]) | u64::from(words[5]) << 32)
    }
}

/// Descriptions that a record has no room for, by the numbers records name them with.
pub(crate) struct Numbers<K> {
    numbers: RwLock<HashMap<K, u16>>,
    list: Box<[OnceLock<K>]>,
}

/// Those of textures the title placed in memory.
pub(crate) type Shapes = Numbers<[u32; 14]>;
/// Room for as many of them as differ. (A game has some thousands: a size, a format, a number of levels.)
pub(crate) const SHAPES: usize = 1 << 14;

impl<K: Copy + Eq + Hash> Numbers<K> {
    pub(crate) fn new(room: usize) -> Numbers<K> {
        Numbers { numbers: RwLock::default(), list: (0..room.min(1 << 16)).map(|_| OnceLock::new()).collect() }
    }

    /// `None`: there is no room for another.
    pub(crate) fn number(&self, of: &K) -> Option<u16> {
        if let Some(&n) = self.numbers.read().unwrap_or_else(|e| e.into_inner()).get(of) {
            return Some(n);
        }
        let mut numbers = self.numbers.write().unwrap_or_else(|e| e.into_inner());
        if let Some(&n) = numbers.get(of) {
            return Some(n);
        }
        let n = numbers.len();
        // (The number is given out once the description is there.)
        self.list.get(n)?.get_or_init(|| *of);
        numbers.insert(*of, n as u16);
        Some(n as u16)
    }

    pub(crate) fn at(&self, number: usize) -> Option<&K> {
        self.list.get(number)?.get()
    }

    pub(crate) fn len(&self) -> usize {
        self.numbers.read().unwrap_or_else(|e| e.into_inner()).len()
    }
}

/// The words of a texture view's description that name levels, slices and a plane, and the one with the least level (a float).
fn parts(unordered: bool, dimension: u32) -> Option<(Range<usize>, Option<usize>)> {
    Some(match (unordered, dimension) {
        (false, 2 | 8 | 9) => (4..6, Some(6)),
        (false, 3 | 10) => (4..8, Some(8)),
        (false, 4) => (4..7, Some(7)),
        (false, 5) => (4..9, Some(9)),
        (false, 6) => (4..4, None),
        (false, 7) => (4..6, None),
        (true, 2) => (2..3, None),
        (true, 3 | 8) => (2..5, None),
        (true, 4) => (2..4, None),
        (true, 5) => (2..6, None),
        _ => return None,
    })
}

/// Bits of part `i` in the two words for them.
fn bits(i: usize) -> u32 {
    if i < 4 { 13 } else { 12 }
}

/// `value` in `bits` bits, all of them set for "all there are". `None`: it does not fit.
fn narrow(value: u32, bits: u32) -> Option<u64> {
    let all = (1u64 << bits) - 1;
    match value {
        u32::MAX => Some(all),
        v if u64::from(v) < all => Some(v.into()),
        _ => None,
    }
}

/// Words 4 to 7 of a view of memory or of an object, and what its first word has to say about them. `None`: there is no room for it.
fn describe(unordered: bool, d: &[u32; 10]) -> Option<([u32; 4], u32)> {
    let (format, dimension) = (d[0], d[1]);
    let order = if unordered { 0 } else { d[2] };
    if format >> 8 != 0 || dimension >> 4 != 0 || order >> 13 != 0 {
        return None;
    }
    let head = DESCRIBED | dimension << 4;
    if dimension == BUFFER {
        let at = if unordered { 2 } else { 4 };
        let [low, high, count, stride] = [d[at], d[at + 1], d[at + 2], d[at + 3]];
        if high >> 8 != 0 || stride >> 16 != 0 || d[8] > 1 {
            return None;
        }
        return Some(([format | high << 8 | stride << 16, low, count, order], head | if d[8] != 0 { RAW } else { 0 }));
    }
    if dimension == STRUCTURE && !unordered {
        return Some(([format | order << 8, d[4], d[5], 0], head));
    }
    let (range, least) = parts(unordered, dimension)?;
    let mut packed = 0u64;
    for (i, &value) in d[range].iter().enumerate() {
        packed |= narrow(value, bits(i))? << (13 * i);
    }
    Some(([format | order << 8, packed as u32, (packed >> 32) as u32, least.map_or(0, |at| d[at])], head))
}

/// The description those words were made of (its words of padding are noughts).
fn described(unordered: bool, w: &Words) -> [u32; 10] {
    let (format, dimension) = (w[4] & 0xff, w[1] >> 4 & 15);
    let mut d = [0; 10];
    (d[0], d[1]) = (format, dimension);
    if dimension == BUFFER {
        let at = if unordered { 2 } else { 4 };
        (d[at], d[at + 1], d[at + 2], d[at + 3]) = (w[5], w[4] >> 8 & 0xff, w[6], w[4] >> 16);
        d[8] = u32::from(w[1] & RAW != 0);
        if !unordered {
            d[2] = w[7];
        }
        return d;
    }
    if !unordered {
        d[2] = w[4] >> 8 & 0x1fff;
    }
    if dimension == STRUCTURE {
        (d[4], d[5]) = (w[5], w[6]);
        return d;
    }
    let packed = u64::from(w[5]) | u64::from(w[6]) << 32;
    let (range, least) = parts(unordered, dimension).unwrap_or((0..0, None));
    for (i, value) in d[range].iter_mut().enumerate() {
        let all = (1u64 << bits(i)) - 1;
        let v = packed >> (13 * i) & all;
        *value = if v == all { u32::MAX } else { v as u32 };
    }
    if let Some(at) = least {
        d[at] = w[7];
    }
    d
}

/// Where a placed texture lies, in 48 bits: the title's addresses have 47, and the names the loader gives textures whose levels it moves (a
/// bit of its own above 40 others) get the one between.
const NAME: u64 = 1 << 62;
const NAMED: u64 = 1 << 47;

fn fold(at: u64) -> Option<u64> {
    if at < NAMED {
        return Some(at);
    }
    (at & NAME != 0 && at & !NAME < NAMED).then_some(at & !NAME | NAMED)
}

fn unfold(at: u64) -> u64 {
    if at & NAMED != 0 { at & !NAMED | NAME } else { at }
}

fn head(kind: u32, origin: u32) -> u32 {
    kind | origin.min(NOWHERE) << 12
}

/// The record of constants.
pub(crate) fn constants(address: u64, size: u32, origin: u32) -> Words {
    [TAG, head(CONSTANTS, origin), address as u32, (address >> 32) as u32, size, 0, 0, 0]
}

/// The record of a view of a resource object. `None`: a record has no room for what it says.
pub(crate) fn of_object(unordered: bool, resource: Name, desc: Option<&[u32; 10]>, origin: u32) -> Option<Words> {
    let ([a, b, c, d], says) = match desc {
        Some(desc) => describe(unordered, desc)?,
        None => ([0; 4], 0),
    };
    let at = resource.object as u64;
    let kind = if unordered { UNORDERED } else { SHADER };
    (at >> 48 == 0).then_some([TAG, head(kind, origin) | says, at as u32, (at >> 32) as u32 | u32::from(resource.turn) << 16, a, b, c, d])
}

/// The record of a view of memory the title placed something in itself: `resource` describes that, `desc` the view, with the address behind it.
pub(crate) fn placed(shapes: &Shapes, unordered: bool, resource: &[u32; 14], desc: &[u32; 16], origin: u32) -> Option<Words> {
    let ([a, b, c, d], says) = describe(unordered, desc[..10].try_into().expect("ten"))?;
    let at = fold(u64::from(desc[10]) | u64::from(desc[11]) << 32)?;
    // (What is in the gaps of the description says nothing.)
    let mut resource = *resource;
    (resource[1], resource[13]) = (0, 0);
    // (Of a buffer nothing but that it is one: the view says which bytes.)
    let shape = if resource[0] == BUFFER { 0 } else { shapes.number(&resource)? };
    let is_buffer = desc[1] == BUFFER;
    ((resource[0] == BUFFER) == is_buffer).then_some([
        TAG,
        head(if unordered { PLACED_UNORDERED } else { PLACED_SHADER }, origin) | says,
        at as u32,
        (at >> 32) as u32 | u32::from(shape) << 16,
        a,
        b,
        c,
        d,
    ])
}

/// A number for all a record says: records with the same one are the same. (It is never 0.)
#[inline]
pub(crate) fn sum(w: &Words) -> u64 {
    let mut sum = Sum::default();
    w.as_chunks::<2>().0.iter().for_each(|&[a, b]| sum.write_u64(u64::from(a) | u64::from(b) << 32));
    sum.finish().max(1)
}

/// The persistent place `w` was written to first.
#[inline]
pub(crate) fn origin(w: &Words) -> Option<u32> {
    let at = w[1] >> 12;
    (w[0] == TAG && at != NOWHERE).then_some(at)
}

/// The address and size of `w`'s constants, if it is of constants.
#[inline]
pub(crate) fn constants_of(w: &Words) -> Option<(u64, u32)> {
    (w[0] == TAG && w[1] & 7 == CONSTANTS).then(|| (u64::from(w[2]) | u64::from(w[3]) << 32, w[4]))
}

/// The address of the structure for rays that `w` shows, if it shows one.
#[inline]
pub(crate) fn structure_of(w: &Words) -> Option<u64> {
    let shows = w[0] == TAG && w[1] & DESCRIBED != 0 && matches!(w[1] & 7, SHADER | PLACED_SHADER) && w[1] >> 4 & 15 == STRUCTURE;
    shows.then(|| u64::from(w[5]) | u64::from(w[6]) << 32)
}

fn named(at: u64, w: &Words) -> Name {
    Name { object: at as usize, turn: (w[3] >> 16) as u16 }
}

/// What one of our records says.
pub(crate) fn read(shapes: &Shapes, w: &Words) -> Option<Says> {
    if w[0] != TAG {
        return None;
    }
    let at = u64::from(w[2]) | u64::from(w[3] & 0xffff) << 32;
    let has = w[1] & DESCRIBED != 0;
    Some(match w[1] & 7 {
        CONSTANTS => {
            let (address, size) = constants_of(w)?;
            Says::Constant { address, size }
        }
        SHADER => Says::Shader { resource: named(at, w), desc: has.then(|| described(false, w)) },
        UNORDERED => Says::Unordered { resource: named(at, w), desc: has.then(|| described(true, w)) },
        kind @ (PLACED_SHADER | PLACED_UNORDERED) => {
            let unordered = kind == PLACED_UNORDERED;
            let view = described(unordered, w);
            let resource = if view[1] == BUFFER {
                let mut r = [0; 14];
                r[0] = BUFFER;
                r
            } else {
                *shapes.at((w[3] >> 16) as usize)?
            };
            let mut desc = [0; 16];
            desc[..10].copy_from_slice(&view);
            let at = unfold(at);
            (desc[10], desc[11]) = (at as u32, (at >> 32) as u32);
            Says::Placed { unordered, resource, desc }
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDER: u32 = 0x1688;
    const LEAST: u32 = 0x3fa0_0000;

    /// A description of each dimension with a number of its own in every word that says something.
    fn descriptions() -> Vec<(bool, [u32; 10])> {
        vec![
            (false, [39, 1, ORDER, 0, 0xffff_fff0, 0x7f, 0xffff_fffe, 0, 1, 0]),
            (false, [0, 1, ORDER, 0, 3, 0, 10, 2048, 0, 0]),
            (false, [28, 2, 0x1053, 0, 1, u32::MAX, LEAST, 0, 0, 0]),
            (false, [28, 3, ORDER, 0, 1, 2, 3, 4095, LEAST, 0]),
            (false, [255, 4, 0x1fff, 0, 14, 15, 1, LEAST, 0, 0]),
            (false, [71, 5, ORDER, 0, 0, u32::MAX, 2047, u32::MAX, 1, LEAST]),
            (false, [10, 6, ORDER, 0, 0, 0, 0, 0, 0, 0]),
            (false, [10, 7, ORDER, 0, 5, 6, 0, 0, 0, 0]),
            (false, [10, 8, ORDER, 0, 3, 4, LEAST, 0, 0, 0]),
            (false, [10, 9, ORDER, 0, 3, 4, LEAST, 0, 0, 0]),
            (false, [10, 10, ORDER, 0, 3, 4, 12, 8190, LEAST, 0]),
            (false, [0, 11, ORDER, 0, 0x1234_5600, 0x7f, 0, 0, 0, 0]),
            (true, [39, 1, 1, 0, 100, 0, 0, 0, 1, 0]),
            (true, [0, 1, 0xffff_ffff, 0xff, 7, 65535, 0, 0, 0, 0]),
            (true, [42, 2, 3, 0, 0, 0, 0, 0, 0, 0]),
            (true, [42, 3, 3, 4, 5, 0, 0, 0, 0, 0]),
            (true, [42, 4, 3, 1, 0, 0, 0, 0, 0, 0]),
            (true, [42, 5, 3, 4, u32::MAX, 1, 0, 0, 0, 0]),
            (true, [42, 8, 3, 4, u32::MAX, 0, 0, 0, 0, 0]),
        ]
    }

    #[test]
    fn a_record_says_all_that_was_said_of_the_view() {
        let shapes = Shapes::new(SHAPES);
        let object = Name { object: 0xfffe_1234_5678, turn: 0xfedc };
        for (unordered, d) in descriptions() {
            for (desc, origin) in [(Some(&d), 606_781), (None, NOWHERE)] {
                let w = of_object(unordered, object, desc, origin).unwrap_or_else(|| panic!("no room for {d:?}"));
                let says = read(&shapes, &w);
                let desc = desc.copied();
                let expected =
                    if unordered { Says::Unordered { resource: object, desc } } else { Says::Shader { resource: object, desc } };
                assert_eq!(says, Some(expected));
                assert_eq!(super::origin(&w), (origin != NOWHERE).then_some(origin));
                assert_eq!(constants_of(&w), None);
            }
            // The same of memory: a texture's description comes back whole.
            let resource: [u32; 14] =
                if d[1] == 1 { [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] } else { [3, 0, 0, 0, 640 + d[1], 0, 480, 6 | 11 << 16, 71, 1, 0, 0x11b, 4, 0] };
            let mut desc = [0u32; 16];
            desc[..10].copy_from_slice(&d);
            (desc[10], desc[11]) = (0x8765_4321, 0x7abc);
            let w = placed(&shapes, unordered, &resource, &desc, 5).unwrap_or_else(|| panic!("no room for {d:?}"));
            assert_eq!(read(&shapes, &w), Some(Says::Placed { unordered, resource, desc }));
            assert_eq!(super::origin(&w), Some(5));
            // Of a structure for rays both ways of reading a record know the address, and of nothing else.
            for w in [w, of_object(unordered, object, Some(&d), 5).expect("room")] {
                let at = (d[1] == STRUCTURE).then_some(0x7f_1234_5600);
                assert_eq!((structure_of(&w), read(&shapes, &w).expect("ours").structure()), (at, at), "{d:?}");
            }
        }
        // A texture under the name the loader gave it.
        let resource = [3, 0, 0, 0, 640, 0, 480, 6 | 11 << 16, 71, 1, 0, 0x11b, 4, 0];
        let desc = [28, 4, ORDER, 0, 0, 1, 0, 0, 0, 0, 0xffff_ffff, 1 << 30 | 0xff, 0, 0, 0, 0];
        let w = placed(&shapes, false, &resource, &desc, 5).expect("room for a name");
        assert_eq!(read(&shapes, &w), Some(Says::Placed { unordered: false, resource, desc }));
        for high in [1 << 15, 1 << 31, 1 << 30 | 1 << 16] {
            let mut desc = desc;
            desc[11] = high;
            assert_eq!(placed(&shapes, false, &resource, &desc, 5), None, "{high:#x}");
        }
        assert_eq!(read(&shapes, &constants(0x7fff_1234_5670, 65536, 12)), Some(Says::Constant { address: 0x7fff_1234_5670, size: 65536 }));
        assert_eq!(constants_of(&constants(1 << 40, 0, NOWHERE)), Some((1 << 40, 0)));
    }

    #[test]
    fn what_has_no_room_is_refused_and_what_is_not_ours_is_not_read() {
        let shapes = Shapes::new(SHAPES);
        for (unordered, d) in [
            (false, [256, 4, ORDER, 0, 0, 1, 0, 0, 0, 0]),
            (false, [28, 4, 0x2000, 0, 0, 1, 0, 0, 0, 0]),
            (false, [28, 5, ORDER, 0, 0, 1, 8191, 1, 0, 0]),
            (false, [28, 12, ORDER, 0, 0, 1, 0, 0, 0, 0]),
            (false, [0, 1, ORDER, 0, 0, 0x100, 1, 4, 0, 0]),
            (false, [0, 1, ORDER, 0, 0, 0, 1, 65536, 0, 0]),
            (true, [42, 6, 0, 0, 0, 0, 0, 0, 0, 0]),
        ] {
            assert_eq!(of_object(unordered, Name { object: 0x1000, turn: 1 }, Some(&d), 0), None, "{d:?}");
        }
        assert_eq!(of_object(false, Name { object: 1 << 48, turn: 1 }, None, 0), None);
        // A view of a texture in memory that was described as a buffer.
        assert_eq!(placed(&shapes, false, &[1; 14], &[28, 4, ORDER, 0, 0, 1, 0, 0, 0, 0, 0x1000, 0, 0, 0, 0, 0], 0), None);
        let old = [u32::from_le_bytes(*b"vVIE"), 1, 1, 0, 0, 0, 0, 0];
        assert_eq!((read(&shapes, &old), origin(&old), constants_of(&old), read(&shapes, &[0; 8])), (None, None, None, None));
    }

    /// Descriptions get one number each, however many threads ask, and none past the room there is.
    #[test]
    fn descriptions_are_numbered_once() {
        let shapes = Shapes::new(SHAPES);
        let shape = |n: u32| [3, 0, 0, 0, n, 0, 1, 1, 28, 1, 0, 0, 0, 0];
        let numbers: Vec<Vec<Option<u16>>> = std::thread::scope(|s| {
            let all: Vec<_> = (0..4).map(|_| s.spawn(|| (0..2000).map(|n| shapes.number(&shape(n))).collect())).collect();
            all.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert!(numbers.windows(2).all(|w| w[0] == w[1]));
        assert_eq!(shapes.len(), 2000);
        for (n, number) in numbers[0].iter().enumerate() {
            assert_eq!(shapes.at(number.unwrap().into()), Some(&shape(n as u32)));
        }
        for n in 2000..SHAPES as u32 {
            assert!(shapes.number(&shape(n)).is_some());
        }
        assert_eq!((shapes.number(&shape(1 << 20)), shapes.number(&shape(7)).is_some()), (None, true));
    }
}
