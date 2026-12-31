// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What bodies do to the water, each in its own frame.
//!
//! Whatever pushes the water (a swimmer, a boat, a ball) is put on a list, of which there are two for each of two pieces of water: one is written while
//! the other is read, and once a frame a job changes them over and empties the one that is written next. The pass that draws the water writes to them
//! as well, on a thread of its own, and nothing in the engine says whether it does so before the change or after it. When it comes before, what it
//! writes joins the last frame's: that frame has everything twice, and the next has nothing. The water is pushed too hard and then not at all.
//! The engine was made for 30 frames a second on one machine, where the order may always be the same; here it depends on the PC.
//!
//! What the pass writes is kept aside until it is through. If this frame's change has been, it goes to the list; if not, it waits for the change and
//! goes to the list right behind it, before anyone else can. Further, the pass reads how many there are once with the list locked and several times
//! more without; a change in between gives it the other list's number. It gets the first number each time now.
//!
//! The fault, its places and this way out are the PengVIn contributors' (GPL-3.0-or-later; NOTICE.md). `LARP_WATER_ORDER=0` leaves it as it was.

use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize};

/// The two pieces of water, and what lies where in each.
const WATERS: [usize; 2] = [0x0A4D_C080, 0x0A6F_C7E0];
/// Its lock: the upper half says whose it is.
const LOCK: usize = 0x40;
/// A list has room for so many; the engine leaves out what is more.
const ROOM: usize = 0x400;
/// So much of an entry is read when it is put on a list.
const ENTRY: usize = 0xB0;
/// A thread's number for locks, in its block of the engine's thread-local data.
const THREAD: usize = 0x1454;
/// After so many frames without a change none is waited for.
const NO_CHANGE: u64 = 2;

const TAKE_LOCK: usize = 0x4B40;
const LEAVE_LOCK: usize = 0x04D9_DAB0;

/// A function of the engine's we stand before, with its first instructions.
struct Before {
    at: usize,
    is: &'static [u8],
}
/// Puts an entry on the list that is written: (water, entry).
const PUT: Before = Before { at: 0x00ED_0890, is: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54] };
/// Changes the lists over. It comes back with both locks held; its caller leaves them.
const CHANGE: Before = Before { at: 0x0039_5990, is: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28] };
/// Around the pass that draws the water.
const AROUND: Before = Before { at: 0x00A8_DDE0, is: &[0x53, 0x48, 0x83, 0xEC, 0x20] };

/// A call of the engine's that goes to us.
struct Call {
    at: usize,
    is: [u8; 5],
    to: usize,
}
const fn call(at: usize, is: [u8; 5], to: usize) -> Call {
    Call { at, is, to }
}
const PASS: Call = call(0x00A8_DE37, [0xE8, 0x94, 0x5D, 0xB9, 0x01], 0x0262_3BD0);
/// Once a frame, at its end.
const FRAME: Call = call(0x008D_E424, [0xE8, 0x07, 0, 0, 0], 0x008D_E430);
/// How many are on the list that is read: once with the lock, and seven times without.
const COUNT: usize = 0x0062_B420;
const LOCKED: Call = call(0x0062_AEF0, [0xE8, 0x2B, 0x05, 0, 0], COUNT);
const UNLOCKED: [Call; 7] = [
    call(0x0062_AD32, [0xE8, 0xE9, 0x06, 0, 0], COUNT),
    call(0x0088_CF4A, [0xE8, 0xD1, 0xE4, 0xD9, 0xFF], COUNT),
    call(0x0153_4DB0, [0xE8, 0x6B, 0x66, 0x0F, 0xFF], COUNT),
    call(0x00AA_3AAA, [0xE8, 0x71, 0x79, 0xB8, 0xFF], COUNT),
    call(0x01FE_3B4E, [0xE8, 0xCD, 0x78, 0x64, 0xFE], COUNT),
    call(0x00D3_0F0E, [0xE8, 0x0D, 0xA5, 0x8F, 0xFF], COUNT),
    call(0x00D3_0FCF, [0xE8, 0x4C, 0xA4, 0x8F, 0xFF], COUNT),
];

// ---- The order --------------------------------------------------------------------------------------------------------------------------------

/// What is done with what a pass wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Then {
    /// To the list: this frame's change has been.
    Now,
    /// It waits for the change.
    Wait,
    /// To the list, and before it what still waits: there are no changes any more (a loading screen, the pause menu).
    All,
}

/// Which pass has the list that is written now, and which one waits. Only touched with both locks held.
#[derive(Debug)]
struct Order {
    /// At which frame the last change was; none before the first.
    changed: Option<u64>,
    /// Whether a pass's are on the list since then.
    taken: bool,
    waits: bool,
}

impl Order {
    const NEW: Self = Self { changed: None, taken: false, waits: false };

    /// A pass that began in frame `began` is through; it is frame `now`.
    fn through(&mut self, began: u64, now: u64) -> Then {
        let Some(changed) = self.changed else { return Then::Now };
        if now >= changed + NO_CHANGE {
            (self.taken, self.waits) = (false, false);
            return Then::All;
        }
        if changed >= began && !self.taken {
            self.taken = true;
            return Then::Now;
        }
        if self.waits {
            // (Two at once cannot wait: the second goes the engine's way.)
            return Then::Now;
        }
        self.waits = true;
        Then::Wait
    }

    /// The lists have changed over; whether something waited for that.
    fn change(&mut self, now: u64) -> bool {
        self.changed = Some(now);
        self.taken = std::mem::take(&mut self.waits);
        self.taken
    }
}

/// The first number of each water a pass was given, if one goes on.
#[derive(Clone, Copy, Default)]
struct Counts {
    on: bool,
    first: [Option<i32>; 2],
}

impl Counts {
    fn locked(&mut self, water: usize, count: i32) {
        if self.on {
            self.first[water] = Some(count);
        }
    }
    fn unlocked(&self, water: usize, count: i32) -> i32 {
        self.first[water].filter(|_| self.on).unwrap_or(count)
    }
}

// ---- What is kept -----------------------------------------------------------------------------------------------------------------------------

/// (The engine reads it sixteen bytes at once, from an even address.)
#[derive(Clone, Copy)]
#[repr(C, align(16))]
struct Entry([u8; ENTRY]);

type Kept = Vec<(usize, Entry)>;

struct State {
    order: Order,
    waiting: Kept,
}

static STATE: Mutex<State> = Mutex::new(State { order: Order::NEW, waiting: Vec::new() });
static ON: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);
/// Since the last line: passes that wrote something, how many of them came before their change, and numbers read without the lock that were others.
static PASSES: AtomicU32 = AtomicU32::new(0);
static EARLY: AtomicU32 = AtomicU32::new(0);
static OTHERS: AtomicU32 = AtomicU32::new(0);
static PUT_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static CHANGE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static AROUND_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static OPEN: Cell<bool> = const { Cell::new(false) };
    static KEPT: RefCell<Kept> = const { RefCell::new(Vec::new()) };
    static COUNTS: Cell<Counts> = const { Cell::new(Counts { on: false, first: [None; 2] }) };
}

/// Not the locks we took them for: everything goes the engine's way from here on.
fn give_up(why: &str) {
    if ON.swap(false, Relaxed) {
        tracing::warn!("water: {why}; what bodies do to it goes the engine's own way from here on");
    }
}

fn water(at: usize) -> Option<usize> {
    WATERS.iter().position(|rva| BASE.load(Relaxed) + rva == at)
}

/// # Safety
/// `f` is a function of the engine's that takes one argument.
unsafe fn one(f: usize, a: usize) -> usize {
    // SAFETY: by contract.
    unsafe { std::mem::transmute::<usize, extern "win64" fn(usize) -> usize>(f)(a) }
}
/// # Safety
/// `f` is a function of the engine's that takes two.
unsafe fn two(f: usize, a: usize, b: usize) -> usize {
    // SAFETY: by contract.
    unsafe { std::mem::transmute::<usize, extern "win64" fn(usize, usize) -> usize>(f)(a, b) }
}

/// Whether this thread has both locks, as it should.
fn both_ours() -> bool {
    let (base, block) = (BASE.load(Relaxed), super::thread_block());
    if block == 0 {
        return false;
    }
    // SAFETY: fields of the engine's data and of this thread's block of it.
    unsafe {
        let me = (*((block + THREAD) as *const AtomicU32)).load(Relaxed);
        me != 0 && me != u32::MAX && WATERS.iter().all(|rva| ((*((base + rva + LOCK) as *const AtomicU64)).load(Relaxed) >> 32) as u32 == me)
    }
}

/// Puts them on the lists in the engine's own way. Both locks are held (a thread may take one it has).
fn put_all(all: &Kept) {
    let (base, put) = (BASE.load(Relaxed), PUT_ORIGINAL.load(Acquire));
    for (water, entry) in all {
        // SAFETY: the engine's function, a water of its own and an entry as it got it.
        unsafe { two(put, base + WATERS[*water], entry.0.as_ptr() as usize) };
    }
}

/// A pass that began in frame `began` is through.
fn through(kept: &mut Kept, began: u64) {
    let base = BASE.load(Relaxed);
    let locks = WATERS.map(|rva| base + rva + LOCK);
    // SAFETY: the engine's locks and its functions for them, taken in the order the change takes them.
    unsafe { locks.iter().for_each(|&lock| _ = one(base + TAKE_LOCK, lock)) };
    PASSES.fetch_add(1, Relaxed);
    let mut before = Vec::new();
    let mut then = Then::Now;
    if !both_ours() {
        give_up("its locks are not as they were found to be");
    } else if ON.load(Relaxed)
        && let Ok(mut state) = STATE.try_lock()
    {
        then = state.order.through(began, FRAMES.load(Relaxed));
        match then {
            Then::Now => {}
            Then::All => before = std::mem::take(&mut state.waiting),
            Then::Wait => std::mem::swap(&mut state.waiting, kept),
        }
    }
    if then == Then::Wait {
        EARLY.fetch_add(1, Relaxed);
    } else {
        put_all(&before);
        put_all(kept);
    }
    // SAFETY: as above.
    unsafe { locks.iter().rev().for_each(|&lock| _ = one(base + LEAVE_LOCK, lock)) };
    kept.clear();
}

// ---- In the engine's places -------------------------------------------------------------------------------------------------------------------

extern "win64" fn pass(a: usize, b: usize, c: usize, d: usize) -> usize {
    let began = FRAMES.load(Relaxed);
    let ours = ON.load(Relaxed) && !OPEN.replace(true);
    // SAFETY: the function the call went to.
    let said = unsafe { std::mem::transmute::<usize, extern "win64" fn(usize, usize, usize, usize) -> usize>(BASE.load(Relaxed) + PASS.to)(a, b, c, d) };
    if ours {
        OPEN.set(false);
        let mut kept = KEPT.take();
        if !kept.is_empty() {
            through(&mut kept, began);
        }
        KEPT.set(kept);
    }
    said
}

extern "win64" fn put(at: usize, entry: usize) -> usize {
    if OPEN.get()
        && entry != 0
        && let Some(water) = water(at)
    {
        let kept = KEPT.with_borrow_mut(|kept| {
            let room = kept.len() < 2 * ROOM;
            if room {
                // SAFETY: the entry the engine hands over, of which it reads so much itself.
                kept.push((water, Entry(unsafe { (entry as *const [u8; ENTRY]).read_unaligned() })));
            }
            room
        });
        if kept {
            return 0;
        }
    }
    // SAFETY: the engine's own function.
    unsafe { two(PUT_ORIGINAL.load(Acquire), at, entry) }
}

extern "win64" fn change(at: usize) -> usize {
    // SAFETY: the engine's own function.
    let said = unsafe { one(CHANGE_ORIGINAL.load(Acquire), at) };
    if ON.load(Relaxed) && water(at) == Some(0) {
        if !both_ours() {
            give_up("the change of its lists does not hold the locks it should");
        }
        let mut waited = Vec::new();
        if let Ok(mut state) = STATE.try_lock()
            && state.order.change(FRAMES.load(Relaxed))
        {
            waited = std::mem::take(&mut state.waiting);
        }
        put_all(&waited);
    }
    said
}

extern "win64" fn frame() -> usize {
    // SAFETY: the function the call went to, which takes nothing.
    let said = unsafe { std::mem::transmute::<usize, extern "win64" fn() -> usize>(BASE.load(Relaxed) + FRAME.to)() };
    FRAMES.fetch_add(1, Relaxed);
    said
}

extern "win64" fn around(a: usize) -> usize {
    let outer = COUNTS.replace(Counts { on: ON.load(Relaxed), first: [None; 2] });
    // SAFETY: the engine's own function.
    let said = unsafe { one(AROUND_ORIGINAL.load(Acquire), a) };
    COUNTS.set(outer);
    said
}

fn count(at: usize) -> i32 {
    // SAFETY: the function the calls went to.
    unsafe { one(BASE.load(Relaxed) + COUNT, at) as i32 }
}

extern "win64" fn count_locked(at: usize) -> i32 {
    let is = count(at);
    if let Some(water) = water(at) {
        let mut counts = COUNTS.get();
        counts.locked(water, is);
        COUNTS.set(counts);
    }
    is
}

extern "win64" fn count_unlocked(at: usize) -> i32 {
    let is = count(at);
    let gets = water(at).map_or(is, |water| COUNTS.get().unlocked(water, is));
    if gets != is {
        OTHERS.fetch_add(1, Relaxed);
    }
    gets
}

/// How often the order was not the right one, for the log; nothing while no pass wrote anything.
pub(crate) fn line() -> Option<String> {
    let passes = PASSES.swap(0, Relaxed);
    let (early, others) = (EARLY.swap(0, Relaxed), OTHERS.swap(0, Relaxed));
    (passes != 0 || others != 0).then(|| {
        format!("water: what is in it was pushed by {passes} passes, {early} of them before the lists changed over (they waited); {others} numbers were another list's")
    })
}

/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if std::env::var("LARP_WATER_ORDER").is_ok_and(|v| v.trim() == "0") {
        tracing::info!("water: what bodies do to it goes the engine's own way (LARP_WATER_ORDER=0)");
        return Ok(());
    }
    // SAFETY: by contract; all of them are compared before the first is changed.
    let as_found = |at: usize, is: &[u8]| unsafe { std::slice::from_raw_parts((base + at) as *const u8, is.len()) } == is;
    let calls = [(&PASS, pass as *const () as usize), (&FRAME, frame as *const () as usize), (&LOCKED, count_locked as *const () as usize)]
        .into_iter()
        .chain(UNLOCKED.iter().map(|call| (call, count_unlocked as *const () as usize)));
    let functions = [
        (&PUT, put as *const () as usize, &PUT_ORIGINAL),
        (&CHANGE, change as *const () as usize, &CHANGE_ORIGINAL),
        (&AROUND, around as *const () as usize, &AROUND_ORIGINAL),
    ];
    if let Some(at) = calls.clone().map(|(call, _)| (call.at, &call.is[..])).chain(functions.iter().map(|(f, ..)| (f.at, f.is))).find(|(at, is)| !as_found(*at, is)) {
        tracing::warn!("water: something, a mod perhaps, has changed the place at +{:#x} before us; what bodies do to the water goes its own way", at.0);
        return Ok(());
    }
    BASE.store(base, Release);
    // SAFETY: by contract; each of ours has the signature of what it stands for.
    unsafe {
        for (f, ours, original) in functions {
            larp_loader::detour(base + f.at, f.is, &[], ours, original).map_err(|e| format!("the engine: what bodies do to the water, at +{:#x}: {e}", f.at))?;
        }
        for (call, ours) in calls {
            larp_loader::call_site(base + call.at, &call.is, ours).map_err(|e| format!("the engine: what bodies do to the water, at +{:#x}: {e}", call.at))?;
        }
    }
    ON.store(true, Release);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_calls_go_where_they_are_said_to() {
        for call in [&PASS, &FRAME, &LOCKED].into_iter().chain(&UNLOCKED) {
            let by = i32::from_le_bytes(call.is[1..].try_into().unwrap());
            assert_eq!((call.is[0], (call.at + 5).wrapping_add_signed(by as isize)), (0xE8, call.to), "{:#x}", call.at);
        }
    }

    /// Runs frames, each with the pass before (`true`) or behind its change, and says how many passes' entries each list had when it was read.
    fn read(early: &[bool], keeps_order: bool) -> Vec<u32> {
        let (mut order, mut waiting, mut written, mut read) = (Order::NEW, 0, 0, Vec::new());
        order.change(0);
        for (frame, &early) in (1u64..).zip(early) {
            let mut change = |order: &mut Order, written: &mut u32, waiting: &mut u32| {
                read.push(*written);
                *written = 0;
                if order.change(frame) {
                    *written += std::mem::take(waiting);
                }
            };
            if !early {
                change(&mut order, &mut written, &mut waiting);
            }
            match if keeps_order { order.through(frame, frame) } else { Then::Now } {
                Then::Wait => waiting += 1,
                Then::Now => written += 1,
                Then::All => written += 1 + std::mem::take(&mut waiting),
            }
            if early {
                change(&mut order, &mut written, &mut waiting);
            }
        }
        read
    }

    #[test]
    fn every_frame_has_one_passs_wherever_it_came() {
        // The first list read is of the time before.
        let turns = [false, false, true, true, false, true, false, false, true, false];
        assert_eq!(read(&turns, true), [0, 1, 1, 1, 1, 1, 1, 1, 1, 1]);
        assert_eq!(read(&turns, false), [0, 1, 2, 1, 0, 2, 0, 1, 2, 0], "the mistake: twice, then nothing");
    }

    #[test]
    fn nothing_waits_for_a_change_that_does_not_come() {
        let mut order = Order::NEW;
        assert_eq!(order.through(1, 1), Then::Now, "before the first change");
        order.change(5);
        assert_eq!(order.through(6, 6), Then::Wait);
        assert_eq!(order.through(6, 6), Then::Now, "a second one goes the engine's way");
        assert_eq!(order.through(7, 7), Then::All);
        assert!(!order.change(8), "nothing is left to wait");
    }

    #[test]
    fn a_pass_gets_the_first_number_each_time() {
        let mut counts = Counts::default();
        counts.locked(0, 7);
        assert_eq!(counts.unlocked(0, 3), 3, "outside of a pass as it is");
        counts.on = true;
        counts.locked(0, 7);
        assert_eq!((counts.unlocked(0, 3), counts.unlocked(1, 4)), (7, 4));
    }
}
