//! What every thread did while a long frame went on (`docs/PC_RENDER.md`, "Long frames"): only with `LARP_PC_RENDER_LOOKS=1`.
//!
//! What the engine itself is slow with no sum of ours shows. So a thread waits for the next picture. If that is late, it looks at each of the process's
//! threads, and again every few milliseconds until the picture is there: where it is, and who called. For that a thread is stopped for some microseconds;
//! in a frame that is not late, nobody is. (Every few seconds one of those is looked at too, to compare with.) The log has every stack once, with a number,
//! and of each look the numbers; `slow_frames.py` puts them together.
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

use larp_loader::Thread;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};

use super::{frames, slow};

/// Between two looks at the same frame.
const EVERY: Duration = Duration::from_millis(8);
/// Of one frame at the most.
const LOOKS: usize = 12;
/// How often it looks at a usual frame.
const COMPARED: Duration = Duration::from_secs(3);
/// The list of the threads is made anew after so long, and long frames are looked at no more often than [`FRAMES`] in that time.
const LISTED: Duration = Duration::from_secs(5);
const FRAMES: u32 = 6;
/// Stacks that get a number; what comes after that has 0.
const STACKS: usize = 40_000;

/// Starts it, if it is asked for.
pub(super) fn start() -> std::io::Result<()> {
    if !std::env::var("LARP_PC_RENDER_LOOKS").is_ok_and(|v| v.trim() == "1") {
        return Ok(());
    }
    let work = || {
        // (It has to run just when nobody gets to run.)
        // SAFETY: this thread.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
        tracing::info!("long frames: every thread is looked at while one goes on");
        slow::time_calls();
        Looks::default().work()
    };
    std::thread::Builder::new().name("pc-looks".into()).spawn(work).map(drop)
}

#[derive(Default)]
struct Looks {
    threads: Vec<Thread>,
    named: HashSet<u32>,
    /// Every stack met so far, and its number (from 1).
    known: HashMap<Vec<u64>, usize>,
    /// Those the log has not heard of.
    new: Vec<(usize, Vec<u64>)>,
}

/// Each thread's number and that of its stack.
type Look = Vec<(u32, usize)>;

impl Looks {
    fn work(mut self) {
        let (mut listed, mut compared, mut left) = (None::<Instant>, Instant::now(), 0);
        loop {
            let usual = frames::usual();
            if !frames::world_drawn() || usual.is_zero() {
                std::thread::sleep(Duration::from_millis(300));
                continue;
            }
            if listed.is_none_or(|at| at.elapsed() >= LISTED) {
                (listed, left) = (Some(Instant::now()), FRAMES);
                self.list();
            }
            // (Where a frame begins is only known when the one before is shown.)
            let Some(shown) = frames::next(frames::so_far(), Duration::from_secs(1)) else { continue };
            let began = Instant::now();
            if compared.elapsed() >= COMPARED {
                compared = began;
                if frames::next(shown, usual / 2).is_none() {
                    let look = (began.elapsed(), self.look());
                    self.told(&format!("a usual frame, {},", shown + 1), &[look]);
                }
            } else if left > 0 && frames::next(shown, slow::late(usual)).is_none() {
                left -= 1;
                let mut looks = Vec::with_capacity(LOOKS);
                while looks.len() < LOOKS {
                    looks.push((began.elapsed(), self.look()));
                    if frames::next(shown, EVERY).is_some() {
                        break;
                    }
                }
                self.told(&format!("the long frame {}", shown + 1), &looks);
            }
        }
    }

    fn list(&mut self) {
        self.threads = Thread::others();
        for t in &self.threads {
            if self.named.insert(t.id()) {
                tracing::info!("looks: thread {} \"{}\"", t.id(), t.name());
            }
        }
    }

    fn look(&mut self) -> Look {
        let (mut look, mut frames) = (Vec::with_capacity(self.threads.len()), Vec::new());
        for t in &self.threads {
            t.stack(&mut frames);
            let Some(first) = frames.first_mut() else { continue };
            // (Where in it matters less than which function it is, and would make a new stack of every look.)
            *first = Thread::function(*first);
            let number = match self.known.get(&frames) {
                Some(&n) => n,
                None if self.known.len() >= STACKS => 0,
                None => {
                    let n = self.known.len() + 1;
                    self.known.insert(frames.clone(), n);
                    self.new.push((n, frames.clone()));
                    n
                }
            };
            look.push((t.id(), number));
        }
        look
    }

    fn told(&mut self, what: &str, looks: &[(Duration, Look)]) {
        for (n, frames) in self.new.drain(..) {
            let places: Vec<_> = frames.iter().map(|&pc| larp_loader::locate(pc as usize)).collect();
            tracing::info!("looks: stack {n}: {}", places.join(" < "));
        }
        for (at, look) in looks {
            tracing::info!("looks: {}", line(what, *at, look));
        }
    }
}

fn line(what: &str, at: Duration, look: &Look) -> String {
    let mut line = format!("{what} after {:.1} ms:", at.as_secs_f64() * 1000.0);
    for (thread, stack) in look {
        let _ = write!(line, " {thread}:{stack}");
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_thread_that_stands_still_keeps_its_number() {
        let (go_on, waits) = std::sync::mpsc::channel::<()>();
        let one = std::thread::Builder::new().name("stands still".into()).spawn(move || waits.recv().is_err()).unwrap();
        let mut looks = Looks::default();
        looks.list();
        let id = looks.threads.iter().find(|t| t.name() == "stands still").expect("it is among them").id();
        let mut number = || looks.look().into_iter().find(|l| l.0 == id).map(|l| l.1);
        // (Until it has got into its wait.)
        let mut last = number();
        while { std::thread::sleep(Duration::from_millis(5)); let now = number(); let moves = now != last; last = now; moves } {}
        assert!(last.is_some_and(|n| n > 0));
        assert_eq!(number(), last);
        assert!(looks.new.iter().any(|(n, frames)| Some(*n) == last && frames.len() > 2));
        looks.told("a test", &[]);
        assert!(looks.new.is_empty(), "each is told once");
        drop(go_on);
        assert!(one.join().unwrap());
        assert!(!looks.look().iter().any(|l| l.0 == id), "it is gone");
        assert_eq!(line("the long frame 7", Duration::from_micros(30_250), &vec![(12, 3), (13, 1)]), "the long frame 7 after 30.2 ms: 12:3 13:1");
    }
}
