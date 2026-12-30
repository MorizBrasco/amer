//! How near the engine comes to the sizes it was given ("Sizes" in docs/PC_RENDER.md).
//!
//! What constants lie in fills up faster on a card of a PC than the game was measured for: they begin on 256 bytes there, and on the console
//! 16 were enough. Nothing of the engine's says that it is getting full. A thread that finds no page sleeps until the card is done with the
//! oldest one, a frame heap that runs over stops the game. So we look: at the pages, as they are taken, and at the frame heaps, as they begin
//! anew. (The pool of materials' constants looks after itself, [`super::pool`]; so do the allocators, [`super::tokens`].)
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use super::cached::{Cached, Unsaid};
use super::engine::rva;
use super::slow::{self, On};
use crate::title::get;

/// The engine sleeps a millisecond at a time; what takes longer than this did.
const LONG: Duration = Duration::from_micros(500);

pub(super) struct Stock {
    base: usize,
    /// Since the last line: pages taken, nanoseconds that took, those that took long, and the longest.
    pages: AtomicU64,
    took: AtomicU64,
    long: AtomicU64,
    longest: AtomicU64,
    /// The most bytes a frame had of each of its heaps.
    most: [AtomicU32; 6],
    /// Where each of them begins, the lowest and the highest place of all frames so far.
    from: [AtomicU64; 6],
    to: [AtomicU64; 6],
    /// For a check: what [`Self::unsaid`] is to look at once more, each with its heap and where that began.
    again: Mutex<Vec<(usize, usize, Unsaid)>>,
}

impl Stock {
    pub(super) fn new(base: usize) -> Stock {
        let none = || AtomicU64::new(0);
        let (most, from, to) = ([const { AtomicU32::new(0) }; 6], [const { AtomicU64::new(u64::MAX) }; 6], [const { AtomicU64::new(0) }; 6]);
        Stock { base, pages: none(), took: none(), long: none(), longest: none(), most, from, to, again: Mutex::default() }
    }

    /// A context has a page of the frames' memory, after `time`.
    pub(super) fn page(&self, time: Duration) {
        let ns = time.as_nanos() as u64;
        slow::spent(On::Pages, time);
        self.pages.fetch_add(1, Relaxed);
        self.took.fetch_add(ns, Relaxed);
        self.longest.fetch_max(ns, Relaxed);
        if time > LONG {
            self.long.fetch_add(1, Relaxed);
        }
    }

    /// Of each frame heap how far it is filled from below, and how far down from above (with what comes after the rest was said to be done).
    ///
    /// # Safety
    /// The engine's image.
    unsafe fn now(&self) -> [[u32; 2]; 6] {
        // SAFETY: the caller's: six variables of the engine's, one behind the other, that threads add to.
        unsafe { get(self.base + rva::FRAME_HEAPS) }
    }

    /// The bytes of each.
    ///
    /// # Safety
    /// As [`Self::now`].
    unsafe fn sizes(&self) -> [u32; 6] {
        // SAFETY: the caller's.
        unsafe { get(self.base + rva::FRAME_HEAPS_BYTES) }
    }

    /// The frame heaps are about to begin anew.
    ///
    /// # Safety
    /// As [`Self::now`].
    pub(super) unsafe fn heaps(&self) {
        // SAFETY: the caller's.
        for ((most, [low, high]), size) in self.most.iter().zip(unsafe { self.now() }).zip(unsafe { self.sizes() }) {
            most.fetch_max(low + size.saturating_sub(high), Relaxed);
        }
        // SAFETY: as above: six more, where each heap of this frame begins.
        let at: [u64; 6] = unsafe { get(self.base + rva::FRAME_HEAPS_AT) };
        for (i, at) in at.into_iter().enumerate() {
            self.from[i].fetch_min(at, Relaxed);
            self.to[i].fetch_max(at, Relaxed);
        }
    }

    /// The frame heaps are about to begin anew, in memory they had some frames ago. For a check: what the engine wrote into the three the
    /// processor reads too and had not said by the turn before this ([`super::cached`]), and has not said since: the card never got it. Each
    /// with its heap and its place in it. (At a turn itself threads still work on the frame that ends; the memory comes again two turns later.)
    ///
    /// # Safety
    /// As [`Self::now`].
    pub(super) unsafe fn unsaid(&self, cached: &Cached) -> Vec<(usize, Unsaid)> {
        // SAFETY: the caller's.
        let (now, at, sizes) = unsafe { (self.now(), get::<[u64; 6]>(self.base + rva::FRAME_HEAPS_AT), self.sizes()) };
        let mut now_open = Vec::new();
        for i in 1..4 {
            let (from, [low, high]) = (at[i] as usize, now[i]);
            for (off, len) in [(0, low), (high, sizes[i].saturating_sub(high))] {
                now_open.extend(cached.unsaid_of(from + off as usize, len as usize).into_iter().map(|u| (i, from, u)));
            }
        }
        let before = std::mem::replace(&mut *self.again.lock().unwrap_or_else(|e| e.into_inner()), now_open);
        let still = |(i, from, (at, len, _)): (usize, usize, Unsaid)| cached.unsaid_of(at, len).into_iter().map(move |(at, len, n)| (i, (at - from, len, n)));
        before.into_iter().flat_map(still).collect()
    }

    /// What an address of the processor's in the block of the frames' data is, for the log: a heap, which of its turns, the place in it.
    ///
    /// # Safety
    /// As [`Self::now`].
    pub(super) unsafe fn name(&self, at: usize) -> String {
        // SAFETY: the caller's.
        let sizes = unsafe { self.sizes() };
        let heap = (1..6).find_map(|i| {
            let (from, to, size) = (self.from[i].load(Relaxed), self.to[i].load(Relaxed), u64::from(sizes[i]).max(1));
            (from..to.saturating_add(size)).contains(&(at as u64)).then(|| format!("heap {i}, {} at {:#x}", (at as u64 - from) / size, (at as u64 - from) % size))
        });
        heap.unwrap_or_else(|| format!("{at:#x}"))
    }

    /// # Safety
    /// As [`Self::now`].
    pub(super) unsafe fn line(&self) -> String {
        // SAFETY: the caller's. (The first of the six is no heap.)
        let sizes = unsafe { self.sizes() };
        let heaps: Vec<_> = (1..6).map(|i| format!("{} of {}", self.most[i].load(Relaxed) >> 10, sizes[i] >> 10)).collect();
        let [pages, took, long, longest] = [&self.pages, &self.took, &self.long, &self.longest].map(|c| c.swap(0, Relaxed));
        format!(
            "the engine's sizes: {pages} pages of the frames' memory taken since the last line, in {:.1} ms ({long} waited for, the longest {:.1} ms); the most of the frame heaps, in KiB: {}",
            took as f64 / 1e6,
            longest as f64 / 1e6,
            heaps.join(", ")
        ) + &format!("; they begin at {}", (1..6).map(|i| format!("{:#x}..{:#x}", self.from[i].load(Relaxed), self.to[i].load(Relaxed))).collect::<Vec<_>>().join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_most_of_each_heap_stays_and_the_pages_are_counted_anew_with_each_line() {
        // What the engine has there: how far down each heap is taken from above, how far it is filled from below; in front of that where it
        // begins, and in front of that its size.
        const WORDS: usize = (rva::FRAME_HEAPS - rva::FRAME_HEAPS_BYTES) / 8;
        let mut all = [0u64; WORDS + 6];
        let base = (all.as_mut_ptr() as usize).wrapping_sub(rva::FRAME_HEAPS_BYTES);
        let stock = Stock::new(base);
        // SAFETY: the test's words, where the engine's would be.
        unsafe {
            (0..6).for_each(|i| ((base + rva::FRAME_HEAPS_BYTES) as *mut u32).add(i).write((i as u32 * 8192) << 10));
            (0..6).for_each(|i| ((base + rva::FRAME_HEAPS_AT) as *mut u64).add(i).write(0x1000 * i as u64));
        }
        // (A third of it is taken from above.)
        let turn = |used: u64| {
            // SAFETY: as above.
            unsafe {
                (0..6).for_each(|i| ((base + rva::FRAME_HEAPS) as *mut u64).add(i).write((i as u64 * (8192 - used)) << 42 | 2 * used * i as u64 * 1024));
                stock.heaps();
            }
        };
        turn(3);
        turn(1);
        stock.page(Duration::from_micros(20));
        stock.page(Duration::from_millis(2));
        // SAFETY: as above.
        let line = || unsafe { stock.line() };
        let heaps = "9 of 8192, 18 of 16384, 27 of 24576, 36 of 32768, 45 of 40960";
        assert_eq!(line(), format!("the engine's sizes: 2 pages of the frames' memory taken since the last line, in 2.0 ms (1 waited for, the longest 2.0 ms); the most of the frame heaps, in KiB: {heaps}; they begin at 0x1000..0x1000, 0x2000..0x2000, 0x3000..0x3000, 0x4000..0x4000, 0x5000..0x5000"));
        assert!(line().contains(": 0 pages of the frames' memory taken since the last line, in 0.0 ms (0 waited for, the longest 0.0 ms)"));
        // (Heap 5 begins last and is the longest: what lies behind all of the others is in it.)
        // SAFETY: as above.
        let name = |at: usize| unsafe { stock.name(at) };
        assert_eq!((name(0x1005), name(0x5000 + (40959 << 10)), name(0x5000 + (40960 << 10))), ("heap 1, 0 at 0x5".into(), "heap 5, 0 at 0x27ffc00".into(), "0x2805000".into()));
    }
}
