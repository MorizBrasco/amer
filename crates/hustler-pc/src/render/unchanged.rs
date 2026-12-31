// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Polka / Hustler contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What of the engine's buffers the card has already (`docs/PC_RENDER.md`, "Memory"): an unlock sends only what is new there.
//!
//! Adapted from Polka `unchanged.rs` (GPL-3.0-or-later).
//!
//! The engine's unlock does not say what was written, so the whole buffer goes to the card at each one: 23 MiB and 1.6 ms of the processor a frame,
//! over the bus, much of it the bytes that are there already. So for a buffer that is unlocked again and again there is a mark ([`mark`]) for each
//! [`BLOCK`] of the bytes that were sent last, and a block whose bytes have the same mark now stays where it is.
//!
//! **What is compared** are marks of the title's bytes, never the card's copy: the processor reads that a hundred times slower. What has to go is taken
//! into memory of ours first, its mark is made of that, and that is what is sent. So a mark that is kept is always of the very bytes that went, also
//! when somebody writes meanwhile.
//!
//! **When marks count.** Whoever writes to the card's memory of a buffer says so before he begins ([`Known::whole`], [`Known::other`]) and
//! when he is through. Marks are kept only of a write nobody else was at the same time as, and they are gone with the next one's beginning. They are of
//! memory that is still the same ([`Space::only_ours`]), and that the card does not write itself: a buffer shaders may write, or a copy went to, is
//! sent as a whole, as it was before all this.
//!
//! **What it costs where it does not pay**: another look at bytes that are in the cache by then. A buffer that was other bytes at each look is looked at
//! less and less often, down to one unlock in sixty-four.
//!
//! **And if all this were wrong** somewhere, now and then ([`LOOKED_AT`]) a line of a block that stays is read back from the card. If it is another
//! one, the log says so, the buffer is sent whole from then on, and after a few of them all are. `LARP_PC_UNCHANGED=0` (or `POLKA_UNCHANGED=0`) has
//! every unlock send everything.
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::space::Space;

/// How many bytes have one mark. (A part of a granule, so that each lies in one piece on the card; and it fits into the first cache, with room.)
const BLOCK: u64 = 16 << 10;
/// Shorter buffers are not worth a look.
const LEAST: u64 = 4 << 10;
/// Unlocks of a buffer that is new here before the first look: one that is written once more after it was made pays nothing.
const FIRST: u8 = 1;
/// How often the unlocks that pass without a look double, when nothing was the same: sixty-three at the most.
const MOST: u8 = 6;
/// Of so many unlocks that left something out one is checked.
const LOOKED_AT: u64 = 32;
/// After so many that were wrong nothing is left out any more.
const WRONG: u64 = 3;

/// Whether anything is left out.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let off = ["LARP_PC_UNCHANGED", "POLKA_UNCHANGED"]
            .into_iter()
            .any(|k| std::env::var(k).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")));
        let on = !off && std::is_x86_feature_detected!("avx2");
        if !on {
            tracing::info!("PC renderer: each unlock of a buffer sends all of it (LARP_PC_UNCHANGED=0, or a processor without AVX2)");
        }
        on
    })
}

/// A buffer that is unlocked again and again.
struct Buffer {
    /// Its number here: another buffer at the same address has another one.
    id: u64,
    object: usize,
    len: u64,
    /// How many writes to it began, and how many are not over yet.
    began: u64,
    writing: u32,
    /// The marks of its blocks as the card has them, and what [`Space::only_ours`] said of that memory.
    marks: Option<(u64, Vec<u64>)>,
    /// Unlocks to pass without a look, and looks in a row that found nothing worth it.
    pass: u8,
    misses: u8,
    /// The card had something else than it should: it is never looked at again.
    wrong: bool,
}

#[derive(Default)]
struct Books {
    /// By address. None of them lie in each other.
    buffers: BTreeMap<u64, Buffer>,
    /// The bytes others write just now: from, to.
    others: Vec<(u64, u64)>,
    next: u64,
}

impl Books {
    /// Nothing is known any more of the buffers with some of these bytes, but for the one that is `object` whole.
    fn forget(&mut self, address: u64, len: u64, object: Option<usize>) -> u64 {
        let end = address + len;
        let before = self.buffers.range(..address).next_back().filter(|(at, b)| *at + b.len > address).map(|(&at, _)| at);
        let mut gone = 0;
        let mut next = before.or_else(|| self.buffers.range(address..end).next().map(|(&at, _)| at));
        while let Some(at) = next {
            let b = &self.buffers[&at];
            if !(at == address && b.len == len && object == Some(b.object)) {
                self.buffers.remove(&at);
                gone += 1;
            }
            next = self.buffers.range(at + 1..end.max(at + 1)).next().map(|(&at, _)| at);
        }
        gone
    }
}

/// How an unlock sends its bytes.
#[derive(Debug, PartialEq, Eq)]
enum How {
    /// As they are.
    Plainly,
    /// Marked on the way: the next one can compare.
    Marked,
    /// Only those that have other marks than these.
    Compared(Vec<u64>),
}

/// A write of a whole buffer that has begun.
pub(super) struct Turn {
    address: u64,
    len: u64,
    id: u64,
    /// Which of the buffer's writes it is, and whether nobody else was at one when it began.
    number: u64,
    alone: bool,
    /// What [`Space::only_ours`] said then.
    ours: Option<u64>,
    how: How,
}

/// See the module.
#[derive(Default)]
pub(super) struct Known {
    books: Mutex<Books>,
    /// Nothing is left out any more.
    given_up: AtomicBool,
    counts: Counts,
}

#[derive(Default)]
struct Counts {
    /// Unlocks that were compared, those of them that sent nothing, and those that sent nearly everything.
    compared: AtomicU64,
    nothing: AtomicU64,
    all: AtomicU64,
    /// Those that were marked on the way.
    marked: AtomicU64,
    /// Bytes that were marked, and those that stayed where they were.
    looked: AtomicU64,
    stayed: AtomicU64,
    /// Buffers somebody else wrote into, or that were made anew.
    forgotten: AtomicU64,
    /// Lines read back from the card, and those that were wrong.
    checked: AtomicU64,
    wrong: AtomicU64,
}

thread_local! {
    /// A block's bytes on their way. (On the heap: some of the engine's threads have small stacks.)
    static ROOM: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

impl Known {
    fn books(&self) -> MutexGuard<'_, Books> {
        self.books.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Somebody writes these bytes on the card with `f`, and it is no unlock of a whole buffer (or of one that is not looked at).
    pub(super) fn other<T>(&self, address: u64, len: u64, f: impl FnOnce() -> T) -> T {
        if !on() || len == 0 {
            return f();
        }
        let bytes = (address, address + len);
        {
            let mut b = self.books();
            let gone = b.forget(address, len, None);
            b.others.push(bytes);
            drop(b);
            self.counts.forgotten.fetch_add(gone, Relaxed);
        }
        let done = f();
        let mut b = self.books();
        if let Some(i) = b.others.iter().position(|o| *o == bytes) {
            b.others.swap_remove(i);
        }
        done
    }

    /// Whatever lay in these bytes is gone.
    pub(super) fn forget(&self, address: u64, len: u64) {
        if on() && len != 0 {
            self.books().forget(address, len, None);
        }
    }

    /// Whether a buffer of `len` bytes is worth the trouble.
    pub(super) fn worth(&self, len: u64) -> bool {
        on() && len >= LEAST && !self.given_up.load(Relaxed)
    }

    /// The whole of the buffer `object` is about to be written. `ours`: what [`Space::only_ours`] says of its bytes now.
    fn begin(&self, object: usize, address: u64, len: u64, ours: Option<u64>) -> Turn {
        let mut books = self.books();
        let gone = books.forget(address, len, Some(object));
        self.counts.forgotten.fetch_add(gone, Relaxed);
        let others = books.others.iter().any(|&(from, to)| from < address + len && address < to);
        let books = &mut *books;
        let b = books.buffers.entry(address).or_insert_with(|| {
            books.next += 1;
            Buffer { id: books.next, object, len, began: 0, writing: 0, marks: None, pass: FIRST, misses: 0, wrong: false }
        });
        b.began += 1;
        b.writing += 1;
        let alone = b.writing == 1 && !others;
        // (Gone from the books in any case: until this write is over nobody knows what is there.)
        let marks = b.marks.take();
        let how = if !alone || ours.is_none() || b.wrong {
            How::Plainly
        } else if let Some((_, marks)) = marks.filter(|(of, _)| Some(*of) == ours) {
            How::Compared(marks)
        } else if b.pass > 0 {
            b.pass -= 1;
            How::Plainly
        } else {
            How::Marked
        };
        Turn { address, len, id: b.id, number: b.began, alone, ours, how }
    }

    /// The write is over. `marks` are of all that is there now, and `sent` of its bytes had to go. `ours`: as at the beginning, asked again. `wrong`: the
    /// card did not have what it should have had.
    fn over(&self, turn: &Turn, marks: Option<Vec<u64>>, sent: u64, ours: Option<u64>, wrong: bool) {
        let mut books = self.books();
        let Some(b) = books.buffers.get_mut(&turn.address).filter(|b| b.id == turn.id) else { return };
        b.writing -= 1;
        b.wrong |= wrong;
        if matches!(turn.how, How::Compared(_)) {
            // (Less than a quarter stayed: the looks do not pay.)
            if sent > turn.len / 4 * 3 {
                b.misses = (b.misses + 1).min(MOST);
                b.pass = (1 << b.misses) - 1;
                return;
            }
            b.misses = 0;
        }
        if let (Some(marks), Some(now)) = (marks, ours)
            && turn.alone
            && b.began == turn.number
            && turn.ours == ours
        {
            b.marks = Some((now, marks));
        }
    }

    /// Sends the `len` bytes at `from`, all of the buffer `object`, to where the card reads the title's `address`: those of them it does not have. How
    /// many were sent.
    ///
    /// # Safety
    /// `from` is readable for `len` bytes. The buffer holds its memory on the card ([`Space::hold`]), and [`Self::forget`] is told when it no longer does.
    pub(super) unsafe fn whole(&self, space: &Space, object: usize, address: u64, from: *const u8, len: u64) -> Result<u64, String> {
        let mut turn = self.begin(object, address, len, space.only_ours(address, len));
        // SAFETY: the caller's.
        let done = unsafe { self.send(space, &mut turn, from) };
        let (marks, sent, wrong) = match &done {
            Ok(it) => (it.0.clone(), it.1, it.2),
            Err(_) => (None, len, false),
        };
        self.over(&turn, marks, sent, space.only_ours(address, len), wrong);
        done.map(|it| it.1)
    }

    /// Sends what [`Turn::how`] says. The marks of all of it, if they were made; how many bytes went; and whether the card had others than it should.
    ///
    /// # Safety
    /// As [`Self::whole`].
    unsafe fn send(&self, space: &Space, turn: &mut Turn, from: *const u8) -> Result<(Option<Vec<u64>>, u64, bool), String> {
        let (address, len) = (turn.address, turn.len);
        let c = &self.counts;
        let known: &[u64] = match &turn.how {
            How::Compared(marks) => marks,
            _ => &[],
        };
        // SAFETY: the caller's, here and below.
        let plainly = || unsafe { space.write(address, from, len) }.map(|()| (None, len, false));
        if turn.how == How::Plainly {
            return plainly();
        }
        ROOM.with(|room| {
            // (A thread that is in here already: this cannot be, and would still be right.)
            let Ok(mut room) = room.try_borrow_mut() else { return plainly() };
            room.resize(BLOCK as usize + 64, 0);
            let mut marks = Vec::with_capacity(blocks(address, len).len());
            let (mut sent, mut wrong) = (0, false);
            // Which block is looked at on the card, if one is.
            let look = if known.is_empty() {
                c.marked.fetch_add(1, Relaxed);
                None
            } else {
                c.compared.fetch_add(1, Relaxed).is_multiple_of(LOOKED_AT).then(|| c.checked.load(Relaxed) as usize % known.len())
            };
            for (n, (at, bytes)) in blocks(address, len).enumerate() {
                // SAFETY: a part of the caller's bytes. ([`on`] saw that the processor can.)
                let from = unsafe { from.add((at - address) as usize) };
                if let Some(&was) = known.get(n)
                    && unsafe { mark(from, bytes as usize) } == was
                {
                    if look.is_none_or(|l| l != n) || self.is_there(space, at, from, bytes) {
                        marks.push(was);
                        continue;
                    }
                    wrong = true;
                }
                // Laid as it lies on the card, within a line: so it goes there in whole ones.
                let skew = (room.as_ptr() as usize).wrapping_neg().wrapping_add(at as usize) % 64;
                let room = &mut room[skew..skew + bytes as usize];
                // SAFETY: the same bytes into a buffer of ours with room for as many, and that to the card.
                unsafe {
                    std::ptr::copy_nonoverlapping(from, room.as_mut_ptr(), bytes as usize);
                    marks.push(mark(room.as_ptr(), bytes as usize));
                    space.write(at, room.as_ptr(), bytes)?;
                }
                sent += bytes;
            }
            c.looked.fetch_add(len, Relaxed);
            c.stayed.fetch_add(len - sent, Relaxed);
            if !known.is_empty() {
                c.nothing.fetch_add(u64::from(sent == 0), Relaxed);
                c.all.fetch_add(u64::from(sent > len / 4 * 3), Relaxed);
            }
            Ok((Some(marks), sent, wrong))
        })
    }

    /// Whether the card has a line of the `len` bytes at `from`, which it should have. If not, the log says so.
    fn is_there(&self, space: &Space, address: u64, from: *const u8, len: u64) -> bool {
        let n = self.counts.checked.fetch_add(1, Relaxed);
        let (mut line, mut must) = ([0u8; 64], [0u8; 64]);
        let part = len.min(64);
        // Another line each time.
        let at = n.wrapping_mul(0x9e37_79b9) % (len - part + 1) & !15;
        // SAFETY: some of the caller's bytes; room for as many. (Whoever writes there just now makes it another line. Then the buffer is sent whole from
        // now on, which is no harm.)
        let read = unsafe {
            std::ptr::copy_nonoverlapping(from.add(at as usize), must.as_mut_ptr(), part as usize);
            space.read(address + at, line.as_mut_ptr(), part)
        };
        if !read || line == must {
            return true;
        }
        let wrong = self.counts.wrong.fetch_add(1, Relaxed) + 1;
        let given_up = wrong >= WRONG;
        self.given_up.fetch_or(given_up, Relaxed);
        if wrong <= WRONG {
            let what = if given_up { "from now on every unlock sends all of its buffer" } else { "this buffer is sent whole from now on" };
            tracing::warn!("PC renderer: the card did not have the bytes of a buffer it should have had, at {:#x}: {what}", address + at);
        }
        false
    }

    /// For the log.
    pub(super) fn line(&self) -> String {
        if !on() {
            return "every unlock sends all of it".into();
        }
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let (buffers, marked) = {
            let b = self.books();
            (b.buffers.len(), b.buffers.values().filter(|b| b.marks.is_some()).count())
        };
        format!(
            "{} MiB not sent because the card had them ({} unlocks compared, {} of them sent nothing and {} nearly everything, {} marked; {} MiB looked at; {buffers} \
             buffers, {marked} with marks, {} forgotten; {} lines read back, {} wrong{})",
            n(&c.stayed) >> 20,
            n(&c.compared),
            n(&c.nothing),
            n(&c.all),
            n(&c.marked),
            n(&c.looked) >> 20,
            n(&c.forgotten),
            n(&c.checked),
            n(&c.wrong),
            if self.given_up.load(Relaxed) { ": given up" } else { "" },
        )
    }
}

/// The blocks some bytes lie in, by the title's addresses: where each begins, and how many of the bytes are in it.
fn blocks(address: u64, len: u64) -> impl ExactSizeIterator<Item = (u64, u64)> {
    let end = address + len;
    let first = address / BLOCK;
    let count = if len == 0 { 0 } else { ((end - 1) / BLOCK - first + 1) as usize };
    (0..count).map(move |n| {
        let from = address.max((first + n as u64) * BLOCK);
        (from, end.min((first + n as u64 + 1) * BLOCK) - from)
    })
}

/// Bytes mixed at a time, in eight lanes of a word each.
const STRIPE: usize = 64;
/// Stripes after which the lanes are stirred.
const STIRRED: usize = 16;
/// What the lanes begin with, and what the bytes are mixed with: odd numbers of mixed bits.
const KEYS: [u64; 8] = [
    0x2d35_8dcc_aa6c_78a5,
    0x8bb8_4b93_962e_acc9,
    0x4b33_a62e_d433_d4a3,
    0x4d5a_2da5_1de1_aa47,
    0xa076_1d64_78bd_642f,
    0xe703_7ed1_a0b4_28db,
    0x8ebc_6af0_9c88_c6e3,
    0x5899_65cc_7537_4cc3,
];
/// What is added to the keys with each stripe, so that two that changed places are not the same.
const STEP: u64 = 0x9e37_79b9_7f4a_7c15;
/// What the lanes are multiplied with when they are stirred.
const PRIME: u64 = 0x9e37_79b1;

/// The product of both, its halves laid over each other: every bit of either reaches every bit of the result.
#[inline(always)]
fn fold(a: u64, b: u64) -> u64 {
    let product = u128::from(a) * u128::from(b);
    product as u64 ^ (product >> 64) as u64
}

/// 64 bits that are others for other bytes. (Not against somebody who makes bytes that have the same.) Each word goes into its neighbour's lane as it is
/// and into its own multiplied, as XXH3 does it: so one word that changed cannot be missed, and more of them only by a chance of one in 2^57 or less.
///
/// # Safety
/// `len` bytes are readable at `from`. Somebody may write them meanwhile: then it is the mark of what was read.
#[target_feature(enable = "avx2")]
unsafe fn mark(from: *const u8, len: usize) -> u64 {
    use std::arch::x86_64::*;
    // SAFETY: loads of as many bytes as there are, from anywhere, and from memory of our own.
    unsafe {
        let load = |at: *const u64| _mm256_loadu_si256(at.cast());
        let (mut a, mut b) = (load(KEYS.as_ptr()), load(KEYS.as_ptr().add(4)));
        let (mut key_a, mut key_b) = (b, a);
        let (step, prime) = (_mm256_set1_epi64x(STEP as i64), _mm256_set1_epi64x(PRIME as i64));
        // One lane's product, with the neighbour's word.
        let mix = |lanes: __m256i, key: __m256i, words: __m256i| {
            let keyed = _mm256_xor_si256(words, key);
            let product = _mm256_mul_epu32(keyed, _mm256_srli_epi64::<32>(keyed));
            _mm256_add_epi64(lanes, _mm256_add_epi64(product, _mm256_shuffle_epi32::<0b0100_1110>(words)))
        };
        let stir = |lanes: __m256i, key: __m256i| {
            let lanes = _mm256_xor_si256(_mm256_xor_si256(lanes, _mm256_srli_epi64::<47>(lanes)), key);
            let high = _mm256_mul_epu32(_mm256_srli_epi64::<32>(lanes), prime);
            _mm256_add_epi64(_mm256_mul_epu32(lanes, prime), _mm256_slli_epi64::<32>(high))
        };
        let stripes = len / STRIPE;
        for n in 0..stripes {
            let at = from.add(n * STRIPE);
            a = mix(a, key_a, load(at.cast()));
            b = mix(b, key_b, load(at.add(32).cast()));
            (key_a, key_b) = (_mm256_add_epi64(key_a, step), _mm256_add_epi64(key_b, step));
            if n % STIRRED == STIRRED - 1 {
                (a, b) = (stir(a, key_a), stir(b, key_b));
            }
        }
        let rest = len % STRIPE;
        if rest != 0 {
            let mut last = [0u64; STRIPE / 8];
            std::ptr::copy_nonoverlapping(from.add(stripes * STRIPE), last.as_mut_ptr().cast(), rest);
            a = mix(a, key_a, load(last.as_ptr()));
            b = mix(b, key_b, load(last.as_ptr().add(4)));
        }
        (a, b) = (stir(a, key_b), stir(b, key_a));
        let mut lanes = [0u64; 8];
        _mm256_storeu_si256(lanes.as_mut_ptr().cast(), a);
        _mm256_storeu_si256(lanes.as_mut_ptr().add(4).cast(), b);
        let of = |i: usize| fold(lanes[i] ^ KEYS[i], lanes[i + 1] ^ KEYS[i + 1]);
        let all = (len as u64).wrapping_mul(STEP).wrapping_add(of(0)).wrapping_add(of(2)).wrapping_add(of(4)).wrapping_add(of(6));
        fold(all ^ KEYS[0], KEYS[1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::space::GRANULE;
    use crate::render::testgpu::Gpu;

    /// Numbers that look like chance, the same in each run.
    struct Dice(u64);
    impl Dice {
        fn next(&mut self, below: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 20) % below
        }
    }

    fn bytes(len: usize, salt: u64) -> Vec<u8> {
        let mut dice = Dice(salt.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        (0..len).map(|_| dice.next(256) as u8).collect()
    }

    fn mark(bytes: &[u8]) -> u64 {
        // SAFETY: bytes that are there; the card this needs is of a PC with a processor that can.
        unsafe { super::mark(bytes.as_ptr(), bytes.len()) }
    }

    #[test]
    fn other_bytes_have_another_mark() {
        for len in [21, 3 * STRIPE + 21, (STIRRED + 2) * STRIPE + 3] {
            every_byte_counts(len);
        }
    }

    fn every_byte_counts(len: usize) {
        let all = bytes(len, 7);
        let was = mark(&all);
        assert_eq!(mark(&all.clone()), was);
        for at in 0..len {
            for bit in [0x01u8, 0x80] {
                let mut other = all.clone();
                other[at] ^= bit;
                assert_ne!(mark(&other), was, "byte {at}, bit {bit:#x}");
            }
        }
        // How many there are counts too: noughts more or less at the end.
        for n in 0..=2 * STRIPE {
            assert_ne!(mark(&vec![0u8; n]), mark(&vec![0u8; n + 1]), "{n} noughts");
        }
        // Changes that could take each other back: the signs of two numbers, two stripes, two lanes.
        let whole = bytes(8 * STRIPE, 3);
        let was = mark(&whole);
        for (a, b) in [(7, 15), (7, STRIPE + 7), (15, STRIPE + 15), (3, 7), (STRIPE + 31, 5 * STRIPE + 31), (7, 2 * STRIPE + 15)] {
            let mut other = whole.clone();
            other[a] ^= 0x80;
            other[b] ^= 0x80;
            assert_ne!(mark(&other), was, "the top bits of bytes {a} and {b}");
        }
        let mut turned = whole.clone();
        turned[..2 * STRIPE].rotate_left(STRIPE);
        assert_ne!(mark(&turned), was, "two stripes");
        let mut turned = whole.clone();
        turned[..32].rotate_left(8);
        assert_ne!(mark(&turned), was, "two lanes");
        // Many that differ by a number in the middle.
        let mut met = std::collections::HashSet::new();
        for n in 0..4096u32 {
            let mut other = whole.clone();
            other[100..104].copy_from_slice(&n.to_le_bytes());
            assert!(met.insert(mark(&other)), "{n}");
        }
    }

    #[test]
    fn blocks_have_every_byte_once_and_lie_in_one_granule() {
        for (address, len) in [(1 << 20, 1), (1 << 20, BLOCK), ((1 << 20) + 16, BLOCK), ((1 << 20) + BLOCK - 1, 2), ((1 << 20) + 48, 5 * GRANULE + 7), (64, 0)] {
            let all: Vec<_> = blocks(address, len).collect();
            let mut at = address;
            for &(from, bytes) in &all {
                assert_eq!(from, at);
                assert!(bytes != 0 && bytes <= BLOCK && from / GRANULE == (from + bytes - 1) / GRANULE, "{from:#x}+{bytes:#x}");
                at += bytes;
            }
            assert_eq!((at, all.len()), (address + len, blocks(address, len).len()));
        }
    }

    /// What a write of a whole buffer would do, and that it is over with these marks.
    fn turn(k: &Known, object: usize, marks: Option<&[u64]>, sent: u64) -> How {
        let mut t = k.begin(object, 0x10_0000, 1 << 16, Some(5));
        k.over(&t, marks.map(<[u64]>::to_vec), sent, Some(5), false);
        std::mem::replace(&mut t.how, How::Plainly)
    }

    #[test]
    fn a_buffer_is_marked_then_compared_and_left_alone_where_that_does_not_pay() {
        const ALL: u64 = 1 << 16;
        let k = Known::default();
        assert_eq!(turn(&k, 7, None, ALL), How::Plainly);
        assert_eq!(turn(&k, 7, Some(&[1, 2]), ALL), How::Marked);
        // As long as something stays each unlock compares with what was sent last.
        for n in 0..3 {
            assert_eq!(turn(&k, 7, Some(&[1, 3 + n]), ALL / 2), How::Compared(vec![1, if n == 0 { 2 } else { 2 + n }]));
        }
        // Nothing stayed: more and more of them go by.
        for by in [1, 3, 7, 15, 31, 63, 63] {
            assert!(matches!(turn(&k, 7, Some(&[8, 9]), ALL), How::Compared(_)));
            (0..by).for_each(|_| assert_eq!(turn(&k, 7, None, ALL), How::Plainly));
            assert_eq!(turn(&k, 7, Some(&[8, 9]), ALL), How::Marked);
        }
        // One that stayed, and it is looked at as before.
        assert!(matches!(turn(&k, 7, Some(&[8, 9]), 0), How::Compared(_)));
        assert!(matches!(turn(&k, 7, None, ALL), How::Compared(_)));
        assert_eq!(turn(&k, 7, None, ALL), How::Plainly);
        assert_eq!(turn(&k, 7, None, ALL), How::Marked);
        // Another buffer at the same place begins anew.
        assert!(matches!(turn(&k, 7, Some(&[8, 9]), ALL), How::Plainly | How::Marked));
        assert_eq!((turn(&k, 8, None, ALL), turn(&k, 8, Some(&[1, 1]), ALL)), (How::Plainly, How::Marked));
        assert_eq!(k.books().buffers.len(), 1);
    }

    #[test]
    fn marks_do_not_outlive_another_write_or_other_memory() {
        const AT: u64 = 0x10_0000;
        const LEN: u64 = 1 << 16;
        let marked = |k: &Known| {
            assert_eq!(turn(k, 7, None, LEN), How::Plainly);
            assert_eq!(turn(k, 7, Some(&[1]), LEN), How::Marked);
        };
        let next = |k: &Known, ours| k.begin(7, AT, LEN, ours).how;
        let k = Known::default();
        marked(&k);
        assert_eq!(next(&k, Some(5)), How::Compared(vec![1]));
        // Other memory behind it, none of its own, or some the card writes.
        for ours in [Some(6), None] {
            let k = Known::default();
            marked(&k);
            assert!(!matches!(next(&k, ours), How::Compared(_)), "{ours:?}");
        }
        // It got other memory while it was written.
        let k = Known::default();
        assert_eq!(turn(&k, 7, None, LEN), How::Plainly);
        let t = k.begin(7, AT, LEN, Some(5));
        k.over(&t, Some(vec![1]), LEN, Some(6), false);
        assert!(!matches!(next(&k, Some(6)), How::Compared(_)));
        // Two at once: neither's marks count, whoever is through first, and what was known is not known any more.
        for first in [true, false] {
            let k = Known::default();
            marked(&k);
            let (a, b) = (k.begin(7, AT, LEN, Some(5)), k.begin(7, AT, LEN, Some(5)));
            assert_eq!((&a.how, &b.how), (&How::Compared(vec![1]), &How::Plainly));
            let (one, two) = if first { (&a, &b) } else { (&b, &a) };
            k.over(one, Some(vec![2]), 0, Some(5), false);
            k.over(two, Some(vec![3]), 0, Some(5), false);
            assert!(!matches!(next(&k, Some(5)), How::Compared(_)), "{first}");
        }
        // Somebody else writes into it: before, meanwhile, and since before it began.
        for (from, len, in_it) in [(AT - 8, 9, true), (AT + LEN - 1, 100, true), (AT + 77, 1, true), (AT - 100, 1 << 20, true), (AT - 8, 8, false), (AT + LEN, 8, false)] {
            let k = Known::default();
            marked(&k);
            k.other(from, len, || {});
            assert_eq!(matches!(next(&k, Some(5)), How::Compared(_)), !in_it, "{from:#x}+{len:#x}");
            let k = Known::default();
            assert_eq!(turn(&k, 7, None, LEN), How::Plainly);
            let t = k.begin(7, AT, LEN, Some(5));
            k.other(from, len, || k.over(&t, Some(vec![1]), LEN, Some(5), false));
            assert_eq!(matches!(next(&k, Some(5)), How::Compared(_)), !in_it, "{from:#x}+{len:#x} meanwhile");
            let k = Known::default();
            k.other(from, len, || marked(&Known::default()));
            assert_eq!(turn(&k, 7, None, LEN), How::Plainly);
            k.other(from, len, || {
                let t = k.begin(7, AT, LEN, Some(5));
                assert_eq!(t.alone, !in_it);
                k.over(&t, Some(vec![1]), LEN, Some(5), false);
            });
            assert!(k.books().others.is_empty());
        }
        // It went, or others with some of its bytes came.
        let k = Known::default();
        marked(&k);
        k.forget(AT, LEN);
        assert!(k.books().buffers.is_empty());
        marked(&k);
        let t = k.begin(9, AT + LEN - 16, LEN, Some(5));
        assert_eq!(k.books().buffers.keys().copied().collect::<Vec<_>>(), [AT + LEN - 16]);
        k.over(&t, None, LEN, Some(5), false);
        // The card had something else once: never again.
        let k = Known::default();
        marked(&k);
        let t = k.begin(7, AT, LEN, Some(5));
        k.over(&t, Some(vec![1]), 16, Some(5), true);
        (0..100).for_each(|_| assert_eq!(turn(&k, 7, Some(&[1]), 0), How::Plainly));
    }

    /// The card's copies are what they would be if each write sent all of its bytes, whatever happens in between.
    #[test]
    fn the_card_misses_no_change() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let known = Known::default();
        // Buffers beside each other in a few granules, of all sizes, one behind the other; and the title's bytes of them all.
        const AT: u64 = 0x9_5000_0000;
        let sizes = [LEAST, 3 * GRANULE + 4096, BLOCK, 5000 / 16 * 16, 2 * BLOCK + 16, GRANULE, 40_000];
        let mut places = Vec::new();
        let mut end = AT + 16;
        for (n, len) in sizes.into_iter().enumerate() {
            places.push((n + 1, end, len));
            end += len + 16 * n as u64;
        }
        let all = (end - AT) as usize;
        let mut title = bytes(all, 1);
        // What the card has to have.
        let mut card = title.clone();
        space.hold(AT, all as u64).expect("held");
        // SAFETY: the test's vector, here and below.
        unsafe { space.write(AT, title.as_ptr(), all as u64) }.expect("written");
        let mut dice = Dice(0x1234_5678_9abc_def1);
        let part = |at: u64, len: u64| (at - AT) as usize..(at - AT + len) as usize;
        for n in 0..6000 {
            let (object, at, len) = places[dice.next(places.len() as u64) as usize];
            // The title writes some of it, or the same again, or nothing.
            match dice.next(6) {
                0 => title[part(at, len)].copy_from_slice(&bytes(len as usize, n)),
                1 | 2 => {
                    let from = at + dice.next(len);
                    let some = 1 + dice.next(at + len - from);
                    title[part(from, some.min(300))].iter_mut().for_each(|b| *b = n as u8);
                }
                3 => title[part(at + dice.next(len), 1)][0] ^= 1,
                _ => {}
            }
            let from = |at: u64| title[(at - AT) as usize..].as_ptr();
            match dice.next(40) {
                // A write of some bytes by somebody else, over the end of a buffer too.
                0 => {
                    let some = 1 + dice.next(9000.min(AT + all as u64 - at - 1));
                    known.other(at, some, || unsafe { space.write(at, from(at), some) }).expect("written");
                    card[part(at, some)].copy_from_slice(&title[part(at, some)]);
                }
                // The buffer goes, and is made again.
                1 => known.forget(at, len),
                // The card writes some of it. (A long list: it may be over only after the next unlocks. So those send everything.)
                2 if n > 4000 => {
                    let to = at + dice.next(len / 8) * 8;
                    let some = (at + len - to).min(24);
                    space.card_writes(to, some);
                    let (window, place) = space.place(to).expect("a window");
                    let new = bytes(some as usize, n);
                    gpu.write_buffer(window, place, &new);
                    card[part(to, some)].copy_from_slice(&new);
                }
                // An unlock, sometimes some of the same buffer.
                _ => {
                    for _ in 0..1 + dice.next(4) {
                        let sent = unsafe { known.whole(&space, object, at, from(at), len) }.expect("written");
                        assert!(sent <= len);
                    }
                    card[part(at, len)].copy_from_slice(&title[part(at, len)]);
                }
            }
            if n % 50 == 0 || n > 5900 {
                let (window, place) = space.place(AT).expect("a window");
                let there = gpu.read_buffer(window, place, all as u64);
                let other = there.iter().zip(&card).position(|(a, b)| a != b);
                assert_eq!(other, None, "round {n}: other bytes on the card, of buffer {:?}", other.map(|o| places.iter().rfind(|p| p.1 <= AT + o as u64)));
            }
        }
        let c = &known.counts;
        let of = |v: &AtomicU64| v.load(Relaxed);
        assert!(of(&c.stayed) > 0 && of(&c.nothing) > 0 && of(&c.checked) > 0, "{}", known.line());
        assert_eq!(of(&c.wrong), 0, "{}", known.line());
        println!("{}", known.line());
    }

    /// Threads that write and unlock one buffer at once: when all are through and one more unlocks it, the card has the newest bytes.
    #[test]
    fn threads_at_one_buffer_leave_the_newest_bytes_in_the_end() {
        let Some(gpu) = Gpu::get() else { return };
        let space = Space::new(&gpu.device).expect("the space");
        let known = Known::default();
        const AT: u64 = 0x9_5800_0000;
        const LEN: u64 = 5 * BLOCK + 64;
        space.hold(AT, LEN).expect("held");
        let title: Vec<AtomicU64> = (0..LEN / 8).map(AtomicU64::new).collect();
        for round in 0..200u64 {
            std::thread::scope(|all| {
                for t in 0..3u64 {
                    let (title, known, space) = (&title, &known, &space);
                    all.spawn(move || {
                        let mut dice = Dice(round * 7 + t + 1);
                        for _ in 0..5 {
                            title[dice.next(LEN / 8) as usize].store(dice.next(4), Relaxed);
                            // SAFETY: the test's memory, of which each word is written as one.
                            unsafe { known.whole(space, 1, AT, title.as_ptr().cast(), LEN) }.expect("written");
                        }
                    });
                }
            });
            // SAFETY: as above.
            unsafe { known.whole(&space, 1, AT, title.as_ptr().cast(), LEN) }.expect("written");
            let (window, place) = space.place(AT).expect("a window");
            let there = gpu.read_buffer(window, place, LEN);
            for (n, (a, b)) in there.as_chunks::<8>().0.iter().zip(&title).enumerate() {
                assert_eq!(u64::from_le_bytes(*a), b.load(Relaxed), "round {round}, word {n}");
            }
        }
        println!("{}", known.line());
    }
}
