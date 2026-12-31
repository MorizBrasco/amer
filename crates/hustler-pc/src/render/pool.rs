// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The engine's pool of materials' constants, on the multiples of 256 a card of a PC takes (`docs/PC_RENDER.md`, "Constants").
//!
//! A material's constants stay in one block of the pool from its first draw until they change: then the engine writes them into another and
//! gives the old one back three frames later. The pool is a piece of the frames' data with a map of it, one bit for 16 bytes (set: nobody
//! has them), and blocks are taken from it one behind the other. On the console 16 bytes were enough for constants to begin on. Here a block
//! begins on 256, and the engine gives it back as it always did: it looks at the address and the length alone.
//!
//! Most blocks are far shorter than 256 bytes, so the same materials take several times the room they had. The pool is made larger for that
//! ([`MORE`]), where the engine reads how large everything is to be. When it is full all the same, the engine's own way of taking a block
//! must not run any more: it answers with an address before the pool, and marks what others gave back as taken for good.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};

use super::engine::rva;
use crate::title::get;

/// Bytes of a unit of the map, and units from one multiple of 256 bytes to the next.
const UNIT: u64 = 16;
const STEP: u32 = 16;
/// What the pool is larger by than the engine's (18 MiB, of which the console's version of the game used 3 to 13).
/// On tight (`<= 6,800 MiB`) cards, 18 MiB alone overflows under 256-byte PC CBV alignment fragmentation in dense city
/// (`>= 6.5k` draws, observed `9.1 MiB` live -> 4,763 collisions onto the single 64 KiB `SPARE` piece). Adding `16 MiB`
/// (`34 MiB` total) eliminates `SPARE` collisions while still saving `30 MiB` real VRAM vs stock `64 MiB`.
pub(super) const MORE: u64 = 46 << 20;
const MORE_TIGHT: u64 = 16 << 20;

pub(super) fn more() -> u64 {
    if super::card::is_tight() { MORE_TIGHT } else { MORE }
}
/// Units at the pool's beginning that no search finds: the most constants there can be, from a multiple of 256 on. (Of a small pool less.)
const SPARE: u32 = (64 << 10) / 16 + STEP;

#[derive(Default)]
pub(crate) struct Pool {
    /// Where the next block is looked for. Whoever takes one has the lock, the engine's own way included.
    next: Mutex<u32>,
    /// The engine was told to make it larger.
    pub(super) larger: AtomicBool,
    aligned: AtomicU64,
    tight: AtomicU64,
    shared: AtomicU64,
    most: AtomicU64,
}

/// A block of the pool: where, and whether it is the spare piece, which everybody gets who comes when the pool is full.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Room {
    pub(crate) address: u64,
    pub(crate) shared: bool,
}

/// The engine's variables of the pool.
struct Map {
    address: u64,
    bits: &'static [AtomicU32],
    units: u32,
    /// How many units at the beginning are the spare piece.
    spare: u32,
}

impl Map {
    /// # Safety
    /// `base` is the engine's image.
    unsafe fn of(base: usize) -> Option<Map> {
        // SAFETY: variables of the engine's; the map lives as long as the pool, that is for good.
        unsafe {
            let at = base + rva::MATERIALS;
            let (address, bits, words, units) = (get::<u64>(at), get::<usize>(at + 0x18), get::<u32>(at + 0x20), get::<u32>(at + 0x24));
            if address == 0 || bits == 0 || words > 1 << 24 {
                return None;
            }
            let bits = std::slice::from_raw_parts(bits as *const AtomicU32, words as usize);
            let units = units.min(words * 32);
            Some(Map { address, bits, units, spare: SPARE.min(units / 8) })
        }
    }

    /// The first unit of `need` in a row from `at` on that somebody has.
    fn taken(&self, at: u32, need: u32) -> Option<u32> {
        let (mut u, end) = (at, at + need);
        while u < end {
            let (word, bit) = (u / 32, u % 32);
            let n = (32 - bit).min(end - u);
            let mask = u32::MAX >> (32 - n) << bit;
            let missing = !self.bits[word as usize].load(Relaxed) & mask;
            if missing != 0 {
                return Some(word * 32 + missing.trailing_zeros());
            }
            u += n;
        }
        None
    }

    /// The first unit from `u` on whose address is a multiple of `step` units.
    fn up(&self, u: u32, step: u32) -> u32 {
        let address = self.address + UNIT * u64::from(u);
        u + ((address.next_multiple_of(UNIT * u64::from(step)) - address) / UNIT) as u32
    }

    /// `need` units in a row that begin on a multiple of `step`: the first behind `from`, else the first of all.
    fn find(&self, from: u32, need: u32, step: u32) -> Option<u32> {
        let first = self.up(self.spare, step);
        let from = self.up(from.max(self.spare), step);
        for (mut at, end) in [(from, self.units), (first, self.units.min(from.saturating_add(need)))] {
            while at.saturating_add(need) <= end {
                match self.taken(at, need) {
                    None => return Some(at),
                    Some(t) => at = self.up(t + 1, step),
                }
            }
        }
        None
    }

    fn take(&self, at: u32, need: u32) {
        for u in at..at + need {
            // (Others give units back meanwhile, in the same words.)
            self.bits[(u / 32) as usize].fetch_and(!(1 << (u % 32)), Relaxed);
        }
    }

    /// Bytes somebody has, and bytes there are, without the spare piece.
    fn used(&self) -> (u64, u64) {
        let first = (self.spare / 32) as usize;
        let free: u64 = self.bits.iter().enumerate().skip(first).map(|(i, b)| {
            let mask = if i == first { u32::MAX << (self.spare % 32) } else { u32::MAX };
            u64::from((b.load(Relaxed) & mask).count_ones())
        }).sum();
        let all = u64::from(self.units - self.spare);
        (all.saturating_sub(free) * UNIT, all * UNIT)
    }
}

impl Pool {
    pub(crate) fn one_at_a_time(&self) -> MutexGuard<'_, u32> {
        self.next.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A block of the pool: on a multiple of 256 bytes, on one of 16 where there is no such room left (its constants are copied for each draw
    /// then), or the spare piece. `None`: there is no pool yet, or this is no size for constants.
    ///
    /// # Safety
    /// `base` is the engine's image.
    pub(crate) unsafe fn take(&self, base: usize, bytes: u64, next: &mut u32) -> Option<Room> {
        let need = u32::try_from(bytes.div_ceil(UNIT)).ok().filter(|&n| n != 0)?;
        // SAFETY: the caller's.
        let map = unsafe { Map::of(base) }?;
        for (step, count) in [(STEP, &self.aligned), (1, &self.tight)] {
            if let Some(at) = map.find(*next, need, step) {
                map.take(at, need);
                *next = at + need;
                count.fetch_add(1, Relaxed);
                return Some(Room { address: map.address + UNIT * u64::from(at), shared: false });
            }
        }
        // (What is given back of the spare piece only says of it what is so anyway.)
        let at = map.up(0, STEP);
        (at + need <= map.spare).then(|| {
            self.shared.fetch_add(1, Relaxed);
            Room { address: map.address + UNIT * u64::from(at), shared: true }
        })
    }

    /// # Safety
    /// `base` is the engine's image.
    pub(crate) unsafe fn line(&self, base: usize) -> String {
        // SAFETY: the caller's.
        let (used, all) = unsafe { Map::of(base) }.map_or((0, 0), |m| m.used());
        let most = self.most.fetch_max(used, Relaxed).max(used);
        format!(
            "materials' constants: {} blocks taken on 256 bytes, {} for want of room on 16, {} the spare piece; {} of {} KiB in use, {} at the most",
            self.aligned.load(Relaxed),
            self.tight.load(Relaxed),
            self.shared.load(Relaxed),
            used >> 10,
            all >> 10,
            most >> 10
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The engine's variables, and a map with everything free.
    struct Fake {
        variables: Box<[u64; 5]>,
        bits: Vec<u32>,
    }

    impl Fake {
        fn new(address: u64, units: u32) -> Fake {
            let mut bits = vec![u32::MAX; units.div_ceil(32) as usize];
            if units % 32 != 0 {
                *bits.last_mut().unwrap() = (1 << (units % 32)) - 1;
            }
            let variables = Box::new([address, u64::from(units) * UNIT, 0, bits.as_ptr() as u64, bits.len() as u64 | u64::from(units) << 32]);
            Fake { variables, bits }
        }

        fn base(&self) -> usize {
            (self.variables.as_ptr() as usize).wrapping_sub(rva::MATERIALS)
        }

        /// As the engine gives a block back.
        fn give_back(&mut self, address: u64, bytes: u64) {
            let first = (address - self.variables[0]) / UNIT;
            (first..first + bytes.div_ceil(UNIT)).for_each(|u| self.bits[(u / 32) as usize] |= 1 << (u % 32));
        }

        fn free(&self) -> u32 {
            self.bits.iter().map(|b| b.count_ones()).sum()
        }
    }

    #[test]
    fn blocks_begin_on_256_bytes_and_come_back_whole() {
        // (A pool that begins between two multiples of 256, as the engine's may. An eighth of it, 125 units, is the spare piece, and from the
        // first multiple of 256 behind that there are 54 times 256 bytes.)
        const FIRST: u64 = 0x8000_0900;
        let mut f = Fake::new(0x8000_0080, 1000);
        let (pool, mut next) = (Pool::default(), 0);
        // SAFETY: the fake's variables lie where the engine's would.
        let mut take = |f: &Fake, bytes: u64| unsafe { pool.take(f.base(), bytes, &mut next) };
        let own = |address: u64| Some(Room { address, shared: false });
        let spare = Some(Room { address: 0x8000_0100, shared: true });
        let mut mine = Vec::new();
        for bytes in [192, 256, 257, 48, 1, 672] {
            let room = take(&f, bytes).expect("room");
            assert_eq!((room.address % 256, room.shared), (0, false));
            mine.push((room.address, bytes));
        }
        assert_eq!(mine.iter().map(|m| m.0 - FIRST).collect::<Vec<_>>(), [0, 0x100, 0x200, 0x400, 0x500, 0x600]);
        assert_eq!(f.free(), 1000 - (12 + 16 + 17 + 3 + 1 + 42));
        assert_eq!(take(&f, 0), None);
        // SAFETY: as above.
        assert!(unsafe { pool.line(f.base()) }.ends_with("1 of 13 KiB in use, 1 at the most"));
        // What came back serves again once the search has been round, and only as a whole.
        for (at, bytes) in mine.drain(..) {
            f.give_back(at, bytes);
        }
        assert_eq!(f.free(), 1000);
        assert_eq!(take(&f, 0x100), own(FIRST + 0x900));
        let mut all = vec![(FIRST + 0x900, 0x100)];
        while let Some(Room { address: at, shared: false }) = take(&f, 0x300) {
            assert!(all.iter().all(|&(a, n)| at + 0x300 <= a || a + n <= at), "{at:#x} is somebody's");
            all.push((at, 0x300));
        }
        // (9 times 256 bytes before the first block and 44 behind it, three for each of the rest.)
        assert_eq!(all.len(), 1 + 3 + 14);
        let counts = || [&pool.aligned, &pool.tight, &pool.shared].map(|c| c.load(Relaxed));
        assert_eq!(counts(), [6 + 18, 0, 1]);
        // The two that are left; what lies between the spare piece and the first multiple of 256; then nothing any more.
        assert_eq!(take(&f, 0x200), own(FIRST + 52 * 0x100));
        assert_eq!(take(&f, 0x80), own(0x8000_0080 + 125 * 16));
        assert_eq!(take(&f, 0x80), spare);
        assert_eq!(counts(), [6 + 19, 1, 2]);
        // Nobody finds the spare piece for himself, whatever is given back of it, and it is no larger than it is.
        f.give_back(0x8000_0100, 0x80);
        assert_eq!((take(&f, 0x80), take(&f, 0x800)), (spare, None));
        f.give_back(all[3].0, 0x300);
        assert_eq!(take(&f, 0x400), spare);
        assert_eq!(take(&f, 0x300), own(all[3].0));
        // SAFETY: as above.
        println!("{}", unsafe { pool.line(f.base()) });
        // Before the engine has made the pool there is none.
        f.variables[0] = 0;
        assert_eq!(take(&f, 16), None);
    }

    #[test]
    fn the_spare_piece_holds_the_most_constants_there_can_be() {
        let mut f = Fake::new(0x8000_0080, 1 << 16);
        f.bits.fill(0);
        let (pool, mut next) = (Pool::default(), 0);
        // SAFETY: the fake's variables lie where the engine's would.
        assert_eq!(unsafe { pool.take(f.base(), 64 << 10, &mut next) }, Some(Room { address: 0x8000_0100, shared: true }));
    }

    #[test]
    fn tight_pool_headroom_covers_256_byte_fragmentation() {
        const { assert!(MORE_TIGHT >= (16 << 20) && MORE_TIGHT < MORE) };
    }
}
