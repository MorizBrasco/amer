// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Clancy / Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! New structures of the game's files wait for their turn while the engine's room for structures is full ([`Turns`]).
//!
//! The engine counts the bytes of what rays may hit in a frame and has a most for them. One that was there in the last frame and finds no room is left out
//! of this one, and its structure is given back; a new one of a file comes in without a look at the room, up to 256 in a frame. So with the room full each
//! new one pushes out another, which is itself new in the next frame: thousands were built a second for the same few hundred too many, and what is given
//! back keeps its memory for [`FRAMES`](super::super::field::FRAMES) more.
//!
//! Here most of the new ones are told what the engine tells those above its 256: not in this frame. There is no room for all of them either way, so rays see
//! as much as they did; what they see only stays the same from one frame to the next. What is drawn directly has nothing to do with any of it.
//!
//! The few that come in go through the engine's order like all others. One that stands so far behind that there is no room for it is out again in the next
//! frame, and is new again. So one that is new again soon after it came in waits for a while, twice as long each time ([`Tried`]).
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// So many new ones come in with every frame however full it is, so that what rays see goes on following the player.
const ALWAYS: u64 = 16;

/// Whether the engine's room is full: a 32nd is kept for what the engine makes itself (cars, people), which does look at the room and stays out if it finds
/// none.
fn is_full(counted: u64, most: u64) -> bool {
    counted + most / 32 >= most
}

/// Whether one more new structure of a file waits, with so many `let_in` in this frame. (A card with room for what is given back takes all, as the engine
/// wants it.)
fn has_to_wait(let_in: u64, full: bool, short: bool) -> bool {
    full && short && let_in >= ALWAYS
}

/// Whether the card still counts as short of memory in the next frame, as it `was` or `is`: until there is room for new ones. (Less is given back while they
/// wait. If that were enough for all to come in again, memory would go up and down for as long as the player stands there.)
fn stays_short(was: bool, is: bool, full: bool) -> bool {
    full && (was || is)
}

/// How long one waits that is new again soon after it came in, at first and at the most.
const AGAIN: Duration = Duration::from_millis(500);
const AGAIN_MOST: Duration = Duration::from_secs(4);

/// When one came in last, and how long it waits if it is new again by then.
#[derive(Clone, Copy)]
struct Tried {
    when: Instant,
    waits: Duration,
}

/// Files' structures that came in lately, by the engine's object of the file.
#[derive(Default)]
struct Lately {
    now: Option<Instant>,
    tried: HashMap<usize, Tried>,
}

impl Lately {
    /// Whether it came in so short a time ago that it is to wait.
    fn waits(&self, file: usize) -> bool {
        let Some(now) = self.now else { return false };
        self.tried.get(&file).is_some_and(|t| now.saturating_duration_since(t.when) < t.waits)
    }

    fn comes(&mut self, file: usize) {
        let Some(now) = self.now else { return };
        let t = self.tried.entry(file).or_insert(Tried { when: now, waits: AGAIN / 2 });
        // (One that stayed for long begins anew.)
        t.waits = if now.saturating_duration_since(t.when) > 2 * AGAIN_MOST { AGAIN } else { (2 * t.waits).min(AGAIN_MOST) };
        t.when = now;
    }

    /// A frame ended.
    fn goes_on(&mut self, now: Instant) {
        self.now = Some(now);
        if self.tried.len() > 4096 {
            self.tried.retain(|_, t| now.saturating_duration_since(t.when) <= 2 * AGAIN_MOST);
        }
    }
}

/// See the module. (The engine goes through a frame's structures on one thread.)
#[derive(Default)]
pub(super) struct Turns {
    on: bool,
    short: AtomicBool,
    /// The bytes the engine had counted when the last frame's were all there, and those of new ones of files since.
    counted: AtomicU64,
    came: AtomicU64,
    /// New ones of files in this frame: those that were let in, and those that wait.
    let_in: AtomicU64,
    waiting: AtomicU64,
    lately: Mutex<Lately>,
}

impl Turns {
    pub(super) fn new(on: bool) -> Turns {
        Turns { on, ..Default::default() }
    }

    /// Whether a new structure of a file, which the engine is about to take into the frame, waits for a later one. `most`: the bytes there is room for;
    /// `short`: the card's memory is; `file`: which one it is.
    pub(super) fn waits(&self, file: usize, most: u64, short: bool) -> bool {
        let full = is_full(self.counted.load(Relaxed) + self.came.load(Relaxed), most);
        let short = short || self.short.load(Relaxed);
        let mut lately = self.lately.lock().unwrap_or_else(|e| e.into_inner());
        let waits = self.on && (has_to_wait(self.let_in.load(Relaxed), full, short) || full && short && lately.waits(file));
        if !waits && self.on && short {
            lately.comes(file);
        }
        if waits { &self.waiting } else { &self.let_in }.fetch_add(1, Relaxed);
        waits
    }

    /// One that was let in has so many bytes.
    pub(super) fn came(&self, bytes: u64) {
        self.came.fetch_add(bytes, Relaxed);
    }

    /// A frame's structures are all there, with so many bytes `counted` of at `most` so many. How many waited in it.
    pub(super) fn ended(&self, counted: u64, most: u64, short: bool, now: Instant) -> u64 {
        self.lately.lock().unwrap_or_else(|e| e.into_inner()).goes_on(now);
        let [_, let_in, waited] = [&self.came, &self.let_in, &self.waiting].map(|n| n.swap(0, Relaxed));
        // (The engine empties its lists in other places too. A frame without anything says nothing of the next.)
        if counted != 0 || let_in != 0 || waited != 0 {
            self.counted.store(counted, Relaxed);
            self.short.store(stays_short(self.short.load(Relaxed), short, is_full(counted, most)), Relaxed);
        }
        waited
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOST: u64 = 250 << 20;
    const ONE: u64 = 140 << 10;

    /// So many new ones come in a frame: how many were let in. The frame ends with `counted` bytes.
    fn frame(t: &Turns, new: u64, short: bool, counted: u64) -> u64 {
        // (Others each time.)
        static FILE: AtomicU64 = AtomicU64::new(0);
        let mut let_in = 0;
        for _ in 0..new {
            if !t.waits(FILE.fetch_add(1, Relaxed) as usize, MOST, short) {
                t.came(ONE);
                let_in += 1;
            }
        }
        assert_eq!(t.ended(counted, MOST, short, Instant::now()), new - let_in);
        let_in
    }

    #[test]
    fn new_ones_wait_only_where_the_room_is_full_and_the_card_is_short() {
        assert!(has_to_wait(ALWAYS, true, true) && !has_to_wait(ALWAYS - 1, true, true));
        assert!(!has_to_wait(ALWAYS, false, true) && !has_to_wait(ALWAYS, true, false));
        assert!(is_full(243 << 20, MOST) && !is_full(242 << 20, MOST) && is_full(0, 0));
        assert!(stays_short(true, false, true) && stays_short(false, true, true) && !stays_short(true, true, false) && !stays_short(false, false, true));
    }

    #[test]
    fn a_full_room_lets_a_few_in_with_every_frame_until_there_is_room_again() {
        let t = Turns::new(true);
        assert_eq!(frame(&t, 200, true, 100 << 20), 200);
        assert_eq!(frame(&t, 200, false, MOST), 200);
        assert_eq!(frame(&t, 200, false, MOST), 200);
        assert_eq!(frame(&t, 200, true, MOST), ALWAYS);
        assert_eq!(frame(&t, 200, false, MOST), ALWAYS);
        assert_eq!(frame(&t, 5, false, MOST), 5);
        assert_eq!(frame(&t, 200, false, 100 << 20), ALWAYS);
        assert_eq!(frame(&t, 200, false, MOST), 200);
        assert_eq!(frame(&t, 200, false, MOST), 200);
    }

    #[test]
    fn a_frame_fills_the_room_that_is_left_and_not_more() {
        let t = Turns::new(true);
        assert_eq!(frame(&t, 1, true, 230 << 20), 1);
        let let_in = frame(&t, 256, true, 242 << 20);
        assert!((230 << 20) + let_in * ONE < MOST && (230 << 20) + let_in * ONE + MOST / 32 >= MOST, "{let_in}");
        assert_eq!(frame(&t, 0, true, MOST), 0);
        assert_eq!((t.ended(0, MOST, false, Instant::now()), frame(&t, 40, false, MOST)), (0, ALWAYS));
    }

    #[test]
    fn one_that_found_no_room_does_not_come_back_with_every_frame() {
        let t = Turns::new(true);
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        t.ended(MOST, MOST, true, start);
        let mut came = Vec::new();
        for n in 1..=600u64 {
            came.push((0..10).filter(|file| !t.waits(*file, MOST, true)).count());
            t.ended(MOST, MOST, true, at(n * 1000 / 60));
        }
        assert_eq!((came[0], came[1..30].iter().sum::<usize>()), (10, 0), "once, then not for half a second");
        let all: usize = came.iter().sum();
        assert!((40..=60).contains(&all), "{all} for 6000");
        assert!(!t.waits(77, MOST, true));
        t.ended(MOST / 2, MOST, true, at(10_001));
        assert!((0..10).all(|file| !t.waits(file, MOST, true)));
        t.ended(MOST, MOST, true, at(60_000));
        assert!(!t.waits(3, MOST, true));
        t.ended(MOST, MOST, true, at(60_400));
        assert!(t.waits(3, MOST, true));
        t.ended(MOST, MOST, true, at(60_600));
        assert!(!t.waits(3, MOST, true));
    }

    #[test]
    fn switched_off_nobody_waits() {
        let t = Turns::new(false);
        assert_eq!([frame(&t, 256, true, MOST), frame(&t, 256, true, MOST)], [256; 2]);
    }
}
