//! 12-20 (N4 step 5, `LARP_NATIVE_POOLTABLES=1`). The per-frame ring of
//! descriptor slots in the shader-visible view heap that the transient pool's
//! tables are copied into when a draw binds one.
//!
//! The pool's tables are made at fill time in a CPU-only staging heap, which
//! has no ceiling; a shader-visible heap has one (1,000,000). So, as any PC
//! renderer does, a draw copies the slots of the table it binds into a ring
//! region of the visible heap and points the table's base at the copy. This
//! file is only the book-keeping of that ring (no device in it, so it is
//! tested here): where a copy goes, when a place may be used again, and which
//! tables were copied already this frame.
//!
//! Places are handed out in order and given back in order, as a ring needs.
//! A frame's places are a generation. Each command list that points at a
//! place holds the generation's [`Lease`] until the list is reset, which the
//! host does only after the list's submission has finished on the card. A
//! generation is given back when its frame is over and no list holds its
//! lease, so a place a list in flight uses is never copied over.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

/// Held by every list that reads a place of a generation.
pub(crate) struct Lease(());

impl Lease {
    pub(crate) fn new() -> Self {
        Self(())
    }
}

/// One frame's places: they begin at `start` and run `len` slots in ring
/// order (the slots skipped at the end, on a wrap, are counted in `len`).
struct Gen {
    frame: u64,
    start: u32,
    len: u32,
    lease: Arc<Lease>,
    /// Resources of direct fills stay alive even after the pool address
    /// has been mapped to a different table.
    direct: Vec<Arc<dyn Send + Sync>>,
}

/// A table copied this frame: where its copy is, and the stamp of the staging
/// slots when it was copied.
#[derive(Clone, Copy)]
struct Made {
    at: u32,
    stamp: u64,
}

/// What the ring did since the last report, and where it stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Report {
    /// Tables copied into the ring, and the slots in them.
    pub(crate) tables: u64,
    pub(crate) slots: u64,
    pub(crate) filled: u64,
    pub(crate) filled_slots: u64,
    pub(crate) fill_full: u64,
    /// Binds that found the table's copy of this frame already made.
    pub(crate) hits: u64,
    /// Binds that found no room (the draw is left to the old path).
    pub(crate) full: u64,
    /// Slots skipped at the end of the ring for a table that would not fit there.
    pub(crate) skipped: u64,
    /// Slots in use now (copies of frames not given back yet), the most in
    /// use since the last report, and the ring's size.
    pub(crate) used: u32,
    pub(crate) high: u32,
    pub(crate) size: u32,
}

struct State {
    head: u32,
    used: u32,
    gens: VecDeque<Gen>,
    /// By (first staging slot, slots): valid for the current generation only.
    copies: HashMap<(u32, u32), Made>,
    report: Report,
    /// The most slots in use at once since the start (a report does not reset it).
    peak: u32,
}

/// The ring of `size` slots.
pub(crate) struct Ring {
    size: u32,
    state: Mutex<State>,
}

impl Ring {
    pub(crate) fn new(size: u32) -> Self {
        let report = Report { size, ..Report::default() };
        Self { size, state: Mutex::new(State { head: 0, used: 0, gens: VecDeque::new(), copies: HashMap::new(), report, peak: 0 }) }
    }

    pub(crate) fn size(&self) -> u32 {
        self.size
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The place of a copy of `count` staging slots from `first`, for a draw
    /// recorded in frame `frame`, and the lease the list must hold: the copy
    /// of this frame if there is one that is still current (`current(stamp)`
    /// says whether the slots are as they were at `stamp`), else a new place,
    /// filled by `copy(place)` while the ring is held so no other list can
    /// read the place before it holds the table. `now` is the stamp to
    /// remember for a new copy. None when no room is left (counted).
    pub(crate) fn place(
        &self,
        frame: u64,
        first: u32,
        count: u32,
        now: u64,
        current: impl FnOnce(u64) -> bool,
        copy: impl FnOnce(u32),
    ) -> Option<(u32, Arc<Lease>)> {
        let key = (first, count);
        let (at, lease) = {
            let mut guard = self.state();
            let s = &mut *guard;
            s.begin(frame, self.size);
            let found = s.copies.get(&key).copied();
            if let Some(found) = found
                && current(found.stamp)
            {
                s.report.hits += 1;
                return Some((found.at, s.lease()));
            }
            let Some((at, skipped)) = s.take(count, self.size) else {
                s.report.full += 1;
                return None;
            };
            s.report.tables += 1;
            s.report.slots += u64::from(count);
            s.report.skipped += u64::from(skipped);
            // 12-21 (perf8). The place's generation is leased before the ring is
            // let go: it cannot be reclaimed while the copy below runs.
            (at, s.lease())
        };
        // 12-21 (perf8). The copy runs without the ring's lock (eight workers bind
        // ~32k tables a frame through here). The place is entered for others only
        // once it is filled; two lists that miss the same table at once each make
        // a copy (more ring used, never a place read before it is filled).
        copy(at);
        let mut s = self.state();
        // Entered only while its generation is still the current one (copies of
        // an older frame are no copies for this one).
        if s.gens.back().is_some_and(|g| g.frame == frame && Arc::ptr_eq(&g.lease, &lease)) {
            s.copies.insert(key, Made { at, stamp: now });
        }
        Some((at, lease))
    }

    /// A direct fill has no staged source or stamp. Never enter it in
    /// `copies`, where a later staged bind could otherwise find it.
    pub(super) fn fill<T: Send + Sync + 'static>(
        &self, frame: u64, count: u32, write: impl FnOnce(u32, &Arc<Lease>) -> Arc<T>,
    ) -> Option<Arc<T>> {
        let mut s = self.state();
        s.begin(frame, self.size);
        let Some((at, skipped)) = s.take(count, self.size) else {
            s.report.fill_full += 1;
            return None;
        };
        let current = s.gens.back_mut().expect("a generation is open");
        let block = write(at, &current.lease);
        current.direct.push(block.clone());
        s.report.filled += 1;
        s.report.filled_slots += u64::from(count);
        s.report.skipped += u64::from(skipped);
        Some(block)
    }

    /// What the ring did since the last call, zeroed; and where it stands.
    pub(crate) fn take_report(&self) -> Report {
        let mut s = self.state();
        let out = Report { used: s.used, ..s.report };
        s.report = Report { size: self.size, high: s.used, ..Report::default() };
        out
    }

    /// 12-20 (ringtwins). Where the ring stands, without a report's reset: the
    /// slots in use now, the most in use at once since the start, and the size.
    pub(crate) fn standing(&self) -> (u32, u32, u32) {
        let s = self.state();
        (s.used, s.peak, self.size)
    }

    /// Whether any slot is in use (test).
    #[cfg(test)]
    fn used(&self) -> u32 {
        self.state().used
    }
}

impl State {
    fn lease(&self) -> Arc<Lease> {
        self.gens.back().map(|g| g.lease.clone()).expect("a generation is open")
    }

    /// Opens the generation of `frame` if it is not the current one, and gives
    /// back the generations that are over.
    fn begin(&mut self, frame: u64, size: u32) {
        if self.gens.back().is_none_or(|g| g.frame != frame) {
            // What was copied in another frame is no copy for this one.
            self.copies.clear();
            self.gens.push_back(Gen { frame, start: self.head, len: 0, lease: Arc::new(Lease::new()), direct: Vec::new() });
        }
        // The current generation (the last) is never given back. An older one
        // goes when no list holds its lease: the ring's own reference is the one.
        while self.gens.len() > 1 && self.gens.front().is_some_and(|g| Arc::strong_count(&g.lease) == 1) {
            let mut gone = self.gens.pop_front().expect("one to give back");
            // A direct fill's address mapping has a weak lease. A draw
            // upgrading it wins the race or sees an expired mapping.
            if let Err(lease) = Arc::try_unwrap(gone.lease) {
                gone.lease = lease;
                self.gens.push_front(gone);
                break;
            }
            self.used -= gone.len;
        }
        if self.used == 0 {
            // Nothing in use: start again at the front, where most room is.
            self.head = 0;
            if let Some(g) = self.gens.back_mut() {
                g.start = 0;
            }
        }
        debug_assert!(self.used <= size);
    }

    /// `count` slots in a row, in ring order after the last taken: the place,
    /// and the slots skipped at the end of the ring to get it.
    fn take(&mut self, count: u32, size: u32) -> Option<(u32, u32)> {
        if count == 0 || count > size.saturating_sub(self.used) {
            return None;
        }
        let tail = self.gens.front().map_or(self.head, |g| g.start);
        let (at, skipped) = if self.used == 0 {
            (0, 0)
        } else if self.head > tail {
            if count <= size - self.head {
                (self.head, 0)
            } else if count <= tail {
                (0, size - self.head)
            } else {
                return None;
            }
        } else if self.head < tail && count <= tail - self.head {
            (self.head, 0)
        } else {
            return None;
        };
        self.head = (at + count) % size;
        let taken = skipped + count;
        self.used += taken;
        self.report.high = self.report.high.max(self.used);
        self.peak = self.peak.max(self.used);
        if let Some(g) = self.gens.back_mut() {
            g.len += taken;
        }
        Some((at, skipped))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_fills_hold_the_snapshot_and_never_alias_a_staged_copy() {
        let ring = Ring::new(8);
        let image = Arc::new(123);
        let mut address = std::sync::Weak::new();
        let _ = ring.fill(1, 4, |at, lease| {
            assert_eq!(at, 0);
            address = Arc::downgrade(lease);
            image.clone()
        });
        let list = address.upgrade().unwrap();
        assert_eq!(Arc::strong_count(&image), 2);
        assert_eq!(bind(&ring, 1, 0, 4).unwrap().0, 4);
        assert!(ring.fill(2, 1, |_, _| Arc::new(0)).is_none());
        drop(list);
        assert_eq!(bind(&ring, 2, 0, 4).unwrap().0, 0);
        assert!(address.upgrade().is_none());
        assert_eq!(Arc::strong_count(&image), 1);
        let r = ring.take_report();
        assert_eq!((r.filled, r.filled_slots, r.fill_full), (1, 4, 1));
    }

    /// A table at staging slot `first` of `count` slots, never changed.
    fn bind(ring: &Ring, frame: u64, first: u32, count: u32) -> Option<(u32, Arc<Lease>)> {
        ring.place(frame, first, count, 1, |_| true, |_| {})
    }

    #[test]
    fn places_follow_one_another_and_a_table_is_copied_once_a_frame() {
        let ring = Ring::new(100);
        let mut copies = 0;
        let mut ask = |first, count| {
            ring.place(7, first, count, 1, |_| true, |_| copies += 1).map(|(at, _)| at)
        };
        assert_eq!(ask(500, 10), Some(0));
        assert_eq!(ask(900, 4), Some(10));
        // Asked again, many draws over: the same place, no new copy.
        assert_eq!(ask(500, 10), Some(0));
        assert_eq!(ask(500, 10), Some(0));
        // The same slots as a table of another length are another table.
        assert_eq!(ask(500, 3), Some(14));
        assert_eq!(copies, 3);
        let report = ring.take_report();
        assert_eq!((report.tables, report.slots, report.hits, report.full), (3, 17, 2, 0));
        assert_eq!((report.used, report.high, report.size), (17, 17, 100));
        // Counted since the last report: the high-water starts again at the use.
        assert_eq!(ring.take_report(), Report { used: 17, high: 17, size: 100, ..Report::default() });
    }

    #[test]
    fn a_table_changed_since_its_copy_is_copied_again() {
        let ring = Ring::new(100);
        let first = ring.place(1, 40, 5, 10, |_| true, |_| {}).unwrap().0;
        // The slots were written at stamp 11: the copy (stamp 10) is not current.
        let again = ring.place(1, 40, 5, 12, |stamp| stamp >= 11, |_| {}).unwrap().0;
        assert_ne!(first, again);
        // The new copy is the one found now, made at stamp 12.
        assert_eq!(ring.place(1, 40, 5, 13, |stamp| stamp >= 11, |_| panic!("copied again")).unwrap().0, again);
    }

    #[test]
    fn a_copy_of_an_earlier_frame_is_not_used_in_the_next() {
        let ring = Ring::new(100);
        let copies = std::cell::Cell::new(0);
        let ask = |frame| ring.place(frame, 40, 5, 1, |_| true, |_| copies.set(copies.get() + 1)).unwrap();
        // The first frame's lease is held (a list still reads it), so the second
        // frame's copy lands after it: the table is copied again, not found.
        let (a, held) = ask(1);
        let (b, _) = ask(2);
        assert_ne!(a, b);
        assert_eq!(copies.get(), 2);
        assert_eq!(ring.used(), 10);
        // Asked again in the same frame, it is found.
        assert_eq!(ask(2).0, b);
        assert_eq!(copies.get(), 2);
        drop(held);
        // With nothing held, the ring starts over, and a new frame still copies.
        let (c, _) = ask(3);
        assert_eq!(copies.get(), 3);
        assert_eq!(c, 0);
    }

    #[test]
    fn a_frame_gives_its_places_back_once_no_list_holds_them() {
        let ring = Ring::new(30);
        let (_, held) = bind(&ring, 1, 0, 10).unwrap();
        bind(&ring, 1, 100, 10).unwrap();
        // Frame 2 begins: frame 1 is over but a list still reads it.
        assert_eq!(bind(&ring, 2, 200, 10).map(|p| p.0), Some(20));
        assert_eq!(ring.used(), 30);
        // The ring is full: no place, and it is counted.
        assert!(bind(&ring, 2, 300, 1).is_none());
        // The list is reset, which the host does after its submission finished.
        drop(held);
        assert_eq!(ring.used(), 30, "given back when next asked, not before");
        assert_eq!(bind(&ring, 2, 300, 1).map(|p| p.0), Some(0));
        assert_eq!(ring.used(), 11);
        let report = ring.take_report();
        assert_eq!((report.full, report.high, report.used), (1, 30, 11));
    }

    #[test]
    fn a_place_a_list_in_flight_reads_is_never_taken_again() {
        let ring = Ring::new(20);
        let (at, lease) = bind(&ring, 1, 0, 8).unwrap();
        for frame in 2..50 {
            let Some((place, _)) = bind(&ring, frame, 1000 + frame as u32, 8) else { continue };
            // Frame 1's list still holds its lease: nothing of frame 1 goes back.
            assert!(place >= at + 8 || place + 8 <= at, "frame {frame} took {place} over {at}");
        }
        assert_eq!(Arc::strong_count(&lease), 2);
    }

    #[test]
    fn the_ring_wraps_and_a_table_is_never_split() {
        let ring = Ring::new(10);
        let (_, first) = bind(&ring, 1, 0, 6).unwrap();
        // 4 slots are left at the end; a table of 5 does not fit there and not at the front.
        assert!(bind(&ring, 1, 1, 5).is_none());
        let (_, second) = bind(&ring, 2, 2, 3).unwrap();
        drop(first);
        // Frame 3: frame 1 goes back (6 slots at the front); the end holds 1 slot after
        // the 3 of frame 2, so a table of 5 is placed at the front, 1 slot skipped.
        // (frame 2's 3 slots are at 6..9, the head is 9.)
        let (at, third) = bind(&ring, 3, 3, 5).unwrap();
        assert_eq!(at, 0);
        let report = ring.take_report();
        assert_eq!(report.skipped, 1);
        assert_eq!(report.used, 3 + 1 + 5);
        drop(second);
        // Frame 4 gives frame 2 back, and frame 3's skipped slot goes with the frame 3 slots.
        let (at, _) = bind(&ring, 4, 4, 4).unwrap();
        assert_eq!(at, 5);
        assert_eq!(ring.used(), 5 + 1 + 4);
        drop(third);
    }

    // 12-20 (ringtwins). The twin region has a place for each ring slot, so the ring's
    // standing (not reset by a report) bounds the twin places in use.
    #[test]
    fn the_standing_keeps_its_peak_across_reports() {
        let ring = Ring::new(40);
        let (_, held) = bind(&ring, 1, 0, 25).unwrap();
        assert_eq!(ring.standing(), (25, 25, 40));
        ring.take_report();
        drop(held);
        // Frame 2 gives frame 1 back; the peak stays, the use falls.
        bind(&ring, 2, 1, 5).unwrap();
        ring.take_report();
        assert_eq!(ring.standing(), (5, 25, 40));
    }

    #[test]
    fn an_empty_ring_starts_again_at_the_front() {
        let ring = Ring::new(10);
        let (_, a) = bind(&ring, 1, 0, 7).unwrap();
        drop(a);
        // Everything is back: a table of 9 fits, which it would not after the 7.
        assert_eq!(bind(&ring, 2, 1, 9).map(|p| p.0), Some(0));
    }

    #[test]
    fn a_table_that_cannot_ever_fit_or_is_empty_gets_no_place() {
        let ring = Ring::new(8);
        assert!(bind(&ring, 1, 0, 9).is_none());
        assert!(bind(&ring, 1, 0, 0).is_none());
        assert_eq!(ring.take_report().full, 2);
        // A ring of no slots (a heap with no pool) never places anything.
        assert!(bind(&Ring::new(0), 1, 0, 1).is_none());
    }

    #[test]
    fn the_copy_is_made_before_another_bind_can_find_its_place() {
        let ring = Ring::new(32);
        let seen = std::cell::Cell::new(None);
        ring.place(1, 5, 4, 1, |_| true, |at| seen.set(Some(at))).unwrap();
        assert_eq!(seen.get(), Some(0));
        // Frames far apart, the ring cycles many times, places always inside it.
        let mut held = VecDeque::new();
        for frame in 2..200u64 {
            let (at, lease) = bind(&ring, frame, 10, 5).unwrap();
            assert!(at + 5 <= 32);
            held.push_back(lease);
            // Two frames in flight at most.
            if held.len() > 2 {
                held.pop_front();
            }
        }
    }
}
