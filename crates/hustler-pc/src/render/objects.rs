//! What the engine takes for the API's queues, lists and fences (`docs/PC_RENDER.md`, "Submission"), and what every object of ours for it is
//! made of. The device that gives them out is [`super::device`].
//!
//! It calls them by their places in the console's tables of methods. With its graphics functions replaced it needs few: a list begins anew
//! and is closed, waits for a word and writes one; a queue is given lists, signals a fence and shows a picture; a fence says where its word
//! is. Those are here. A call of any other is said once in the log, with its place in the table and who made it.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::AcqRel, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use super::engine;
use super::labels;
use super::screen::{Plane, Screen};
use super::submit::{Order, QUEUES, Submission, Word, lock};
use crate::title::get;

pub(super) type Method = *const ();
pub(super) const DONE: i32 = 0;
pub(super) const NOT_THERE: i32 = 0x8000_4001_u32 as i32;
const NOT_FOUND: i32 = 0x887A_0002_u32 as i32;

#[repr(transparent)]
pub(super) struct Table<const N: usize>(pub(super) [Method; N]);
// SAFETY: addresses of functions.
unsafe impl<const N: usize> Sync for Table<N> {}

/// What each of them begins with, as the engine's code has it.
#[repr(C)]
pub(super) struct Head {
    table: *const Method,
    /// The device's number and marks of the runtime's: none.
    bits: u32,
    pub(super) references: AtomicU32,
}

impl Head {
    pub(super) const fn new<const N: usize>(table: &'static Table<N>) -> Head {
        Head { table: table.0.as_ptr(), bits: 0, references: AtomicU32::new(1) }
    }
}

/// The object at an address the engine has for one, if it is of the kind that has this table.
///
/// # Safety
/// There is an object of the engine's, which begins like all of them, or nothing (0). `T` is what the objects with the table are, from their
/// head on.
#[inline]
pub(super) unsafe fn one_of<'a, T, const N: usize>(object: usize, table: &'static Table<N>) -> Option<&'a T> {
    // SAFETY: the caller's; the table is what tells ours from others.
    unsafe { (object != 0 && get::<*const Method>(object) == table.0.as_ptr()).then(|| &*(object as *const T)) }
}

// SAFETY: a table that is there for good, and a count.
unsafe impl Send for Head {}
// SAFETY: as above.
unsafe impl Sync for Head {}

/// The image's address, for the log.
static BASE: AtomicUsize = AtomicUsize::new(0);
const KINDS: [&str; 10] = ["list", "memory of lists", "queue", "fence", "device", "resource", "heap of views", "pipeline", "thing it only keeps", "display"];
const LIST: usize = 0;
const MEMORY: usize = 1;
const QUEUE: usize = 2;
const FENCE: usize = 3;
pub(super) const DEVICE: usize = 4;
pub(super) const RESOURCE: usize = 5;
pub(super) const HEAP: usize = 6;
pub(super) const PIPELINE: usize = 7;
pub(super) const THING: usize = 8;
pub(super) const DISPLAY: usize = 9;

/// A method nobody was seen to call.
pub(super) extern "system" fn missing<const KIND: usize, const PLACE: usize>(_: usize) -> i32 {
    static SAID: [[AtomicBool; 160]; KINDS.len()] = [const { [const { AtomicBool::new(false) }; 160] }; KINDS.len()];
    if !SAID[KIND][PLACE].swap(true, Relaxed) {
        let from = engine::called_from(BASE.load(Relaxed));
        tracing::warn!("PC renderer: the engine calls method {:#x} of a {}, which ours does not have (from +{from:#x})", PLACE * 8, KINDS[KIND]);
    }
    NOT_THERE
}

/// A table of `missing`, ten places for each number.
macro_rules! none {
    ($kind:ident: $($ten:literal)*) => {{
        use $crate::render::objects::{Method, missing};
        [$(
            missing::<$kind, { $ten * 10 }> as Method, missing::<$kind, { $ten * 10 + 1 }> as Method,
            missing::<$kind, { $ten * 10 + 2 }> as Method, missing::<$kind, { $ten * 10 + 3 }> as Method,
            missing::<$kind, { $ten * 10 + 4 }> as Method, missing::<$kind, { $ten * 10 + 5 }> as Method,
            missing::<$kind, { $ten * 10 + 6 }> as Method, missing::<$kind, { $ten * 10 + 7 }> as Method,
            missing::<$kind, { $ten * 10 + 8 }> as Method, missing::<$kind, { $ten * 10 + 9 }> as Method,
        )*]
    }};
}
pub(super) use none;

/// What every object has: references, names, data somebody may hang on it.
pub(super) const fn object<T, const N: usize>(mut f: [Method; N]) -> [Method; N] {
    f[0] = itself as Method;
    f[1] = kept as Method;
    f[2] = let_go::<T> as Method;
    f[3] = no_data as Method;
    f[4] = fine as Method;
    f[5] = fine as Method;
    f[6] = fine as Method;
    f
}

/// Every interface it is asked for is the object itself.
extern "system" fn itself(this: &Head, _: usize, out: *mut *const Head) -> i32 {
    kept(this);
    // SAFETY: the engine's place for a pointer.
    unsafe { out.write(this) };
    DONE
}

pub(super) extern "system" fn kept(this: &Head) -> u32 {
    this.references.fetch_add(1, Relaxed) + 1
}

/// (`T` is what begins with this head: the last one to let go of it frees it.)
extern "system" fn let_go<T>(this: *const Head) -> u32 {
    // SAFETY: one of ours, made by [`given`] as a `T`.
    unsafe {
        let left = (*this).references.fetch_sub(1, AcqRel) - 1;
        if left == 0 {
            drop(Box::from_raw(this.cast_mut().cast::<T>()));
        }
        left
    }
}

/// One that is there for good.
pub(super) extern "system" fn stays(this: &Head) -> u32 {
    this.references.fetch_sub(1, Relaxed).saturating_sub(1)
}

extern "system" fn no_data(_: usize) -> i32 {
    NOT_FOUND
}

/// Nothing is to be done for it.
pub(super) extern "system" fn fine(_: usize) -> i32 {
    DONE
}

/// The engine has it from here on.
pub(super) fn given<T>(object: T) -> usize {
    Box::into_raw(Box::new(object)) as usize
}

/// One the engine only keeps and gives back: all that is made of it, others make.
#[repr(C)]
struct Thing {
    head: Head,
    /// Where the console's have what its own code would look at.
    console: [u64; 30],
}

static THINGS: Table<20> = Table(object::<Thing, 20>(none!(THING: 0 1)));

pub(super) fn thing() -> usize {
    given(Thing { head: Head::new(&THINGS), console: [0; 30] })
}

// ---------------------------------------------------------------------------
// Lists
// ---------------------------------------------------------------------------

/// A list of the engine's: what its queue is to do ([`Order`]).
#[repr(C)]
pub(super) struct List {
    head: Head,
    kind: u32,
    /// Where the console's list has its place for the next packet, how far it may write, and what its state is. The engine's own code writes
    /// packets there only as long as there is room: with all of it zero there is none, and it calls the method.
    console: [u64; 300],
    orders: Mutex<Vec<Order>>,
    submission: Arc<Submission>,
}

static LISTS: Table<160> = Table({
    let mut f = object::<List, 160>(none!(LIST: 0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15));
    f[8] = list_kind as Method; // 0x40
    f[9] = fine as Method; // 0x48: closed
    f[10] = begins_anew as Method; // 0x50
    f[71] = writes_note as Method; // 0x238
    f[72] = writes_word as Method; // 0x240
    f[74] = waits as Method; // 0x250
    // The console's shading rate and the image of it, which the engine sets as it takes a list.
    f[126] = fine as Method; // 0x3f0
    f[127] = fine as Method; // 0x3f8
    f[128] = fine as Method; // 0x400
    f[32] = fine as Method; // 0x100: where views lie, which each list of ours knows
    // What is in the caches, and whether earlier work is done: every list of ours begins and ends with that.
    f[131] = fine as Method; // 0x418
    f[132] = fine as Method; // 0x420
    f[139] = begins_anew as Method; // 0x458
    f
});

impl List {
    fn new(kind: u32, submission: Arc<Submission>) -> List {
        List { head: Head::new(&LISTS), kind, console: [0; 300], orders: Mutex::default(), submission }
    }

    /// The list at an address the engine has for one, if it is ours.
    ///
    /// # Safety
    /// There is an object of the engine's, or nothing (0).
    pub(super) unsafe fn at<'a>(object: usize) -> Option<&'a List> {
        // SAFETY: the caller's.
        unsafe { one_of(object, &LISTS) }
    }

    pub(super) fn put(&self, order: Order) {
        lock(&self.orders).push(order);
    }

    fn take(&self) -> Vec<Order> {
        std::mem::take(&mut *lock(&self.orders))
    }
}

impl Drop for List {
    fn drop(&mut self) {
        self.submission.forgotten(self.take());
    }
}

extern "system" fn list_kind(this: &List) -> u32 {
    this.kind
}

extern "system" fn begins_anew(this: &List) -> i32 {
    let left = this.take();
    if !left.is_empty() {
        this.submission.forgotten(left);
    }
    DONE
}

/// The card's clock is asked for with these instead of a value to write; the recorder does that itself.
const CLOCKS: u32 = 3;

extern "system" fn writes_word(this: &List, address: u64, value: u64, _caches: u32, how: u32) {
    if how & CLOCKS != 0 {
        missing::<LIST, 72>(0);
        return;
    }
    this.put(Order::Write { address, value });
}

extern "system" fn writes_note(this: &List, address: u64, value: u32) {
    this.put(Order::Note { address, value });
}

/// The comparison of a counter: goes on when the word is at least as much.
const AT_LEAST: u32 = 7;

extern "system" fn waits(this: &List, address: u64, comparison: u32, value: u64) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if comparison != AT_LEAST && !SAID.swap(true, Relaxed) {
        tracing::warn!("PC renderer: a queue of the engine's waits with comparison {comparison}, which is taken for \"at least\"");
    }
    this.put(Order::Wait { address, value });
}

/// The memory of the engine's lists: theirs have next to nothing in it.
#[repr(C)]
struct Memory(Head);

static MEMORIES: Table<20> = Table({
    let mut f = object::<Memory, 20>(none!(MEMORY: 0 1));
    f[8] = fine as Method; // 0x40: emptied
    f[9] = fine as Method; // 0x48: whom to ask for more
    f
});

// ---------------------------------------------------------------------------
// Queues
// ---------------------------------------------------------------------------

/// A queue of the engine's, which is one of the card's.
#[repr(C)]
struct Queue {
    head: Head,
    which: usize,
    submission: Arc<Submission>,
    screen: Arc<Screen>,
}

static QUEUE_TABLE: Table<40> = Table({
    let mut f = object::<Queue, 40>(none!(QUEUE: 0 1 2 3));
    f[10] = runs as Method; // 0x50
    f[11] = fine as Method; // 0x58 to 0x68: marks for profilers
    f[12] = fine as Method;
    f[13] = fine as Method;
    f[16] = signals as Method; // 0x80
    f[18] = clock_rate as Method; // 0x90
    // The console puts the game away and brings it back.
    f[23] = fine as Method; // 0xb8
    f[24] = fine as Method; // 0xc0
    f[32] = shows as Method; // 0x100
    f[34] = signals as Method; // 0x110: with what is to be in the caches
    f[35] = runs as Method; // 0x118: with the frame it is for
    f
});

extern "system" fn runs(this: &Queue, count: u32, lists: *const usize) {
    for i in 0..count as usize {
        // SAFETY: the engine's array of its lists, which are closed.
        if let Some(list) = unsafe { List::at(lists.add(i).read()) } {
            let orders = list.take();
            if !orders.is_empty() {
                this.submission.go(this.which, orders);
            }
        }
    }
    this.submission.sent(this.which);
}

extern "system" fn signals(this: &Queue, fence: &Fence, value: u64) -> i32 {
    if !std::ptr::eq(fence.head.table, FENCES.0.as_ptr()) {
        missing::<QUEUE, 16>(0);
        return NOT_THERE;
    }
    this.submission.signal(this.which, &fence.word, value);
    DONE
}

extern "system" fn clock_rate(this: &Queue, out: *mut u64) -> i32 {
    // SAFETY: a plain query.
    match unsafe { this.submission.queue(this.which).GetTimestampFrequency() } {
        Ok(rate) => {
            // SAFETY: the engine's place for it.
            unsafe { out.write(rate) };
            DONE
        }
        Err(e) => e.code().0,
    }
}

extern "system" fn shows(this: &Queue, planes: u32, first: *const Plane) -> i32 {
    labels::went("presents", this.which, planes.into(), 0);
    // SAFETY: the engine's description of what it shows, which lists it gave its queues before draw.
    unsafe { this.screen.show(planes, first) };
    labels::went("presented", this.which, planes.into(), 0);
    DONE
}

// ---------------------------------------------------------------------------
// Fences
// ---------------------------------------------------------------------------

/// What the engine asks how far a queue is: it reads the word itself.
#[repr(C)]
struct Fence {
    head: Head,
    word: Arc<Word>,
}

static FENCES: Table<20> = Table({
    let mut f = object::<Fence, 20>(none!(FENCE: 0 1));
    f[8] = says as Method; // 0x40
    f[9] = tells as Method; // 0x48
    f[10] = is_set as Method; // 0x50
    f[11] = fine as Method; // 0x58: how it was made
    f[12] = word_at as Method; // 0x60
    f
});

/// A fence for the engine, which begins at `value`.
pub(super) fn fence(value: u64) -> usize {
    let word = Arc::<Word>::default();
    word.reached(value);
    given(Fence { head: Head::new(&FENCES), word })
}

/// The calling thread sleeps until the fence at `fence` is at least at `value`. `false`: that is none of ours.
///
/// # Safety
/// As [`one_of`].
pub(super) unsafe fn wait(fence: usize, value: u64) -> bool {
    // SAFETY: the caller's.
    unsafe { one_of::<Fence, _>(fence, &FENCES) }.map(|f| f.word.wait(value)).is_some()
}

extern "system" fn says(this: &Fence) -> u64 {
    this.word.now()
}

/// (Without an event the call itself is to wait.)
extern "system" fn tells(this: &Fence, value: u64, event: usize) -> i32 {
    labels::went("event for", 0, this.word.address(), value);
    if event != 0 {
        this.word.tell(value, event);
        return DONE;
    }
    while this.word.now() < value {
        std::thread::sleep(std::time::Duration::from_micros(100));
    }
    DONE
}

extern "system" fn is_set(this: &Fence, value: u64) -> i32 {
    this.word.reached(value);
    DONE
}

extern "system" fn word_at(this: &Fence) -> u64 {
    labels::went("looked at", 0, this.word.address(), this.word.now());
    this.word.address()
}

// ---------------------------------------------------------------------------

/// Makes the engine's queues and lists.
pub(super) struct Objects {
    submission: Arc<Submission>,
    screen: Arc<Screen>,
    /// The queues for dispatches it has made so far.
    compute: AtomicUsize,
}

impl Objects {
    /// `base`: where the image is.
    pub(super) fn new(submission: Arc<Submission>, screen: Arc<Screen>, base: usize) -> Objects {
        BASE.store(base, Relaxed);
        Objects { submission, screen, compute: AtomicUsize::new(0) }
    }

    /// A queue for lists of type `kind`. `None`: the engine never had one like it.
    pub(super) fn queue(&self, kind: u32) -> Option<usize> {
        /// The types of queues.
        const DRAWS: u32 = 0;
        const DISPATCHES: u32 = 2;
        let which = match kind {
            DRAWS => 0,
            DISPATCHES => 1 + self.compute.fetch_add(1, Relaxed),
            // (The console's pages of memory are moved with one for copies: nothing here has such pages.)
            _ => return None,
        };
        (which < QUEUES).then(|| given(Queue { head: Head::new(&QUEUE_TABLE), which, submission: self.submission.clone(), screen: self.screen.clone() }))
    }

    /// The memory of lists.
    pub(super) fn memory(&self) -> usize {
        given(Memory(Head::new(&MEMORIES)))
    }

    pub(super) fn list(&self, kind: u32) -> usize {
        given(List::new(kind, self.submission.clone()))
    }
}

#[cfg(test)]
#[path = "objects_tests.rs"]
pub(super) mod tests;
