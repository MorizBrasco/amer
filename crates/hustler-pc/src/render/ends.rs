//! Which frames count ("When memory goes back" in docs/PC_RENDER.md).
//!
//! What lists used goes to others some frames after nobody wants it any more: memory, textures, views, places. The engine lets the card fall two
//! frames behind, so that is long enough as a rule. But a loading screen goes by at four milliseconds a frame while another thread still fills a
//! list, and one list may keep the card longer than six such frames. So a frame counts only once the card is through with what was begun some
//! frames before it. Until then the one that is there goes on, however often the engine ends one, and nothing goes back.
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// All that was begun before the last so many frames has to be through. (What goes back by the number of frames waits for some more than these.)
const BEHIND: usize = 3;
/// After so long, and so many frames of the engine's, they count all the same: there is a list that does not end, and memory runs out.
const LONGEST: Duration = Duration::from_secs(10);
const MANY: u64 = 100;

#[derive(Default)]
struct Books {
    /// When the last frames that count began, the oldest in front.
    began: VecDeque<Instant>,
    /// Since when no frame has counted, and how many ended meanwhile.
    waits: Option<(Instant, u64)>,
}

#[derive(Default)]
pub(crate) struct Ends {
    books: Mutex<Books>,
    all: AtomicU64,
    /// Those that did not count, the most in a row, and the longest that took (microseconds).
    held: AtomicU64,
    most: AtomicU64,
    longest: AtomicU64,
    given_up: AtomicU64,
}

impl Ends {
    /// The engine ended a frame `now`. Whether it counts; `through`: whether the card is through with every list that was begun before a time.
    pub(crate) fn frame(&self, now: Instant, through: impl Fn(Instant) -> bool) -> bool {
        self.all.fetch_add(1, Relaxed);
        let mut b = self.books.lock().unwrap_or_else(|e| e.into_inner());
        if b.began.len() < BEHIND || through(b.began[0]) {
            b.waits = None;
        } else {
            let (since, frames) = b.waits.get_or_insert((now, 0));
            *frames += 1;
            let (frames, took) = (*frames, now - *since);
            if frames < MANY || took < LONGEST {
                self.held.fetch_add(1, Relaxed);
                self.most.fetch_max(frames, Relaxed);
                self.longest.fetch_max(took.as_micros() as u64, Relaxed);
                return false;
            }
            if self.given_up.fetch_add(1, Relaxed) == 0 {
                tracing::warn!("PC renderer: a list that was begun does not end: what is given back goes by the number of frames alone meanwhile");
            }
        }
        b.began.push_back(now);
        if b.began.len() > BEHIND {
            b.began.pop_front();
        }
        true
    }

    /// The engine's frames so far.
    pub(crate) fn all(&self) -> u64 {
        self.all.load(Relaxed)
    }

    pub(crate) fn line(&self) -> String {
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "{} of {} frames did not count, as the card was not through with older lists (at most {} in a row, {} ms), {} did without that",
            n(&self.held),
            n(&self.all),
            n(&self.most),
            n(&self.longest) / 1000,
            n(&self.given_up),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// Frames every four milliseconds, from `at` on.
    struct Clock(Cell<Instant>);

    impl Clock {
        fn next(&self) -> Instant {
            self.0.set(self.0.get() + Duration::from_millis(4));
            self.0.get()
        }
    }

    #[test]
    fn a_frame_counts_when_the_card_is_through_with_what_is_older() {
        let (ends, clock) = (Ends::default(), Clock(Cell::new(Instant::now())));
        // Lists take a frame and a half: each frame counts.
        for _ in 0..20 {
            let now = clock.next();
            assert!(ends.frame(now, |when| when + Duration::from_millis(6) <= now));
        }
        // One takes the card forty: it was begun in this frame, so two more end that do not know of it.
        let long = clock.0.get() + Duration::from_millis(1);
        let counted: Vec<bool> = (0..40).map(|_| ends.frame(clock.next(), |when| when <= long)).collect();
        assert_eq!(counted.iter().filter(|c| **c).count(), 3, "{counted:?}");
        assert!(counted[..3].iter().all(|c| *c));
        // It is through: they count again.
        assert!((0..5).all(|_| ends.frame(clock.next(), |_| true)));
        assert_eq!((ends.all(), ends.held.load(Relaxed), ends.most.load(Relaxed), ends.given_up.load(Relaxed)), (65, 37, 37, 0));
    }

    /// Nothing would ever go back otherwise.
    #[test]
    fn a_list_that_never_ends_holds_them_for_a_while_only() {
        let (ends, clock) = (Ends::default(), Clock(Cell::new(Instant::now())));
        let began = clock.0.get();
        let count = |frames: u32| (0..frames).filter(|_| ends.frame(clock.next(), |when| when <= began)).count();
        assert_eq!(count(3), 3);
        let held = (LONGEST.as_millis() / 4) as u32;
        assert_eq!(count(held), 0);
        // From then on each counts, as long as it is there ...
        assert_eq!(count(50), 50);
        // ... and it is waited for anew when another one is late.
        assert!(ends.frame(clock.next(), |_| true));
        assert_eq!(count(50), 0);
        // (Somebody held the game's window for a minute: that is one long frame and no reason to give up.)
        clock.0.set(clock.0.get() + Duration::from_secs(60));
        let (ends, late) = (Ends::default(), clock.0.get());
        (0..3).for_each(|_| assert!(ends.frame(clock.next(), |when| when <= late)));
        assert!(!ends.frame(clock.next(), |when| when <= late));
        clock.0.set(clock.0.get() + Duration::from_secs(60));
        assert!(!ends.frame(clock.next(), |when| when <= late));
    }
}
