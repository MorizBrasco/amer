//! The frames' own data on its way to the card (`docs/PC_RENDER.md`, "The frame heaps").
//!
//! With every frame the engine counts on, starts a job, and a little later turns its frame heaps: its variables then name the memory of the
//! frame after. The job has the processor's caches written back over the heaps and the pools of lasting data, and then writes the count, for
//! which the card's queue waits before it draws with them. Where the heaps are the job reads as it comes to each, and nothing keeps the turn
//! from being first. On the console the job was over in time, for writing caches back is quick. Here the bytes are copied
//! ([`super::cached`]), and a job that came late or took long copied heaps that had just begun anew. The card drew with what was left there
//! of two or three frames before: skin that belonged to nobody's clothes, and numbers of descriptors that are none, which cost the device.
//!
//! So what is to be copied is written down as the engine counts, and a job takes the oldest frame that is left, whatever was turned since.
//! The counts reach the card in their order. And no heap is used again before its bytes are copied: a turn that would do that waits, or
//! copies them itself.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::engine::rva;

/// The heaps the processor reads too are the second to the fourth of the engine's six.
const FIRST: usize = 1;
const HEAPS: usize = 3;
/// Where one begins, and how many bytes of it are taken from below. (Who takes some from above says himself when they are done.)
type Heaps = [(usize, usize); HEAPS];

/// A frame whose data the card is to have.
struct Frame {
    count: u64,
    heaps: Heaps,
    since: Instant,
    taken: bool,
    over: bool,
}

impl Frame {
    /// What was added since belongs to it, as long as the heaps are where they were.
    fn grows(&mut self, now: &Heaps) {
        for (mine, now) in self.heaps.iter_mut().zip(now) {
            if mine.0 == now.0 {
                mine.1 = mine.1.max(now.1);
            }
        }
    }
}

/// Who copies a stretch of memory (address, bytes), and who tells the card's queue of a count.
pub(super) trait Card {
    fn copy(&self, at: usize, bytes: usize);
    fn told(&self, count: u64);
}

pub(super) struct Turns {
    base: usize,
    /// The oldest first. One leaves when it and all before it are over.
    frames: Mutex<VecDeque<Frame>>,
    ended: Condvar,
    /// Since the last line: frames; nanoseconds from the count to the job, and in it; the longest of both together; frames that were not
    /// over when the heaps turned; turns that had to wait, and how long.
    went: AtomicU64,
    before: AtomicU64,
    copying: AtomicU64,
    longest: AtomicU64,
    late: AtomicU64,
    held: AtomicU64,
    holding: AtomicU64,
}

/// A test's: so long a job sleeps before it begins (`LARP_PC_RENDER_LATE_FRAMES`, milliseconds).
fn asleep() -> Option<Duration> {
    static FOR: OnceLock<Option<Duration>> = OnceLock::new();
    *FOR.get_or_init(|| std::env::var("LARP_PC_RENDER_LATE_FRAMES").ok()?.trim().parse().ok().map(Duration::from_millis))
}

impl Turns {
    pub(super) fn new(base: usize) -> Turns {
        let none = || AtomicU64::new(0);
        Turns {
            base,
            frames: Mutex::default(),
            ended: Condvar::new(),
            went: none(),
            before: none(),
            copying: none(),
            longest: none(),
            late: none(),
            held: none(),
            holding: none(),
        }
    }

    fn frames(&self) -> MutexGuard<'_, VecDeque<Frame>> {
        self.frames.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The heaps as the engine's variables have them.
    ///
    /// # Safety
    /// The engine's image.
    unsafe fn now(&self) -> Heaps {
        std::array::from_fn(|i| {
            let i = i + FIRST;
            // SAFETY: the caller's: variables of the engine's that its threads change. (A turn changes the places first. So the bytes, read
            // before the place, are that place's.)
            unsafe {
                let bytes = AtomicU32::from_ptr((self.base + rva::FRAME_HEAPS + 8 * i) as *mut u32).load(Acquire);
                (AtomicUsize::from_ptr((self.base + rva::FRAME_HEAPS_AT + 8 * i) as *mut usize).load(Acquire), bytes as usize)
            }
        })
    }

    /// The engine counts on: with this number its queue waits for what is in the heaps now.
    ///
    /// # Safety
    /// As [`Self::now`].
    pub(super) unsafe fn counts(&self) {
        let mut frames = self.frames();
        // SAFETY: the caller's: the engine's count, which other threads of its read.
        let (count, heaps) = unsafe { (AtomicU64::from_ptr((self.base + rva::COUNT) as *mut u64).fetch_add(1, Release) + 1, self.now()) };
        frames.push_back(Frame { count, heaps, since: Instant::now(), taken: false, over: false });
    }

    /// The engine's job: the card gets the data of the oldest frame that nobody took. `false`: there is none left (a turn was first).
    ///
    /// # Safety
    /// As [`Self::now`].
    pub(super) unsafe fn job(&self, card: &impl Card) -> bool {
        if let Some(time) = asleep() {
            std::thread::sleep(time);
        }
        // SAFETY: the caller's.
        unsafe { self.next(card) }
    }

    /// # Safety
    /// As [`Self::now`].
    unsafe fn next(&self, card: &impl Card) -> bool {
        // SAFETY: the caller's; two more variables of the engine's, set once: the pools of lasting data and their bytes.
        let (now, lasting) = unsafe { (self.now(), crate::title::get::<[usize; 2]>(self.base + rva::LASTING)) };
        let (count, heaps, since) = {
            let mut frames = self.frames();
            let Some(f) = frames.iter_mut().find(|f| !f.taken) else { return false };
            f.taken = true;
            f.grows(&now);
            (f.count, f.heaps, f.since)
        };
        let began = Instant::now();
        for (at, bytes) in heaps.into_iter().chain([(lasting[0], lasting[1])]) {
            card.copy(at, bytes);
        }
        self.went.fetch_add(1, Relaxed);
        self.before.fetch_add((began - since).as_nanos() as u64, Relaxed);
        self.copying.fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        self.longest.fetch_max(since.elapsed().as_nanos() as u64, Relaxed);
        let mut frames = self.frames();
        frames.iter_mut().filter(|f| f.count == count).for_each(|f| f.over = true);
        let mut last = None;
        while frames.front().is_some_and(|f| f.over) {
            last = frames.pop_front().map(|f| f.count);
        }
        // (Before others may go on: a count never follows a higher one.)
        if let Some(last) = last {
            card.told(last);
        }
        drop(frames);
        self.ended.notify_all();
        true
    }

    /// The heaps are about to turn: no more is added to what they have.
    ///
    /// # Safety
    /// As [`Self::now`].
    pub(super) unsafe fn turning(&self) {
        // SAFETY: the caller's.
        let now = unsafe { self.now() };
        let mut frames = self.frames();
        self.late.fetch_add(frames.iter().filter(|f| !f.over).count() as u64, Relaxed);
        frames.iter_mut().filter(|f| !f.taken).for_each(|f| f.grows(&now));
    }

    /// The heaps have turned, and nobody writes to them yet: whatever is still to be copied from there is, before this returns.
    ///
    /// # Safety
    /// As [`Self::now`].
    pub(super) unsafe fn turned(&self, card: &impl Card) {
        // SAFETY: the caller's.
        let now = unsafe { self.now() };
        let there = |f: &Frame| !f.over && f.heaps.iter().zip(&now).any(|(mine, now)| mine.0 == now.0);
        let mut since = None;
        loop {
            let frames = self.frames();
            if !frames.iter().any(there) {
                break;
            }
            since.get_or_insert_with(Instant::now);
            if frames.iter().any(|f| !f.taken) {
                drop(frames);
                // SAFETY: the caller's.
                unsafe { self.next(card) };
            } else {
                // (The time is only for a thread that was lost on the way: it is looked again.)
                drop(self.ended.wait_timeout(frames, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()));
            }
        }
        if let Some(since) = since {
            self.held.fetch_add(1, Relaxed);
            self.holding.fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
        }
    }

    pub(super) fn line(&self) -> String {
        let all = [&self.went, &self.before, &self.copying, &self.longest, &self.late, &self.held, &self.holding];
        let [went, before, copying, longest, late, held, holding] = all.map(|c| c.swap(0, Relaxed));
        let ms = |ns: u64, of: u64| ns as f64 / 1e6 / of.max(1) as f64;
        format!(
            "the frames' data: {went} frames went to the card since the last line, begun {:.2} ms after the engine counted, in {:.2} ms each, the \
             longest after {:.1} ms; {late} were not over when the heaps turned, {held} turns had to wait for one ({:.1} ms)",
            ms(before, went),
            ms(copying, went),
            ms(longest, 1),
            ms(holding, 1),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// The engine's variables from the heaps' places to the lasting data, and the count, in memory of the test's.
    struct Engine {
        heaps: Vec<u64>,
        turns: Turns,
    }

    /// What was copied and told, in its order; and what a copy waits for.
    #[derive(Default)]
    struct Seen {
        all: Mutex<Vec<(usize, usize)>>,
        told: Mutex<Vec<u64>>,
        wait: Mutex<Option<(usize, mpsc::Receiver<()>)>>,
    }

    impl Card for Seen {
        fn copy(&self, at: usize, bytes: usize) {
            let wait = self.wait.lock().unwrap().take_if(|w| w.0 == at);
            if let Some((_, wait)) = wait {
                wait.recv().unwrap();
            }
            self.all.lock().unwrap().push((at, bytes));
        }

        fn told(&self, count: u64) {
            self.told.lock().unwrap().push(count);
        }
    }

    impl Seen {
        fn copied(&self) -> Vec<(usize, usize)> {
            std::mem::take(&mut self.all.lock().unwrap())
        }

        fn told_of(&self) -> Vec<u64> {
            std::mem::take(&mut self.told.lock().unwrap())
        }
    }

    const LASTING: (usize, usize) = (0x9000, 0x999);

    impl Engine {
        /// All the variables lie within what is between the count and the heaps.
        fn new() -> Engine {
            let mut heaps = vec![0u64; (rva::LASTING + 16 - rva::COUNT) / 8];
            let base = (heaps.as_mut_ptr() as usize).wrapping_sub(rva::COUNT);
            let mut e = Engine { heaps, turns: Turns::new(base) };
            (*e.at(rva::LASTING), *e.at(rva::LASTING + 8)) = (LASTING.0 as u64, LASTING.1 as u64);
            e.turn(0);
            e
        }

        fn at(&mut self, place: usize) -> &mut u64 {
            &mut self.heaps[(place - rva::COUNT) / 8]
        }

        /// The first heap is there twice, the other two three times: turn `n` finds them here, with nothing in them.
        fn turn(&mut self, n: usize) {
            for i in 0..HEAPS {
                *self.at(rva::FRAME_HEAPS_AT + 8 * (i + FIRST)) = Self::heap(i, n) as u64;
            }
            self.fill(0);
        }

        fn heap(i: usize, n: usize) -> usize {
            0x1000 * (i + 1) + 0x100 * (n % if i == 0 { 2 } else { 3 })
        }

        /// (Above the bytes from below stands how far down it is taken from above.)
        fn fill(&mut self, bytes: u64) {
            for i in 0..HEAPS {
                *self.at(rva::FRAME_HEAPS + 8 * (i + FIRST)) = 0x77 << 32 | (bytes + i as u64);
            }
        }
    }

    /// What the card must get for turn `n` when `bytes` were taken from below.
    fn all_of(n: usize, bytes: usize) -> Vec<(usize, usize)> {
        (0..HEAPS).map(|i| (Engine::heap(i, n), bytes + i)).chain([LASTING]).collect()
    }

    #[test]
    fn a_job_that_comes_after_the_turn_still_copies_its_own_frame() {
        let (mut e, seen) = (Engine::new(), Seen::default());
        // SAFETY: the engine's variables are the test's.
        unsafe {
            // In time: as the engine means it. More may have come between the count and the job.
            e.fill(10);
            e.turns.counts();
            e.fill(20);
            assert!(e.turns.job(&seen));
            assert_eq!((seen.copied(), seen.told_of(), *e.at(rva::COUNT)), (all_of(0, 20), vec![1], 1));
            e.turns.turning();
            e.turn(1);
            e.turns.turned(&seen);
            // Late: the heaps have turned, and new things are in them. What came before the turn is copied too.
            e.fill(30);
            e.turns.counts();
            e.fill(40);
            e.turns.turning();
            e.turn(2);
            e.turns.turned(&seen);
            assert_eq!(seen.copied(), vec![], "it need not wait: the memory is another's");
            e.fill(50);
            assert!(e.turns.job(&seen));
            assert_eq!((seen.copied(), seen.told_of()), (all_of(1, 40), vec![2]));
            assert!(!e.turns.job(&seen), "nothing is left");
            assert_eq!((seen.copied(), seen.told_of()), (vec![], vec![]));
        }
        let line = e.turns.line();
        assert!(line.contains(": 2 frames went") && line.contains("; 1 were not over when the heaps turned, 0 turns had to wait"), "{line}");
        assert!(e.turns.line().contains(": 0 frames went"));
    }

    #[test]
    fn no_heap_is_used_again_before_it_was_copied() {
        let (mut e, seen) = (Engine::new(), Seen::default());
        // SAFETY: as above.
        unsafe {
            // Two frames whose jobs never come. With the second turn the first heap is where it was: the turn copies the first frame.
            for n in 0..2 {
                e.fill(10 * (n as u64 + 1));
                e.turns.counts();
                e.turns.turning();
                e.turn(n + 1);
                e.turns.turned(&seen);
            }
            assert_eq!((seen.copied(), seen.told_of()), (all_of(0, 10), vec![1]));
            // The job of the first finds the second, that of the second nothing.
            assert!(e.turns.job(&seen) && !e.turns.job(&seen));
            assert_eq!((seen.copied(), seen.told_of()), (all_of(1, 20), vec![2]));
        }
        assert!(e.turns.line().contains(" 1 turns had to wait"));
    }

    #[test]
    fn a_turn_waits_for_a_copy_under_way_and_counts_arrive_in_their_order() {
        let (mut e, seen) = (Engine::new(), Seen::default());
        let (go, wait) = mpsc::channel();
        *seen.wait.lock().unwrap() = Some((Engine::heap(1, 0), wait));
        // SAFETY: as above.
        unsafe {
            e.fill(10);
            e.turns.counts();
            e.turns.turning();
            e.turn(1);
            e.fill(20);
            e.turns.counts();
            e.turns.turning();
            std::thread::scope(|s| {
                let turns = &e.turns;
                let first = s.spawn(|| turns.job(&seen));
                // (The first is at its second heap, and stays there.)
                while seen.all.lock().unwrap().is_empty() {
                    std::thread::yield_now();
                }
                assert!(turns.job(&seen), "the second frame's");
                assert_eq!(seen.told_of(), vec![], "the first is not there yet");
                go.send(()).unwrap();
                assert!(first.join().unwrap());
            });
            assert_eq!(seen.told_of(), vec![2], "both are");
            let (go, wait) = mpsc::channel();
            *seen.wait.lock().unwrap() = Some((Engine::heap(1, 2), wait));
            e.turn(2);
            e.fill(30);
            e.turns.counts();
            e.turns.turning();
            e.turn(3);
            e.turns.turned(&seen);
            e.turn(4);
            seen.copied();
            std::thread::scope(|s| {
                let turns = &e.turns;
                s.spawn(|| turns.job(&seen));
                while seen.all.lock().unwrap().is_empty() {
                    std::thread::yield_now();
                }
                s.spawn(move || {
                    std::thread::sleep(Duration::from_millis(20));
                    go.send(()).unwrap();
                });
                let began = Instant::now();
                turns.turned(&seen);
                assert!(began.elapsed() >= Duration::from_millis(10), "it was not waited for");
                assert_eq!((seen.copied(), seen.told_of()), (all_of(2, 30), vec![3]));
            });
        }
    }
}
