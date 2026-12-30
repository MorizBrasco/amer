//! The places of single views the engine gives back ("Views" in docs/PC_RENDER.md).
//!
//! The engine keeps a pool of places for single views, chained by number: the first word of a free one's record names the next. Its function for
//! giving one back puts it in front, and the next view that is made gets it. That does no harm on the console, where the card is a frame behind
//! at most. Here it is up to two, and lists still being recorded may name the place too: a view written there now would be read by all of them.
//! So a place goes back once no list reads what it showed, as a view that is written over is kept ([`FRAMES`]).
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};

use super::views::FRAMES;
use crate::title::get;

/// Places held at the most. The engine's pool has 327,680 of them, and nobody who takes one looks whether there is any.
const MOST: usize = 100_000;

pub(super) struct GivenBack {
    /// The engine's variables: its pool (+0x30: the bytes of a record), the first record, and which one is free next below a count of the changes.
    pool: usize,
    /// Since which frame, and the record.
    held: Mutex<VecDeque<(u64, u64)>>,
    given: AtomicU64,
    most: AtomicU64,
    early: AtomicU64,
}

impl GivenBack {
    pub(super) fn new(pool: usize) -> GivenBack {
        GivenBack { pool, held: Mutex::default(), given: AtomicU64::new(0), most: AtomicU64::new(0), early: AtomicU64::new(0) }
    }

    fn held(&self) -> MutexGuard<'_, VecDeque<(u64, u64)>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The engine gives back the place of `record` in frame `now`.
    ///
    /// # Safety
    /// The engine's pool is set up, and handed the place out; its owner is done with it.
    pub(super) unsafe fn give(&self, now: u64, record: u64) {
        self.given.fetch_add(1, Relaxed);
        let early = {
            let mut held = self.held();
            held.push_back((now, record));
            self.most.fetch_max(held.len() as u64, Relaxed);
            if held.len() > MOST { held.pop_front() } else { None }
        };
        if let Some((_, record)) = early {
            self.early.fetch_add(1, Relaxed);
            // SAFETY: the caller's.
            unsafe { self.push(&[record]) };
        }
    }

    /// Frame `now` has begun: those nobody reads any more go back, after `gone` was called for each.
    ///
    /// # Safety
    /// As [`Self::give`].
    pub(super) unsafe fn frame(&self, now: u64, gone: impl FnMut(u64)) {
        let mut done = Vec::new();
        {
            let mut held = self.held();
            while held.front().is_some_and(|(since, _)| since + FRAMES <= now) {
                done.extend(held.pop_front().map(|(_, record)| record));
            }
        }
        done.iter().copied().for_each(gone);
        // SAFETY: the caller's.
        unsafe { self.push(&done) };
    }

    /// Puts places in front of the pool, all with one change of it.
    ///
    /// # Safety
    /// As [`Self::give`], for each; none is there twice.
    unsafe fn push(&self, records: &[u64]) {
        let (Some(&front), Some(&last)) = (records.first(), records.last()) else { return };
        // SAFETY: the caller's: the engine's variables, and records that are nobody's but ours until the change below.
        unsafe {
            let (step, first) = (get::<u64>(get::<usize>(self.pool) + 0x30), get::<u64>(self.pool + 8));
            let number = |record: u64| ((record - first) / step) as u32;
            let names = |record: u64, next: u32| (record as *mut u32).write_volatile(next);
            records.windows(2).for_each(|two| names(two[0], number(two[1])));
            let free = &*((self.pool + 16) as *const AtomicU64);
            let mut was = free.load(Acquire);
            loop {
                names(last, was as u32);
                let now = ((was >> 32) + 1) << 32 | u64::from(number(front));
                match free.compare_exchange_weak(was, now, AcqRel, Acquire) {
                    Ok(_) => return,
                    Err(other) => was = other,
                }
            }
        }
    }

    pub(super) fn line(&self) -> String {
        format!(
            "places of single views: {} given back, {} held until no list reads them ({} at the most), {} went back early",
            self.given.load(Relaxed),
            self.held().len(),
            self.most.load(Relaxed),
            self.early.load(Relaxed)
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    const NONE: u32 = u32::MAX;
    const RECORD: usize = 4;

    /// A pool as the engine sets it up: every place names the next, the last one none.
    struct Pool {
        /// The pool's object, then its three variables.
        words: Box<[u64; 16]>,
        records: Box<[u64]>,
    }
    impl Pool {
        fn new(places: u32) -> Pool {
            let mut records = vec![0u64; RECORD * places as usize].into_boxed_slice();
            for n in 0..places {
                records[RECORD * n as usize] = u64::from(if n + 1 == places { NONE } else { n + 1 });
            }
            let mut words = Box::new([0u64; 16]);
            words[6] = 8 * RECORD as u64;
            (words[8], words[9]) = (words.as_ptr() as u64, records.as_ptr() as u64);
            Pool { words, records }
        }
        fn at(&self) -> usize {
            &raw const self.words[8] as usize
        }
        fn free(&self) -> &AtomicU64 {
            // SAFETY: a word of the test's, changed only this way.
            unsafe { &*((self.at() + 16) as *const AtomicU64) }
        }
        fn record(&self, n: u32) -> u64 {
            self.records.as_ptr() as u64 + 32 * u64::from(n)
        }
        /// The engine's function that takes one, instruction for instruction.
        fn take(&self) -> Option<u64> {
            let mut was = self.free().load(Acquire);
            loop {
                if was as u32 == NONE {
                    return None;
                }
                let record = self.record(was as u32);
                // SAFETY: a record of the test's.
                let next = unsafe { (record as *const u32).read_volatile() };
                match self.free().compare_exchange(was, was & !0xffff_ffff | u64::from(next), AcqRel, Acquire) {
                    Ok(_) => return Some(record),
                    Err(other) => was = other,
                }
            }
        }
    }

    #[test]
    fn places_go_back_when_no_list_can_read_them() {
        let pool = Pool::new(8);
        let back = GivenBack::new(pool.at());
        let taken: Vec<u64> = (0..5).map(|_| pool.take().unwrap()).collect();
        assert_eq!(taken, (0..5).map(|n| pool.record(n)).collect::<Vec<_>>());
        // SAFETY: places of the test's pool, each given back once.
        unsafe {
            back.give(10, taken[1]);
            back.give(10, taken[3]);
            back.give(11, taken[0]);
            let changes = pool.free().load(Relaxed) >> 32;
            back.frame(9 + FRAMES, |_| panic!("too early"));
            assert_eq!(pool.free().load(Relaxed) >> 32, changes, "the pool is as it was");
            let mut gone = Vec::new();
            back.frame(10 + FRAMES, |r| gone.push(r));
            assert_eq!((gone, pool.free().load(Relaxed) >> 32), (vec![taken[1], taken[3]], changes + 1));
            assert_eq!([pool.take(), pool.take(), pool.take()], [Some(taken[1]), Some(taken[3]), Some(pool.record(5))]);
            back.frame(11 + FRAMES, |_| ());
            // An empty pool, and one that gets its first place back.
            assert_eq!([pool.take(), pool.take(), pool.take(), pool.take()], [Some(taken[0]), Some(pool.record(6)), Some(pool.record(7)), None]);
            back.give(20, taken[2]);
            back.frame(20 + FRAMES, |_| ());
            assert_eq!([pool.take(), pool.take()], [Some(taken[2]), None]);
        }
        assert_eq!(back.line(), "places of single views: 4 given back, 0 held until no list reads them (3 at the most), 0 went back early");
    }

    /// While others take and give, no place has two owners and none is lost; and the pool does not run dry however long no frame ends.
    #[test]
    fn no_place_is_lost_or_handed_out_twice() {
        const PLACES: u32 = 4_000;
        let pool = Pool::new(PLACES);
        let back = GivenBack::new(pool.at());
        let owned: Vec<AtomicBool> = (0..PLACES).map(|_| AtomicBool::new(false)).collect();
        let number = |record: u64| ((record - pool.record(0)) / 32) as usize;
        let (now, busy) = (AtomicU64::new(0), AtomicU64::new(4));
        // (The pool's words are plain memory to the compiler; the threads touch them as the engine's do.)
        struct Shared<'a>(&'a Pool);
        // SAFETY: as above.
        unsafe impl Sync for Shared<'_> {}
        let shared = Shared(&pool);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let all = &shared;
                    let mut mine = VecDeque::new();
                    for _ in 0..60_000 {
                        if let Some(record) = all.0.take() {
                            assert!(!owned[number(record)].swap(true, AcqRel), "it has an owner");
                            mine.push_back(record);
                        }
                        if mine.len() > 50 {
                            let record = mine.pop_front().unwrap();
                            assert!(owned[number(record)].swap(false, AcqRel));
                            // SAFETY: a place of the pool's that was this thread's.
                            unsafe { back.give(now.load(Relaxed), record) };
                        }
                    }
                    for record in mine {
                        owned[number(record)].store(false, Relaxed);
                        // SAFETY: as above.
                        unsafe { back.give(now.load(Relaxed), record) };
                    }
                    busy.fetch_sub(1, Relaxed);
                });
            }
            s.spawn(|| {
                while busy.load(Relaxed) != 0 {
                    // SAFETY: as above.
                    unsafe { back.frame(now.fetch_add(1, Relaxed) + 1, |r| assert!(!owned[number(r)].load(Acquire))) };
                }
            });
        });
        // SAFETY: as above.
        unsafe { back.frame(u64::MAX, |_| ()) };
        let mut all: Vec<usize> = std::iter::from_fn(|| pool.take()).map(number).collect();
        all.sort_unstable();
        assert_eq!(all, (0..PLACES as usize).collect::<Vec<_>>());
        println!("{}", back.line());

        let pool = Pool::new(MOST as u32 + 10);
        let back = GivenBack::new(pool.at());
        for _ in 0..3 * MOST {
            // SAFETY: as above.
            unsafe { back.give(0, pool.take().expect("a place is left")) };
        }
        assert_eq!(back.early.load(Relaxed), 2 * MOST as u64);
    }
}
