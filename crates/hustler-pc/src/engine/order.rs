// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Which of a frame's recording jobs the engine's threads take first.
//!
//! The render thread cuts a frame into some fifty jobs, a stretch of its draws and dispatches each, and puts them into a ring in the frame's order; the
//! recording threads take the oldest there is. On the console recording is cheap and no job stands out. On a PC one does: in the city (583 frames of a
//! drive on a Ryzen 7 7800X3D, 54 ms of recording a frame on eight threads) the lighting's took 9.6 ms. It stands so far back in the ring that it was
//! begun 3.9 ms after the first one, and in 572 of those frames it was the last one done, after 13.9 ms, while the other threads had nothing left.
//!
//! So a thread that comes for a job gets the longest one that waits, if the others would hardly be done with the rest before it ([`choice`]). All the
//! others keep the frame's order, in which the card runs their lists. For the jobs of those frames that comes to 10.0 ms, and 9.6 would be the least.
//!
//! Some jobs cannot begin at once: all are queued together, and the thread stands in such a one until the engine knows what is seen of it. Taken too
//! early it is done no sooner, and its thread is missing for the others. So none is taken ahead of its turn before it can begin ([`ready_at`]). That and
//! how long a job takes is measured whenever one is recorded, so the choice follows the place, the settings and the PC.
//!
//! The engine hands the memory for commands out in the jobs' order: the first one that is not done can always go on, one far behind it waits until those
//! before it are done. Were every thread in a job it took ahead of its turn, the first one could wait in the ring for them, and they for it. So half of
//! the threads keep the order.
//!
//! Some of the jobs record dispatches the card does beside its drawing. Those need a second context of the engine's, and there are fewer than threads
//! ([`super::beside`]). A thread is lent one with the job; as long as nobody has given one back it takes another job, and if there is none, it waits or is
//! done for the frame. Where these jobs keep the contexts busy for longer than all of them the threads, they go first. And one context is kept for those
//! in their order, for the same reason as half of the threads.
//!
//! Whoever records a long job goes before the engine's other threads as long as it does ([`raise`]): the engine's workers stand above its recording
//! threads, and pushed the lighting's off its processor twelve times a frame.
//!
//! `LARP_PC_JOB_ORDER=0` leaves the engine's order. What was measured is in the log either way.
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Instant;

use larp_game::hooks::{Hooks, PhaseRing};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_TIME_CRITICAL,
};

use super::beside::{self, Beside};

/// The engine numbers its kinds of jobs; there are fewer than so many. And no more than so many wait at once.
const KINDS: usize = 256;
const MOST: usize = 128;
/// Jobs are told apart by their number in the frame, up to so many.
const NUMBERS: usize = 256;

/// The least a job has to take to go ahead of its turn (microseconds): a shorter one cannot hold the frame up by much, wherever it stands.
const LONG: u32 = 3_000;

/// What is known of a kind of job, in microseconds; moments are counted from when the frame's first job was queued.
#[derive(Default)]
struct Kind {
    /// How long it takes to record, on average (nought: none was recorded yet).
    takes: AtomicU32,
    /// When a thread took it last, and from when on it can begin.
    taken: AtomicU32,
    ready: AtomicU32,
    /// When it begins, on average: for the log.
    begins: AtomicU32,
}

/// A job a thread took out of the ring.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Took {
    kind: usize,
    /// Others were before it; and one of those needs a context as it does.
    ahead: bool,
    passed: bool,
    /// Its number, if the thread has no second context that says that the job left no lists for another queue ([`Beside::nothing`]).
    speaks_for: Option<u32>,
}

/// What comes of a thread's look into the ring.
#[derive(Debug, PartialEq)]
enum Comes {
    Job(Took),
    /// An empty place is in front: the thread is done for this frame.
    Rest,
    /// There is nothing for it yet.
    Later,
}

thread_local! {
    /// The job this thread is about to record.
    static TOOK: Cell<Option<Took>> = const { Cell::new(None) };
    /// The function of the one it records now, from the program's beginning, while dispatches can go beside the drawing (nought: none).
    static JOB: Cell<usize> = const { Cell::new(0) };
}

/// The function of the job the calling thread records now, for what is said of dispatches beside the drawing; nought where there are none.
pub(crate) fn job() -> usize {
    JOB.get()
}

/// The renderer has said how the frames since the last time went.
pub(crate) fn stretch_ends() {
    if let Some(b) = beside::get() {
        b.stretch_ends();
    }
}

/// The frames since the last line in the log.
struct Tally {
    frames: u32,
    jobs: u64,
    /// How many were done within each tenth of a millisecond.
    done: [u32; 600],
    /// Until the next frame's first job was queued, all together (microseconds).
    rest: u64,
    /// How often each kind was the last one done.
    last: [u32; KINDS],
    /// How long threads waited for a context, all together (microseconds), and how often one was done for the frame because there was none.
    waited: u64,
    went: u32,
}

impl Tally {
    const NONE: Tally = Tally { frames: 0, jobs: 0, done: [0; 600], rest: 0, last: [0; KINDS], waited: 0, went: 0 };

    /// So many of a hundred frames were done after so many milliseconds.
    fn within(&self, of_hundred: u32) -> f32 {
        let wanted = (self.frames * of_hundred).div_ceil(100);
        let mut seen = 0;
        let at = self.done.iter().position(|n| {
            seen += n;
            seen >= wanted
        });
        at.unwrap_or(self.done.len()) as f32 / 10.0
    }
}

struct State {
    ring: &'static PhaseRing,
    /// Where it is, once a thread came to it.
    at: AtomicUsize,
    names: &'static [(u32, &'static str)],
    /// The engine's functions that lock and unlock the ring, and its count of recording threads.
    lock: usize,
    unlock: usize,
    threads: usize,
    /// Whether the order is changed.
    on: bool,
    /// Whose contexts are lent, and which of the frame's jobs need one.
    beside: Option<&'static Beside>,
    needs: [AtomicBool; NUMBERS],
    kinds: [Kind; KINDS],
    since: Instant,
    /// The frame under way: when its first job was queued (microseconds after `since`), how many there are, and which was done last, and when: that times
    /// 256, and its kind.
    began: AtomicU64,
    jobs: AtomicU32,
    last: AtomicU32,
    /// How many threads are in a job they took ahead of its turn, and how many of those in one that passed another that needs a context.
    ahead: AtomicU32,
    passed: AtomicU32,
    tally: Mutex<Tally>,
}

static STATE: OnceLock<State> = OnceLock::new();
/// The engine's functions these stand in for.
static RECORD: AtomicUsize = AtomicUsize::new(0);
static MADE: AtomicUsize = AtomicUsize::new(0);

/// A job that waits.
#[derive(Clone, Copy, Debug, Default)]
struct Waits {
    takes: u32,
    ready: bool,
    /// It needs a second context.
    beside: bool,
}

/// What the threads share.
#[derive(Clone, Copy, Debug)]
struct Room {
    threads: u32,
    /// The second contexts: how many there are, and how many nobody has.
    contexts: u32,
    free: u32,
    /// Whether a job may be taken ahead of its turn, and one that needs a context ahead of others that do.
    ahead: bool,
    passes: bool,
}

/// Which of the jobs that wait (the oldest first) a thread is to record now: the oldest there is a context for, unless there is one that can begin and takes at
/// least [`LONG`], and at least half as long as the rest would keep the others busy. (How long a job takes has in it what its thread stood, so the rest
/// looks longer than it is, and what begins just in time ends the frame.) The longest of those, if there are several. `None`: all need a context, and
/// nobody has one to spare.
fn choice(waits: &[Waits], room: &Room) -> Option<usize> {
    let can = |w: &Waits| !w.beside || room.free > 0;
    let oldest = waits.iter().position(can)?;
    if !room.ahead {
        return Some(oldest);
    }
    let sum = |beside: bool| waits.iter().filter(|w| w.beside || !beside).map(|w| u64::from(w.takes)).sum::<u64>();
    let (all, beside) = (sum(false), sum(true));
    let first_beside = waits.iter().position(|w| w.beside);
    let ends_it = |takes: u32, all: u64, threads: u32| u64::from(takes) * 2 * u64::from(threads.max(2) - 1) >= all - u64::from(takes);
    let mut chosen = (None, LONG - 1);
    for (k, w) in waits.iter().enumerate() {
        let may = w.ready && can(w) && (!w.beside || room.passes || first_beside == Some(k));
        if may && w.takes > chosen.1 && (ends_it(w.takes, all, room.threads) || w.beside && ends_it(w.takes, beside, room.contexts)) {
            chosen = (Some(k), w.takes);
        }
    }
    let scarce = room.free > 0 && beside * u64::from(room.threads) > all * u64::from(room.contexts);
    chosen.0.or(first_beside.filter(|_| scarce)).or(Some(oldest))
}

/// From when on a job can begin, after one that was thought to at `before` was taken at `taken` and began at `began`. If its thread stood in between it could
/// not sooner. One that began at once may have been ready for longer: a little earlier is tried the next time.
fn ready_at(before: u32, taken: u32, began: u32) -> u32 {
    const STOOD: u32 = 300;
    if began > taken.saturating_add(STOOD) {
        if before == 0 { began } else { before - before / 4 + began / 4 }
    } else {
        let at = before.min(began);
        at - at.div_ceil(64)
    }
}

/// The average `before` (nought: there is none) with another reading: an eighth of it, and one far longer than usual counts as four times that.
fn average(before: u32, now: u32) -> u32 {
    if before == 0 {
        return now;
    }
    let now = now.min(before.saturating_mul(4).max(1_000));
    (before - before / 8).saturating_add(now / 8)
}

/// Puts one of the pointers a ring of `len` at `slots` holds behind `read`, the one last taken, in front of the others there, which keep their order.
///
/// # Safety
/// `slots` points to `len` pointers that nobody else touches now, and `read` and `chosen` are below `len`.
unsafe fn put_first(slots: *mut usize, len: usize, read: usize, chosen: usize) {
    // SAFETY (all of it): below `len`, by contract.
    let at = |k: usize| unsafe { slots.add((read + 1 + k) % len) };
    unsafe {
        let job = at(chosen).read();
        for k in (0..chosen).rev() {
            at(k + 1).write(at(k).read());
        }
        at(0).write(job);
    }
}

/// The calling thread goes before the engine's others from now on. What it was before, if it has to be put back.
fn raise() -> Option<i32> {
    static RANK: OnceLock<THREAD_PRIORITY> = OnceLock::new();
    // (Where there are few processors the driver's own threads need one too.)
    let rank = *RANK.get_or_init(|| if std::thread::available_parallelism().map_or(1, |n| n.get()) > 12 { THREAD_PRIORITY_TIME_CRITICAL } else { THREAD_PRIORITY_HIGHEST });
    // SAFETY: the calling thread's own.
    unsafe {
        let me = GetCurrentThread();
        let own = GetThreadPriority(me);
        ((-15..rank.0).contains(&own) && SetThreadPriority(me, rank).is_ok()).then_some(own)
    }
}

impl State {
    fn new(ring: &'static PhaseRing, names: &'static [(u32, &'static str)], [lock, unlock, threads]: [usize; 3], on: bool, beside: Option<&'static Beside>) -> State {
        State {
            ring,
            at: AtomicUsize::new(0),
            names,
            lock,
            unlock,
            threads,
            on,
            beside,
            needs: [const { AtomicBool::new(true) }; NUMBERS],
            kinds: [const { Kind { takes: AtomicU32::new(0), taken: AtomicU32::new(0), ready: AtomicU32::new(0), begins: AtomicU32::new(0) } }; KINDS],
            since: Instant::now(),
            began: AtomicU64::new(0),
            jobs: AtomicU32::new(0),
            last: AtomicU32::new(0),
            ahead: AtomicU32::new(0),
            passed: AtomicU32::new(0),
            tally: Mutex::new(Tally::NONE),
        }
    }

    fn clock(&self) -> u64 {
        self.since.elapsed().as_micros() as u64
    }

    /// Microseconds since the frame's first job was queued.
    fn now(&self) -> u32 {
        u32::try_from(self.clock().saturating_sub(self.began.load(Relaxed))).unwrap_or(u32::MAX)
    }

    /// The first job of another frame is queued: all of the one before are done.
    fn begins(&self) {
        let now = self.clock();
        let (before, last, jobs) = (self.began.swap(now, Relaxed), self.last.swap(0, Relaxed), self.jobs.swap(0, Relaxed));
        let done = last / 256;
        // (Not what lies between two worlds.)
        if done == 0 || now - before > 1_000_000 {
            return;
        }
        let mut t = self.tally.lock().unwrap_or_else(PoisonError::into_inner);
        t.frames += 1;
        t.jobs += u64::from(jobs);
        let slot = (done as usize / 100).min(t.done.len() - 1);
        t.done[slot] += 1;
        t.rest += (now - before).saturating_sub(u64::from(done));
        t.last[last as usize % 256] += 1;
    }

    /// A job is about to be queued, as the frame's `index`th; `needs`: with a second context.
    fn queued(&self, number: u32, index: u32, needs: bool) {
        if index == 0 {
            self.begins();
        }
        self.jobs.fetch_add(1, Relaxed);
        self.needs[number as usize % NUMBERS].store(needs, Relaxed);
    }

    /// What kind a job in the ring counts as.
    ///
    /// # Safety
    /// One of the engine's jobs.
    unsafe fn kind(&self, job: usize) -> usize {
        // SAFETY: the caller's.
        unsafe { ((job + self.ring.task_id) as *const u32).read() as usize }
    }

    /// The thread at `seat` has locked the ring at `ring` to take a job: puts the one it is to take in front, and lends it a context if that needs one.
    ///
    /// # Safety
    /// The engine's ring, locked by the calling thread, and its jobs; the thread's element of the engine's table, without a second context.
    unsafe fn take(&self, ring: usize, seat: usize) -> Comes {
        let r = self.ring;
        let now = self.now();
        // SAFETY (all of it): by contract. A job is a record that stays, with its kind's number in it.
        unsafe {
            let count = ((ring + r.count_at) as *const u32).read_volatile() as usize;
            let read = ((ring + r.read_at) as *const u32).read_volatile() as usize;
            if !(1..=r.len).contains(&count) || read >= r.len {
                return Comes::Rest;
            }
            let slots = (ring - r.slots_before) as *mut usize;
            let job = |k: usize| slots.add((read + 1 + k) % r.len).read();
            let needs = |job: usize| self.beside.is_some() && self.needs[((job + r.number) as *const u32).read() as usize % NUMBERS].load(Relaxed);
            // Up to the first that is none: behind a frame's jobs there is one for each thread, which sends it to sleep until the next frame.
            let mut waits = [Waits::default(); MOST];
            let mut n = 0;
            while n < count.min(MOST) && job(n) != 0 {
                let kind = self.kind(job(n));
                let (takes, ready) = self.kinds.get(kind).map_or((0, true), |k| (k.takes.load(Relaxed), k.ready.load(Relaxed) <= now));
                waits[n] = Waits { takes, ready, beside: needs(job(n)) };
                n += 1;
            }
            if n == 0 {
                return Comes::Rest;
            }
            let threads = (self.threads as *const u32).read_volatile();
            let (contexts, free) = self.beside.map_or((0, 0), |b| (b.contexts(), b.free()));
            let ahead = self.on && self.ahead.load(Relaxed) < threads / 2;
            let Some(chosen) = choice(&waits[..n], &Room { threads, contexts, free, ahead, passes: self.passed.load(Relaxed) + 1 < contexts }) else {
                // What is left is for those that have the contexts. With all of the frame in the ring there will be nothing else.
                if n == count {
                    return Comes::Later;
                }
                put_first(slots, r.len, read, n);
                self.tally.lock().unwrap_or_else(PoisonError::into_inner).went += 1;
                return Comes::Rest;
            };
            if chosen > 0 {
                put_first(slots, r.len, read, chosen);
            }
            if waits[chosen].beside && !self.beside.is_some_and(|b| b.lend(seat)) {
                unreachable!("one was free, and whoever has the ring's lock has them");
            }
            let took = Took {
                kind: self.kind(job(0)).min(KINDS - 1),
                ahead: chosen > 0,
                passed: waits[chosen].beside && waits[..chosen].iter().any(|w| w.beside),
                speaks_for: (self.beside.is_some() && !waits[chosen].beside).then(|| ((job(0) + r.number) as *const u32).read()),
            };
            self.ahead.fetch_add(took.ahead.into(), Relaxed);
            self.passed.fetch_add(took.passed.into(), Relaxed);
            self.kinds[took.kind].taken.store(now, Relaxed);
            Comes::Job(took)
        }
    }

    /// The same until there is something for the thread, which has locked the ring with `lock` and leaves it to others in between with `unlock`; before the
    /// first time it gives back what it was lent for its last job.
    ///
    /// # Safety
    /// See [`Self::take`].
    unsafe fn comes(&self, ring: usize, seat: usize, lock: impl Fn(), unlock: impl Fn()) -> Option<Took> {
        lock();
        if let Some(b) = self.beside {
            // SAFETY: the caller's; its last job is done.
            unsafe { b.take_back(seat) };
        }
        let mut since = None;
        let mut looks = 0u32;
        let took = loop {
            // SAFETY: the caller's.
            match unsafe { self.take(ring, seat) } {
                Comes::Job(took) => break Some(took),
                Comes::Rest => break None,
                Comes::Later => {
                    since.get_or_insert_with(Instant::now);
                    unlock();
                    looks += 1;
                    if looks < 64 { (0..32).for_each(|_| std::hint::spin_loop()) } else { std::thread::yield_now() }
                    lock();
                }
            }
        };
        if let Some(since) = since {
            self.tally.lock().unwrap_or_else(PoisonError::into_inner).waited += since.elapsed().as_micros() as u64;
        }
        took
    }

    /// The job a thread took is recorded now, by `f`.
    fn record<T>(&self, took: Took, f: impl FnOnce() -> T) -> T {
        let kind = &self.kinds[took.kind];
        let began = self.now();
        kind.ready.store(ready_at(kind.ready.load(Relaxed), kind.taken.load(Relaxed), began), Relaxed);
        kind.begins.store(average(kind.begins.load(Relaxed), began.max(1)), Relaxed);
        let own = if self.on && kind.takes.load(Relaxed) >= LONG { raise() } else { None };
        let answer = f();
        if let (Some(b), Some(number)) = (self.beside, took.speaks_for) {
            // SAFETY: just recorded, by this thread and without a second context. (What the engine does from here on with the job leaves no marks: it
            // passes the turn on for a second context at this place.)
            unsafe { b.nothing(number) };
        }
        if let Some(own) = own {
            // SAFETY: the calling thread's own.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(own)) };
        }
        let ended = self.now();
        // (Two threads with jobs of the same kind may lose one of two readings: it is an average of many.)
        kind.takes.store(average(kind.takes.load(Relaxed), ended.saturating_sub(began).max(1)), Relaxed);
        self.last.fetch_max(ended.min(u32::MAX / 256) * 256 + took.kind as u32, Relaxed);
        self.ahead.fetch_sub(took.ahead.into(), Relaxed);
        self.passed.fetch_sub(took.passed.into(), Relaxed);
        answer
    }

    /// See [`standing`].
    fn standing(&self) -> String {
        let (r, ring) = (self.ring, self.at.load(Relaxed));
        let mut waits = Vec::new();
        if ring != 0 {
            // SAFETY: the engine's ring and its jobs, as in [`Self::take`], only read: nothing moves any more.
            unsafe {
                let count = ((ring + r.count_at) as *const u32).read_volatile() as usize;
                let read = ((ring + r.read_at) as *const u32).read_volatile() as usize;
                for k in 0..count.min(r.len) {
                    let job = ((ring - r.slots_before) as *const usize).add((read + 1 + k) % r.len).read();
                    waits.push(if job == 0 { "none".into() } else { format!("{} ({})", ((job + r.number) as *const u32).read(), self.name(self.kind(job))) });
                }
            }
        }
        format!(
            "{} jobs of the frame were queued, the last was done after {:.1} ms; {} threads are ahead, {} past one that needs a context; in the ring: {}{}",
            self.jobs.load(Relaxed),
            f64::from(self.last.load(Relaxed) / 256) / 1000.0,
            self.ahead.load(Relaxed),
            self.passed.load(Relaxed),
            if waits.is_empty() { "nothing".into() } else { waits.join(", ") },
            self.beside.map_or(String::new(), |b| format!("; {}", b.standing())),
        )
    }

    fn name(&self, kind: usize) -> String {
        self.names.iter().find(|(id, _)| *id as usize == kind).map_or_else(|| format!("job {kind}"), |(_, name)| name.to_string())
    }

    fn line(&self) -> Option<String> {
        let t = std::mem::replace(&mut *self.tally.lock().unwrap_or_else(PoisonError::into_inner), Tally::NONE);
        if t.frames == 0 {
            return None;
        }
        let mut last: Vec<_> = t.last.iter().enumerate().filter(|(_, n)| **n > 0).collect();
        last.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let last: Vec<_> = last.iter().take(4).map(|(k, n)| format!("{} {:.0} %", self.name(*k), f64::from(**n) * 100.0 / f64::from(t.frames))).collect();
        let ms = |us: &AtomicU32| f64::from(us.load(Relaxed)) / 1000.0;
        let mut long: Vec<_> = self.kinds.iter().enumerate().collect();
        long.sort_by_key(|(_, k)| std::cmp::Reverse(k.takes.load(Relaxed)));
        let long: Vec<_> = long.iter().take(6).map(|(n, k)| format!("{} {:.1} ms from {:.1}", self.name(*n), ms(&k.takes), ms(&k.begins))).collect();
        let frames = f64::from(t.frames);
        let contexts = self.beside.map_or(String::new(), |b| {
            let stayed = match b.stayed() {
                0 => String::new(),
                n => format!(" ({n} times general work stayed with the drawing: its job had none)"),
            };
            format!(
                "; beside the drawing kinds {:#x}, {} contexts lent, {:.2} ms a frame of waiting for one, {:.1} threads done for the frame without{stayed}",
                b.may(),
                b.contexts(),
                t.waited as f64 / 1000.0 / frames,
                f64::from(t.went) / frames
            )
        });
        Some(format!(
            "recording{}: {} frames of {:.0} jobs; all done {:.1} ms after the first was queued (half of the frames; 9 of 10 {:.1}, 99 of 100 {:.1}), and {:.1} ms until the \
             next frame's{contexts}; last done: {}; the longest: {}",
            if self.on { "" } else { " in the engine's order" },
            t.frames,
            t.jobs as f64 / frames,
            t.within(50),
            t.within(90),
            t.within(99),
            t.rest as f64 / 1000.0 / frames,
            last.join(", "),
            long.join(", "),
        ))
    }
}

/// For a game that stands still: which of the frame's jobs wait, and for what.
pub(crate) fn standing() -> Option<String> {
    Some(STATE.get()?.standing())
}

/// How the recording of the frames since the last time went, for the log.
pub(crate) fn line() -> Option<String> {
    STATE.get()?.line()
}

/// In place of the engine's `(job, record, number, index, count)`: a job is about to be queued, as the frame's `index`th.
extern "system" fn made(job: usize, record: usize, number: u32, index: u32, count: u32) {
    // SAFETY: the function this stands in for, with its arguments.
    unsafe { std::mem::transmute::<usize, extern "system" fn(usize, usize, u32, u32, u32)>(MADE.load(Acquire))(job, record, number, index, count) };
    if let Some(s) = STATE.get() {
        // SAFETY: the engine's record; it puts the job into the ring after this.
        let needs = unsafe { s.beside.is_some_and(|b| b.on() && b.needs(record)) };
        s.queued(number, index, needs);
    }
}

/// In place of the call a recording thread locks the ring with to take a job. The code around it has the thread's element of the engine's table in r15, and
/// reads the second context there once it has the job.
#[unsafe(naked)]
extern "system" fn lock_to_take(ring: usize) -> usize {
    core::arch::naked_asm!("mov rdx, r15", "jmp {comes}", comes = sym comes)
}

extern "system" fn comes(ring: usize, seat: usize) -> usize {
    let s = STATE.get().expect("there before the engine runs");
    // SAFETY: the functions the calls were to, with their argument.
    let [lock, unlock] = unsafe { std::mem::transmute::<[usize; 2], [extern "system" fn(usize) -> usize; 2]>([s.lock, s.unlock]) };
    s.at.store(ring, Relaxed);
    let answer = Cell::new(0);
    // SAFETY: the engine's ring and the thread's element of its table.
    TOOK.set(unsafe { s.comes(ring, seat, || answer.set(lock(ring)), || _ = unlock(ring)) });
    answer.get()
}

/// In place of the engine's call of a job.
extern "system" fn record(what: usize) -> u64 {
    // SAFETY: the function this stands in for, with its argument.
    let engines = || unsafe { std::mem::transmute::<usize, extern "system" fn(usize) -> u64>(RECORD.load(Acquire))(what) };
    // SAFETY (both): the engine's record of the job.
    if let Some(b) = beside::get() {
        JOB.set(unsafe { b.function(what) });
    }
    // (The render thread has some of its own, which never were in the ring.)
    let answer = match (STATE.get(), TOOK.take()) {
        (Some(s), Some(took)) => s.record(took, engines),
        _ => engines(),
    };
    JOB.set(0);
    answer
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    const WHAT: &str = "the recording jobs' order";
    let phases = super::known(hooks.render_phases.as_ref(), WHAT)?;
    let ring = &phases.ring;
    let on = std::env::var("LARP_PC_JOB_ORDER").map_or(true, |v| v.trim() != "0");
    let [lock, unlock] = [&ring.take, &ring.unlock].map(|call| {
        let to = i32::from_le_bytes(call.bytes[1..].try_into().expect("four bytes"));
        (base + call.rva + 5).wrapping_add_signed(to as isize)
    });
    let _ = STATE.set(State::new(ring, phases.names, [lock, unlock, base + ring.threads], on, beside::get()));
    // SAFETY (all of it): by contract; ours take and give what the engine's do.
    unsafe {
        super::before(base, &phases.invoke, record as *const () as usize, &RECORD, WHAT)?;
        super::before(base, &ring.task_init, made as *const () as usize, &MADE, WHAT)?;
        larp_loader::call_site(base + ring.take.rva, &ring.take.bytes, lock_to_take as *const () as usize)
            .map_err(|e| format!("the engine: {WHAT} at +{:#x}: {e}", ring.take.rva))?;
    }
    tracing::info!("the engine: {}", if on { "the longest recording jobs go first" } else { "its recording jobs keep their order" });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(takes: &[u32]) -> Vec<Waits> {
        takes.iter().map(|&takes| Waits { takes, ready: true, beside: false }).collect()
    }

    fn room(threads: u32) -> Room {
        Room { threads, contexts: 0, free: 0, ahead: true, passes: false }
    }

    /// Eight threads that each take their next job when they are done with one: when the last is done, and when the first dozen of the ring are. Each job:
    /// how long it takes, and from when on it can begin.
    fn frame(jobs: &[(u32, u32)], order: bool) -> (u32, u32) {
        let mut waits: Vec<_> = jobs.iter().copied().enumerate().collect();
        // Until when each is busy, and whether with a job taken ahead of its turn.
        let mut threads = [(0u32, false); 8];
        let mut first = 0;
        while !waits.is_empty() {
            let free = (0..8).min_by_key(|&i| threads[i].0).unwrap();
            let now = threads[free].0;
            threads[free].1 = false;
            let asked: Vec<_> = waits.iter().map(|&(_, (takes, from))| Waits { takes, ready: from <= now, beside: false }).collect();
            let k = choice(&asked, &Room { ahead: order && threads.iter().filter(|t| t.1).count() < 4, ..room(8) }).unwrap();
            let (place, (takes, from)) = waits.remove(k);
            threads[free] = (now.max(from) + takes, k > 0);
            if place < 12 {
                first = first.max(threads[free].0);
            }
        }
        (threads.iter().map(|t| t.0).max().unwrap(), first)
    }

    #[test]
    fn the_lighting_no_longer_ends_the_frame() {
        // The city as measured (tenths of a millisecond), in the ring's order: the lighting (98) and the water (65), which can begin after 2.7 ms.
        let city = [
            20, 7, 2, 7, 8, 16, 31, 5, 10, 36, 19, 14, 11, 7, 5, 29, 23, 3, 2, 5, 5, 5, 5, 27, 11, 4, 23, 16, 98, 11, 65, 22, 21, 14, 17, 5,
        ];
        let jobs: Vec<_> = city.iter().map(|&t| (t * 100, if t == 65 { 2_700 } else { 0 })).collect();
        let ((before, first_before), (after, first_after)) = (frame(&jobs, false), frame(&jobs, true));
        assert!(before >= 12_000, "{before}");
        assert!(after <= 10_300, "{after}: no longer than its longest job, or hardly");
        assert!(first_after <= first_before + 1_500, "what the card runs first is not much later: {first_after} and {first_before}");
    }

    #[test]
    fn the_longest_goes_first_and_the_rest_keep_their_order() {
        let mut waits = ready(&[1_600, 500, 5_200, 900, 11_000, 1_200, 8_300, 2_700, 3_300]);
        for next in [11_000, 8_300, 5_200, 3_300] {
            let k = choice(&waits, &room(8)).unwrap();
            assert_eq!(waits.remove(k).takes, next);
        }
        assert_eq!(choice(&waits, &room(8)), Some(0), "then the engine's own");
        // One that cannot begin yet is not taken for it.
        let mut waits = ready(&[1_600, 9_000, 4_000]);
        waits[1].ready = false;
        assert_eq!(choice(&waits, &room(8)), Some(2));
        assert_eq!(choice(&waits, &Room { ahead: false, ..room(8) }), Some(0));
    }

    #[test]
    fn nothing_is_moved_without_need() {
        assert_eq!(choice(&[], &room(8)), None);
        let choice = |takes: &[u32], threads: u32| choice(&ready(takes), &room(threads)).unwrap();
        assert_eq!(choice(&[500], 8), 0);
        assert_eq!(choice(&[0, 0, 0], 8), 0, "nothing is known yet");
        assert_eq!(choice(&[200, 2_900], 8), 0, "short ones, however few there are");
        assert_eq!(choice(&[4_000; 16], 8), 0, "the others are busy for longer still");
        assert_eq!(choice(&[4_000, 4_000], 8), 0, "the oldest of equally long ones");
        assert_eq!(choice(&[100, 4_000, 4_000], 8), 1);
        assert_eq!(choice(&[100, 4_000], 0), 1, "a count of threads that cannot be");
    }

    #[test]
    fn when_a_job_can_begin_is_learnt() {
        assert_eq!(ready_at(0, 100, 150), 0, "it began when it was taken: no reason to think it has to wait");
        assert_eq!(ready_at(0, 100, 4_100), 4_100, "its thread stood for 4 ms");
        assert_eq!(ready_at(4_000, 100, 4_400), 4_100);
        let at = ready_at(4_000, 4_050, 4_100);
        assert!((3_900..4_000).contains(&at), "{at}: taken when it could begin: a little earlier next time");
        assert_eq!(ready_at(4_000, 9_000, 9_010), at);
        for start in [0, 9_000] {
            let mut ready = start;
            for _ in 0..200 {
                ready = ready_at(ready, ready, ready.max(4_000));
            }
            assert!((3_500..=4_000).contains(&ready), "{ready} from {start}: it settles near the moment it can");
        }
    }

    #[test]
    fn the_average_follows_and_one_hitch_does_not_throw_it() {
        assert_eq!((average(0, 5_000), average(8_000, 8_000), average(8_000, 1_000_000)), (5_000, 8_000, 11_000));
        let after = |from: u32, to: u32, n: u32| (0..n).fold(from, |a, _| average(a, to));
        assert!((9_500..=10_000).contains(&after(2_000, 10_000, 40)));
        assert!(after(1, 6_000, 60) > 5_000, "from next to nothing it still grows");
    }

    /// A ring as the engine has it, and jobs that say no more than their kind.
    struct Ring {
        words: Vec<usize>,
        jobs: Vec<Box<[u32; 16]>>,
        state: State,
        /// Threads' elements of the table, each with a context for drawing.
        seats: Vec<Box<[usize; 8]>>,
        contexts: Vec<Box<[u64; 0x2500]>>,
    }

    impl Ring {
        fn new(read: u32, on: bool) -> Ring {
            Ring::with(read, on, 0)
        }

        /// With `contexts` to lend, if any.
        fn with(read: u32, on: bool, contexts: usize) -> Ring {
            let phases = super::super::places().unwrap().render_phases.as_ref().unwrap();
            let threads = Box::leak(Box::new(8u32));
            let all: Vec<_> = (0..8 + contexts).map(|_| Box::new([0u64; 0x2500])).collect();
            let at = |k: usize| all[k].as_ptr() as usize;
            let seats = (0..8).map(|k| Box::new(std::array::from_fn(|word| if word == 5 { at(k) } else { 0 }))).collect();
            let beside = (contexts > 0).then(|| beside::tests::fake(0, (8..8 + contexts).map(at).collect()));
            let state = State::new(&phases.ring, phases.names, [0, 0, std::ptr::from_ref(threads) as usize], on, beside);
            let mut ring = Ring { words: vec![0; phases.ring.len + 8], jobs: Vec::new(), state, seats, contexts: all };
            ring.set(phases.ring.read_at, read);
            ring
        }

        fn seat(&self, thread: usize) -> usize {
            self.seats[thread].as_ptr() as usize
        }

        fn lock(&self) -> usize {
            self.words.as_ptr() as usize + self.state.ring.slots_before
        }

        fn at(&self, offset: usize) -> u32 {
            // SAFETY: words of ours.
            unsafe { ((self.lock() + offset) as *const u32).read() }
        }

        fn set(&mut self, offset: usize, value: u32) {
            let at = (self.words.as_mut_ptr() as usize + self.state.ring.slots_before + offset) as *mut u32;
            // SAFETY: as above.
            unsafe { at.write(value) };
        }

        /// As the render thread queues them; `None`: a thread that takes it is to sleep.
        fn queue(&mut self, kinds: &[Option<u32>]) {
            let r = self.state.ring;
            for kind in kinds {
                let (read, count) = (self.at(r.read_at) as usize, self.at(r.count_at));
                self.words[(read + 1 + count as usize) % r.len] = kind.map_or(0, |kind| {
                    let mut job = Box::new([0u32; 16]);
                    let number = self.jobs.len() as u32;
                    (job[r.task_id / 4], job[r.number / 4]) = (kind, number);
                    // (From 100 on they are ones that need a context.)
                    self.state.queued(number, number, self.state.beside.is_some() && kind >= 100);
                    let at = job.as_ptr() as usize;
                    self.jobs.push(job);
                    at
                });
                self.set(r.count_at, count + 1);
            }
        }

        /// What a thread of the engine's does once it has the lock: the kind of job it has then, and what we think it has.
        fn take(&mut self) -> (Option<u32>, Option<Took>) {
            self.come(0).expect("something")
        }

        /// The same for one of several threads. `None`: there is nothing for it yet.
        fn come(&mut self, thread: usize) -> Option<(Option<u32>, Option<Took>)> {
            let r = self.state.ring;
            // SAFETY: a ring of ours, and a thread's element whose job is done.
            let took = unsafe {
                if let Some(b) = self.state.beside {
                    b.take_back(self.seat(thread));
                }
                match self.state.take(self.lock(), self.seat(thread)) {
                    Comes::Job(took) => Some(took),
                    Comes::Rest => None,
                    Comes::Later => return None,
                }
            };
            let read = (self.at(r.read_at) + 1) % r.len as u32;
            self.set(r.read_at, read);
            self.set(r.count_at, self.at(r.count_at) - 1);
            let job = self.words[read as usize];
            // SAFETY: a job of ours.
            let of_it = |at: usize| (job != 0).then(|| unsafe { ((job + at) as *const u32).read() });
            if let (Some(b), Some(number)) = (self.state.beside, of_it(r.number)) {
                // (Else a thread stands still in the job as soon as it leaves a mark.)
                assert!(beside::tests::has_its_place(b, number), "job {number} is recorded without a place");
                let speaks = took.and_then(|t| t.speaks_for);
                assert_eq!((speaks, self.seats[thread][6] == 0), if of_it(r.task_id) >= Some(100) { (None, false) } else { (Some(number), true) });
            }
            Some((of_it(r.task_id), took))
        }

        /// The `number`th of a frame's jobs is recorded. (No time goes by here: what is known of its kind stays.)
        fn recorded(&self, took: Took, number: usize) {
            let kind = &self.state.kinds[took.kind];
            let known = [&kind.takes, &kind.ready].map(|v| (v, v.load(Relaxed)));
            self.state.record(took, || ());
            known.iter().for_each(|(v, was)| v.store(*was, Relaxed));
            if let (Some(b), None) = (self.state.beside, took.speaks_for) {
                // SAFETY: a job of ours. (The engine does it for the second context.)
                unsafe { b.nothing(number as u32) };
            }
        }

        /// All of the frame is recorded; the next can begin.
        fn frame_ends(&mut self) {
            if let Some(b) = self.state.beside {
                assert!(beside::tests::frame_ends(b, self.jobs.len() as u32), "the turn did not go past all of the frame's jobs");
            }
            self.jobs.clear();
        }

        fn takes(&self, kinds: &[(usize, u32)]) {
            kinds.iter().for_each(|&(kind, us)| self.state.kinds[kind].takes.store(us, Relaxed));
        }
    }

    #[test]
    fn threads_get_the_longest_across_the_rings_end_and_never_one_of_the_next_frame() {
        for read in [0, 60, 124, 127] {
            let mut ring = Ring::new(read, true);
            ring.takes(&[(1, 10_000), (11, 7_000), (90, 400), (68, 700), (4, 3_100)]);
            ring.queue(&[Some(90), Some(68), Some(68), Some(11), Some(90), Some(1), Some(4), None, None, Some(1)]);
            let kinds: Vec<_> = (0..10).map(|_| ring.take()).collect();
            let took = |kind: usize, ahead| (Some(kind as u32), Some(Took { kind, ahead, passed: false, speaks_for: None }));
            assert_eq!(
                kinds,
                [took(1, true), took(11, true), took(4, true), took(90, false), took(68, false), took(68, false), took(90, false), (None, None), (None, None), took(1, false)],
                "from {read}"
            );
            assert_eq!(ring.state.ahead.load(Relaxed), 3);
        }
        // Switched off, nothing moves.
        let mut ring = Ring::new(3, false);
        ring.takes(&[(1, 10_000)]);
        ring.queue(&[Some(90), Some(1)]);
        assert_eq!([ring.take().0, ring.take().0], [Some(90), Some(1)]);
    }

    #[test]
    fn half_of_the_threads_keep_the_order() {
        let mut ring = Ring::new(9, true);
        ring.takes(&[(1, 9_000), (2, 8_000), (3, 7_000), (4, 6_000), (5, 5_000), (90, 10)]);
        ring.queue(&[Some(90), Some(90), Some(5), Some(4), Some(3), Some(2), Some(1)]);
        let took: Vec<_> = (0..4).map(|_| ring.take().1.unwrap()).collect();
        assert_eq!(took.iter().map(|t| t.kind).collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert_eq!(ring.take().1, Some(Took { kind: 90, ahead: false, passed: false, speaks_for: None }), "four of eight are ahead");
        // One of them is done.
        ring.state.record(took[2], || ());
        assert_eq!(ring.take().1, Some(Took { kind: 5, ahead: true, passed: false, speaks_for: None }));
        assert_eq!(ring.take().1, Some(Took { kind: 90, ahead: false, passed: false, speaks_for: None }));
    }

    #[test]
    fn a_context_goes_with_the_job_that_needs_one() {
        let mut ring = Ring::with(125, true, 3);
        ring.takes(&[(101, 9_000), (102, 8_000), (103, 7_000), (104, 500), (90, 10)]);
        ring.queue(&[Some(104), Some(90), Some(104), Some(101), Some(102), Some(103), None, None, None]);
        let has = |ring: &Ring, thread: usize| ring.seats[thread][6] != 0;
        let took = |kind: usize, ahead, passed| Some((Some(kind as u32), Some(Took { kind, ahead, passed, speaks_for: None })));
        assert_eq!(ring.come(0), took(101, true, true));
        assert_eq!(ring.come(1), took(102, true, true));
        // The third is kept for those in their order.
        assert_eq!(ring.come(2), took(104, false, false));
        assert_eq!([0, 1, 2].map(|k| has(&ring, k)), [true; 3]);
        // Nobody has one to spare: what needs none goes first, and behind it there is only sleep.
        let Some((Some(90), Some(last))) = ring.come(3) else { panic!("not the 90") };
        assert_eq!((last, has(&ring, 3)), (Took { kind: 90, ahead: false, passed: false, speaks_for: Some(1) }, false));
        assert_eq!(ring.come(4), Some((None, None)));
        // Whoever is done gives it back, and takes the next.
        ring.state.record(Took { kind: 104, ahead: false, passed: false, speaks_for: None }, || ());
        assert_eq!(ring.come(2), took(104, false, false));
        ring.state.record(Took { kind: 101, ahead: true, passed: true, speaks_for: None }, || ());
        assert_eq!(ring.come(0), took(103, false, false));
        assert_eq!((ring.state.beside.unwrap().free(), [0, 1, 2, 3, 4].map(|k| has(&ring, k))), (0, [true, true, true, false, false]));
        for thread in 0..3 {
            let empty = ring.come(thread);
            assert!(thread == 2 || empty == Some((None, None)), "{empty:?}");
            if thread == 1 {
                ring.queue(&[Some(90)]);
            }
        }
        assert_eq!((ring.state.beside.unwrap().free(), ring.contexts.len()), (3, 11));
    }

    #[test]
    fn a_thread_looks_again_as_long_as_the_frame_is_not_whole() {
        let mut ring = Ring::with(0, true, 1);
        ring.takes(&[(101, 9_000), (102, 9_000)]);
        ring.queue(&[Some(101), Some(102)]);
        assert!(ring.come(0).unwrap().1.is_some());
        assert_eq!(ring.come(1), None, "there may be something without a context yet");
        ring.queue(&[Some(90)]);
        assert_eq!(ring.come(1).unwrap().0, Some(90));
        assert_eq!(ring.come(0).unwrap().0, Some(102));
    }

    /// Whole frames on eight threads that take what [`State::take`] gives them, in steps of a tenth of a millisecond: when the last job is done.
    fn frames(ring: &mut Ring, jobs: &[(u32, u32)], frames: usize) -> Vec<u32> {
        let mut ends = Vec::new();
        for _ in 0..frames {
            let queue: Vec<_> = jobs.iter().map(|&(kind, _)| Some(kind)).chain((0..8).map(|_| None)).collect();
            ring.queue(&queue);
            // Until when each thread is in a job, and which.
            let mut threads: [Option<(u32, Option<(Took, usize)>)>; 8] = [Some((0, None)); 8];
            let (mut now, mut end, mut done) = (0, 0, Vec::new());
            while threads.iter().any(Option::is_some) {
                for k in 0..8 {
                    let Some((until, took)) = threads[k] else { continue };
                    if until > now {
                        continue;
                    }
                    if let Some((took, job)) = took {
                        ring.recorded(took, job);
                        end = end.max(until);
                    }
                    threads[k] = match ring.come(k) {
                        None => Some((now + 1, None)),
                        Some((None, _)) => None,
                        Some((Some(kind), took)) => {
                            let k = jobs.iter().enumerate().position(|(i, j)| j.0 == kind && !done.contains(&i)).unwrap();
                            done.push(k);
                            Some((now + jobs[k].1, took.map(|t| (t, k))))
                        }
                    };
                }
                now += 1;
            }
            assert_eq!(done.len(), jobs.len(), "every job once");
            let state = (ring.state.ahead.load(Relaxed), ring.state.passed.load(Relaxed), ring.state.beside.map_or(0, Beside::free));
            assert_eq!(state, (0, 0, ring.state.beside.map_or(0, Beside::contexts)), "everything given back");
            ring.frame_ends();
            ends.push(end);
        }
        ends
    }

    /// The worst there can be: no job is done before all older ones are, however far ahead of them its thread took it. Whether the frame comes to its end.
    fn comes_to_an_end(ring: &mut Ring, jobs: &[u32]) -> bool {
        let queue: Vec<_> = jobs.iter().map(|&kind| Some(kind)).chain((0..8).map(|_| None)).collect();
        ring.queue(&queue);
        // What each thread has: nothing yet, or a job, by its place in the frame. (`None`: it is done for the frame.)
        let mut threads: [Option<Option<(usize, Took)>>; 8] = [Some(None); 8];
        let mut done = vec![false; jobs.len()];
        while threads.iter().any(Option::is_some) {
            let mut moved = false;
            for k in 0..8 {
                let Some(has) = threads[k] else { continue };
                if let Some((job, took)) = has {
                    if done[..job].contains(&false) {
                        continue;
                    }
                    done[job] = true;
                    moved = true;
                    ring.recorded(took, job);
                }
                threads[k] = match ring.come(k) {
                    None => Some(None),
                    Some((None, _)) => None,
                    Some((Some(kind), took)) => Some(Some((jobs.iter().position(|j| *j == kind).unwrap(), took.unwrap()))),
                };
                moved |= !matches!(threads[k], Some(None));
            }
            if !moved {
                return false;
            }
        }
        ring.frame_ends();
        done.iter().all(|d| *d)
    }

    #[test]
    fn no_choice_leaves_a_frame_standing() {
        let mut seed = 0x9E37_79B9u32;
        let mut any = |below: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % below
        };
        for round in 0..3_000 {
            let (contexts, on) = (round % 5, round % 7 != 0);
            let mut ring = Ring::with(any(128), on, contexts);
            // Each job is a kind of its own; from 100 on they are ones that need a context: from none of them to nearly all.
            let often = any(11);
            let jobs: Vec<u32> = (0..12 + any(60)).map(|n| if any(10) < often { 100 + n } else { n }).collect();
            for &kind in &jobs {
                let long = any(4) == 0;
                ring.takes(&[(kind as usize, if long { 3_000 + any(12_000) } else { any(3_000) })]);
            }
            assert!(comes_to_an_end(&mut ring, &jobs), "round {round}: {contexts} contexts, {jobs:?}");
        }
    }

    #[test]
    fn a_frame_with_three_contexts_is_hardly_longer() {
        // The city as measured (tenths of a millisecond); from 100 on those that record dispatches beside the drawing, the lighting (130) and the water (120).
        let city = [
            (1, 20), (2, 7), (3, 2), (100, 7), (100, 8), (101, 16), (4, 31), (5, 5), (6, 10), (7, 36), (102, 19), (103, 14), (8, 11), (9, 7), (10, 5), (104, 29), (11, 23),
            (12, 3), (13, 2), (14, 5), (14, 5), (14, 5), (14, 5), (15, 27), (105, 11), (106, 4), (16, 23), (107, 16), (130, 98), (17, 11), (120, 65), (18, 22), (19, 21),
            (20, 14), (21, 17), (22, 5),
        ];
        let run = |on: bool, contexts: usize| {
            let mut ring = Ring::with(0, on, contexts);
            city.iter().for_each(|&(kind, tenths)| ring.takes(&[(kind as usize, tenths * 100)]));
            // (All can begin at once here.)
            *frames(&mut ring, &city, 3).iter().max().unwrap()
        };
        assert!(run(true, 0) <= 103, "{}", run(true, 0));
        assert!(run(true, 3) <= 110, "{}", run(true, 3));
        assert!(run(false, 3) >= run(true, 3), "{}", run(false, 3));
        // However few there are, every frame ends.
        assert!(run(true, 1) >= 98 + 65 && run(false, 1) >= 98 + 65);
    }

    #[test]
    fn a_long_job_goes_before_others_only_while_it_is_recorded() {
        // SAFETY: the thread's own.
        let rank = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let ring = Ring::new(0, true);
        ring.takes(&[(1, LONG), (2, LONG - 1)]);
        let own = rank();
        let took = |kind: usize| Took { kind, ahead: false, passed: false, speaks_for: None };
        assert!(ring.state.record(took(1), rank) > own);
        assert_eq!(rank(), own);
        assert_eq!(ring.state.record(took(2), rank), own);
        let off = Ring::new(0, false);
        off.takes(&[(1, LONG)]);
        assert_eq!(off.state.record(took(1), rank), own);
    }

    #[test]
    fn the_log_says_what_ended_the_frames() {
        let ring = Ring::new(0, true);
        let s = &ring.state;
        assert_eq!(s.line(), None);
        for _ in 0..4 {
            s.begins();
            s.jobs.store(2, Relaxed);
            s.record(Took { kind: 200, ahead: false, passed: false, speaks_for: None }, || ());
            s.record(Took { kind: 1, ahead: false, passed: false, speaks_for: None }, || std::thread::sleep(std::time::Duration::from_millis(3)));
        }
        s.begins();
        let line = s.line().unwrap();
        assert!(line.starts_with("recording: 4 frames of 2 jobs; all done "), "{line}");
        assert!(line.contains("last done: lighting 100 %; the longest: lighting "), "{line}");
        assert_eq!(s.line(), None);
    }
}
