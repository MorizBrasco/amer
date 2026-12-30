//! Which of the engine's persistent places show the view of another (`docs/PC_RENDER.md`, "Copies of records").
//!
//! A persistent place has its view in the slot with its own number: programs find such numbers in the game's data and ask the heap with them.
//! What lies in a ready table is as a rule a copy of another place's record. Such a place names the other's slot, and the view is made once.
//!
//! For the console a copy goes on showing what it showed, whatever becomes of its original. So a place borrows a slot only while the view there
//! is made from the very words it holds ([`Places::borrow`]): the engine has places it writes one view after the other into, for nothing but to
//! copy each away, and says nothing of those. And when a place gets other words, all that borrowed its slot are given views of their own before
//! anything is written there ([`Places::written`]). Nobody borrows from a place that has just changed: it may do so in every frame.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Mutex, MutexGuard};

use super::fast::Map;

/// Frames for which nobody borrows from a place that has got other words.
const RESTLESS: u32 = 120;

const SHARDS: usize = 64;

pub(crate) struct Places {
    /// The sum of the words each place's own view is made from (0: it has none).
    from: Box<[AtomicU64]>,
    /// Of a place that borrows a slot: its number and one (0: the place names its own).
    of: Box<[AtomicU32]>,
    /// The frame in which a place got other words than it had (0: never).
    changed: Box<[AtomicU32]>,
    /// Who borrows the slot of which place. `from` and `of` change under the lock of the lender's shard.
    lent: Box<[Mutex<Map<u32, Vec<u32>>>]>,
    /// Whoever writes a view of its own for a place that may borrow, or its words, holds its lock. (Taken before the one above.)
    making: Box<[Mutex<()>]>,
    frame: AtomicU32,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Places {
    pub(crate) fn new(count: u32) -> Places {
        Places {
            from: (0..count).map(|_| AtomicU64::new(0)).collect(),
            of: (0..count).map(|_| AtomicU32::new(0)).collect(),
            changed: (0..count).map(|_| AtomicU32::new(0)).collect(),
            lent: (0..SHARDS).map(|_| Mutex::default()).collect(),
            making: (0..SHARDS).map(|_| Mutex::default()).collect(),
            frame: AtomicU32::new(1),
        }
    }

    /// The slot with the view of `place`.
    #[inline]
    pub(crate) fn of(&self, place: u32) -> u32 {
        match self.of.get(place as usize).map_or(0, |s| s.load(Acquire)) {
            0 => place,
            other => other - 1,
        }
    }

    /// Nobody else writes a view or words for `place` until this is dropped.
    pub(crate) fn making(&self, place: u32) -> MutexGuard<'_, ()> {
        lock(&self.making[place as usize % SHARDS])
    }

    fn lent(&self, lender: u32) -> MutexGuard<'_, Map<u32, Vec<u32>>> {
        lock(&self.lent[lender as usize % SHARDS])
    }

    /// `place` holds words with this sum, a copy of what was once written to `lender`: it borrows that one's slot, if the view there is made
    /// from the same. `None`: it needs a view of its own. `Some(true)`: it borrows anew.
    pub(crate) fn borrow(&self, place: u32, lender: u32, sum: u64) -> Option<bool> {
        let (from, of) = (self.from.get(lender as usize)?, &self.of[place as usize]);
        let changed = self.changed[lender as usize].load(Relaxed);
        if place == lender || sum == 0 || from.load(Acquire) != sum || changed != 0 && self.frame.load(Relaxed) - changed < RESTLESS {
            return None;
        }
        if of.load(Relaxed) == lender + 1 {
            return Some(false);
        }
        {
            let mut lent = self.lent(lender);
            // (Its writer may just have had the lock.)
            if from.load(Relaxed) != sum {
                return None;
            }
            lent.entry(lender).or_default().push(place);
            let before = of.swap(lender + 1, Release);
            drop(lent);
            self.give_back(place, before);
        }
        Some(true)
    }

    /// `place` borrowed from this one (and one more; 0: from none).
    fn give_back(&self, place: u32, before: u32) {
        if let Some(lender) = before.checked_sub(1) {
            let mut lent = self.lent(lender);
            if let Some(all) = lent.get_mut(&lender) {
                if let Some(i) = all.iter().position(|&p| p == place) {
                    all.swap_remove(i);
                }
                if all.is_empty() {
                    lent.remove(&lender);
                }
            }
        }
    }

    /// `place` names its own slot from now on.
    pub(crate) fn own(&self, place: u32) {
        let before = self.of[place as usize].swap(0, Release);
        self.give_back(place, before);
    }

    /// Who borrows the slot of `lender`.
    pub(crate) fn borrowers(&self, lender: u32) -> Vec<u32> {
        self.lent(lender).get(&lender).cloned().unwrap_or_default()
    }

    /// The view of `place` is made from words with this sum from now on (0: it has none any more). Gives the places that borrow its slot and hold
    /// other words: they need views of their own before it is written over.
    #[must_use]
    pub(crate) fn written(&self, place: u32, sum: u64) -> Vec<u32> {
        let from = &self.from[place as usize];
        if from.load(Relaxed) == sum {
            // (The same words again: what stands behind them is new, and that to all who hold them.)
            return Vec::new();
        }
        let mut lent = self.lent(place);
        if from.swap(sum, Release) != 0 {
            self.changed[place as usize].store(self.frame.load(Relaxed), Relaxed);
        }
        lent.remove(&place).unwrap_or_default()
    }

    pub(crate) fn frame(&self) {
        self.frame.fetch_add(1, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_borrows_only_what_it_holds_a_copy_of() {
        let p = Places::new(16);
        // Nothing is known of a place nobody spoke of, whatever words it once had.
        assert_eq!((p.borrow(5, 0, 11), p.of(5)), (None, 5));
        assert!(p.written(0, 11).is_empty());
        assert_eq!((p.borrow(5, 0, 11), p.borrow(5, 0, 11), p.of(5)), (Some(true), Some(false), 0));
        assert_eq!((p.borrow(6, 0, 11), p.borrow(7, 0, 12), p.borrow(0, 0, 11)), (Some(true), None, None));
        // The same words anew are new to all of them; others are not.
        assert!(p.written(0, 11).is_empty());
        let mut before = p.written(0, 12);
        before.sort_unstable();
        assert_eq!(before, [5, 6]);
        before.iter().for_each(|&place| p.own(place));
        assert_eq!([p.of(5), p.of(6)], [5, 6]);
        // It has changed: for a while everybody makes his own.
        assert_eq!(p.borrow(5, 0, 12), None);
        (0..RESTLESS).for_each(|_| p.frame());
        assert_eq!((p.borrow(5, 0, 12), p.of(5)), (Some(true), 0));
        // From one to another, and back to its own.
        assert!(p.written(1, 21).is_empty());
        assert_eq!((p.borrow(5, 1, 21), p.of(5)), (Some(true), 1));
        assert!(p.written(0, 13).is_empty());
        p.own(5);
        p.own(5);
        assert!(p.written(1, 0).is_empty() && p.of(5) == 5);
        assert_eq!(p.borrow(5, 1, 0), None, "it has changed to nothing");
    }

    /// Lenders that change, and places that copy from them: at the end everybody shows the words he holds.
    #[test]
    fn threads_leave_nobody_with_anothers_view() {
        let p = Places::new(4096);
        // What each place's slot shows, and what each place holds.
        let numbers = || (0..4096).map(|_| AtomicU64::new(0)).collect::<Vec<_>>();
        let (shows, holds) = (numbers(), numbers());
        let own = |place: u32| {
            p.own(place);
            shows[place as usize].store(holds[place as usize].load(Relaxed), Relaxed);
        };
        std::thread::scope(|s| {
            for t in 0..2u32 {
                let (p, own, shows, holds) = (&p, &own, &shows, &holds);
                s.spawn(move || {
                    for n in 1..30_000u64 {
                        let (place, sum) = (t * 100 + (n % 20) as u32, u64::from(t + 1) << 32 | n / 60);
                        for copy in p.written(place, sum) {
                            let _making = p.making(copy);
                            own(copy);
                        }
                        holds[place as usize].store(sum, Relaxed);
                        shows[place as usize].store(sum, Release);
                    }
                });
            }
            for t in 0..2u32 {
                let (p, own, holds) = (&p, &own, &holds);
                s.spawn(move || {
                    for n in 0..60_000u32 {
                        let (place, lender) = (1000 + t * 500 + n % 90, n / 7 % 2 * 100 + n % 20);
                        let sum = p.from[lender as usize].load(Acquire);
                        let _making = p.making(place);
                        holds[place as usize].store(sum, Relaxed);
                        if p.borrow(place, lender, sum).is_none() {
                            own(place);
                        }
                    }
                });
            }
            s.spawn(|| (0..200_000).for_each(|_| p.frame()));
        });
        for place in 0..4096u32 {
            assert_eq!(shows[p.of(place) as usize].load(Relaxed), holds[place as usize].load(Relaxed), "place {place}");
        }
        let lent: usize = p.lent.iter().map(|l| lock(l).values().map(Vec::len).sum::<usize>()).sum();
        assert_eq!(lent, (0..4096).filter(|&place| p.of(place) != place).count());
    }
}
