//! Promise fences (12-19, `NATIVE_SYNC_PLAN` steps 1 and 2): the groundwork
//! for letting the card wait for a memory value instead of the CPU holding
//! the part that reads it (`crate::queue`'s `Held::Value`).
//!
//! Step 1, `LARP_PROMISE_STATS=1`, measures only: for every memory-value
//! wait a queue stands at that is not met when its part is taken, who the
//! producer of the value is (a flight sent and not landed, a submission
//! still in the submit-ahead line, a part another queue holds, the CPU, not
//! known) and whether that producer runs on the waiting part's own host
//! queue or on the other one. One line per frame-rate interval says it.
//!
//! Step 2, `LARP_PROMISE_FENCES=1`, is plumbing: a pool of host fences, a
//! [`Promise`] (one fence at one value), a registry by the address waited
//! for, and [`crate::host::Host::wait_promise`], which puts a wait for a
//! promise on a host queue. Nothing calls them on the way a title submission
//! takes yet, so with the switch on or off the layer does what it did.
//!
//! The rules the later steps lean on are kept here, where they can be tested
//! without a card:
//! - a pool fence carries one promise at a time, waited for at `k` and
//!   signalled once at `k`; its next promise is `k + 1` (a signal of `v`
//!   completes every wait at or below `v`, so a shared fence would let older
//!   waits pass early), and a value never goes down (a signal below the
//!   completed value removes the device);
//! - a fence goes back to the pool only once the flight that waited for it
//!   has landed, which proves the card's wait retired: never one with a wait
//!   still pending;
//! - a wait is put on a host queue only if no signal that could meet it can
//!   stand behind it on that same queue ([`gate`]).
// Nothing but the tests and `Host::wait_promise` use most of this until the
// switch has a caller.
#![allow(dead_code)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// `LARP_PROMISE_STATS=1`: count who produces the value of each memory-value
/// wait that is not met when its part is taken. Measurement only.
pub(crate) fn stats_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PROMISE_STATS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("promises: counting the producers of memory-value waits that are not met (LARP_PROMISE_STATS=1)");
        }
        on
    })
}

/// `LARP_PROMISE_FENCES=1`: the pool of promise fences and the wait for one
/// ([`crate::host::Host::wait_promise`]) are available. Plumbing only.
pub(crate) fn fences_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PROMISE_FENCES").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("promises: a pool of host fences for waits on the card is ready (LARP_PROMISE_FENCES=1)");
        }
        on
    })
}

/// `LARP_PROMISE_VALUE=1` (12-19, plan step 3): a memory-value wait that is
/// not met when its part is taken gets a promise fence the card waits for,
/// instead of the CPU holding the part. Needs late submission; the layer's
/// pool of fences is then in use whether or not `LARP_PROMISE_FENCES` is set.
/// Off: the part is held as before.
pub(crate) fn value_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PROMISE_VALUE").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("promises: a memory-value wait that is not met is a fence the card waits for (LARP_PROMISE_VALUE=1)");
        }
        on
    })
}

/// `LARP_PROMISE_NOHOLD=1` (12-19, plan step 4; needs [`value_on`]): a part
/// whose waits are all met or promised goes to the card at once and never
/// joins what its queue holds, so `queues_holding` stays 0 for it and the
/// presents and the flip are not held by it. Off: such a part still passes
/// through the queue's line, where a promise is taken as the wait is reached.
pub(crate) fn nohold_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PROMISE_NOHOLD").is_ok_and(|v| v.trim() == "1") && value_on();
        if on {
            tracing::info!("promises: a part with a promise goes to the card at once and is not held (LARP_PROMISE_NOHOLD=1)");
        }
        on
    })
}

/// A promise that nothing has met after this long is signalled by the
/// watchdog (and counted): the card must not hang on a wrong match.
const WATCHDOG_MS: u64 = 100;
/// ... or after this many flips of the title (frames begun).
const WATCHDOG_FLIPS: u64 = 2;

// ---- Step 1: who produces the value --------------------------------------

/// Who writes the value a queue's wait stands at, as far as the layer can
/// tell when the wait is not met.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Producer {
    /// A flight already sent to the card that has not landed (in the line,
    /// or being landed) writes that address.
    Sent,
    /// Nothing in the line does, but submissions are still in the
    /// submit-ahead line, not sent yet.
    Ahead,
    /// Another title queue holds a part that has not been sent.
    Held,
    /// Nothing is sent, ahead or held: only a store by the CPU (the gate
    /// word a write-back job stores) can meet it.
    Cpu,
    /// Something is in the air or held, none of it names the address.
    Unknown,
}

pub(crate) const PRODUCERS: [&str; 5] = ["sent, not landed", "in the submit-ahead line", "held by another queue", "the CPU", "unknown"];

/// Whether the producer's host queue is the waiting part's own (the card's
/// queue order already holds, and a wait for a signal behind it would hang),
/// the other one, or not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Relation {
    Same,
    Cross,
    None,
}

pub(crate) const RELATIONS: [&str; 3] = ["same host queue", "other host queue", "no host queue"];

impl Relation {
    /// The producer's host queue against the consumer's.
    pub(crate) fn of(consumer: usize, producer: Option<usize>) -> Relation {
        match producer {
            Some(p) if p == consumer => Relation::Same,
            Some(_) => Relation::Cross,
            None => Relation::None,
        }
    }
}

/// Counts of unmet waits per producer and relation, and the waits a queue
/// is standing at (so one wait that several passes look at counts once).
pub(crate) struct Counts {
    n: [AtomicU64; 15],
    /// (queue, address) of the wait each queue stands at and has counted.
    seen: Mutex<Vec<(usize, usize)>>,
}

impl Counts {
    pub(crate) const fn new() -> Counts {
        Counts { n: [const { AtomicU64::new(0) }; 15], seen: Mutex::new(Vec::new()) }
    }

    fn place(producer: Producer, relation: Relation) -> usize {
        producer as usize * 3 + relation as usize
    }

    /// Counts the wait `queue` stands at (`address`), unless it was counted
    /// already since the queue last passed a wait. Whether it was counted.
    pub(crate) fn note(&self, queue: usize, address: usize, producer: Producer, relation: Relation) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if seen.iter().any(|&s| s == (queue, address)) {
            return false;
        }
        // A queue stands at one wait at a time: the earlier one has passed.
        seen.retain(|s| s.0 != queue);
        seen.push((queue, address));
        drop(seen);
        self.n[Self::place(producer, relation)].fetch_add(1, Ordering::Relaxed);
        true
    }

    /// The queue passed its wait: the next one it stands at counts again.
    pub(crate) fn passed(&self, queue: usize) {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).retain(|s| s.0 != queue);
    }

    /// Per producer, per relation, taken and reset.
    pub(crate) fn take(&self) -> [[u64; 3]; 5] {
        std::array::from_fn(|p| std::array::from_fn(|r| self.n[p * 3 + r].swap(0, Ordering::Relaxed)))
    }
}

static COUNTS: Counts = Counts::new();

/// A queue stands at `address`, which memory does not meet when its part is
/// taken ([`crate::queue`]'s `drain_held`): counts who produces it. Only
/// with [`stats_on`].
pub(crate) fn note_unmet(queue: usize, address: usize, producer: Producer, relation: Relation) {
    if stats_on() {
        COUNTS.note(queue, address, producer, relation);
    }
}

/// The queue passed its wait (met, or forced at a present).
pub(crate) fn passed(queue: usize) {
    if stats_on() {
        COUNTS.passed(queue);
    }
}

/// One line per interval with the frame and queue lines: the counts since
/// the last, per producer, split by host queue relation.
pub(crate) fn line(frames: f64) {
    if value_on() {
        let (made, by, released, out) = with(|p| p.counts());
        let parts = PARTS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
        tracing::info!(
            "promises (LARP_PROMISE_VALUE), over {frames:.0} frames: made {made} in all; signalled by the card {}, by the CPU {}, by the watchdog {} (must stay 0); \
             fences given back {released}, out now {out}; parts sent at once {}, parts held {}",
            by[0], by[1], by[2], parts[0], parts[1]
        );
    }
    if nohold_on() {
        let d = DIRECT.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
        tracing::info!(
            "promises (LARP_PROMISE_NOHOLD), over {frames:.0} frames: {} {}; {} {}; {} {}; {} {}",
            DIRECT_NAMES[0], d[0], DIRECT_NAMES[1], d[1], DIRECT_NAMES[2], d[2], DIRECT_NAMES[3], d[3]
        );
    }
    if !stats_on() {
        return;
    }
    let counts = COUNTS.take();
    let total: u64 = counts.iter().flatten().sum();
    let parts: Vec<String> = counts
        .iter()
        .enumerate()
        .map(|(p, by)| format!("{} {} ({}: {}, {}: {}, {}: {})", PRODUCERS[p], by.iter().sum::<u64>(), RELATIONS[0], by[0], RELATIONS[1], by[1], RELATIONS[2], by[2]))
        .collect();
    tracing::info!(
        "promises (LARP_PROMISE_STATS), over {frames:.0} frames: {total} memory-value waits not met when their part was taken; producer: {}",
        parts.join("; ")
    );
}

/// Since the last line: parts that went to the card at once with their
/// promises (`LARP_PROMISE_NOHOLD`) and parts that joined what their queue
/// holds.
static PARTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Counts one part: sent at once, or held.
pub(crate) fn part(at_once: bool) {
    if value_on() {
        PARTS[usize::from(!at_once)].fetch_add(1, Ordering::Relaxed);
    }
}

/// 12-20 (`LARP_PROMISE_NOHOLD`): why a part was, or was not, sent at once
/// from the send itself (the held path counts its own in [`part`]).
pub(crate) const DIRECT_MET: usize = 0;
pub(crate) const DIRECT_PROMISED: usize = 1;
pub(crate) const DIRECT_UNMET: usize = 2;
pub(crate) const DIRECT_QUEUE_HOLDS: usize = 3;
pub(crate) const DIRECT_NAMES: [&str; 4] = [
    "sent, every wait met",
    "sent, with a promise of a producer already on the card's other queue",
    "held, a wait neither met nor safe to promise",
    "held, its queue already held something",
];
static DIRECT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Counts `n` parts for one of the `DIRECT_*` cases.
pub(crate) fn direct(case: usize, n: usize) {
    if nohold_on() {
        DIRECT[case].fetch_add(n as u64, Ordering::Relaxed);
    }
}

/// 12-20: whether a part sent at once may carry a promise for a wait that
/// memory does not meet. Only if the producer is a flight already sent to the
/// card's OTHER host queue (so the promise is signalled behind work already
/// there). Never for "the CPU alone" or an unknown producer: the card would
/// then wait for a store that may only come once the title (waiting for the
/// card) goes on, and nothing a present forces can end that wait as it ends
/// a held part's.
pub(crate) fn direct_promise_ok(producer: Producer, on: Option<usize>, consumer: usize) -> bool {
    matches!((producer, on), (Producer::Sent, Some(p)) if p != consumer)
}

// ---- Step 2: the pool, the promises, the registry -------------------------

/// One fence of the pool at one value: the card waits for it at `value`,
/// something signals it once at `value`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Promise {
    /// The place in the pool.
    pub fence: usize,
    pub value: u64,
}

struct Slot<F> {
    fence: F,
    /// The last value handed out on this fence; the next promise is one
    /// above, so values only go up.
    last: u64,
    /// A promise on it is out and not given back.
    busy: bool,
}

/// A pool of fences. `F` is the host fence (`ID3D12Fence`), or anything in
/// the tests.
pub(crate) struct Pool<F> {
    slots: Vec<Slot<F>>,
    most: usize,
}

impl<F> Pool<F> {
    pub(crate) fn new(most: usize) -> Pool<F> {
        Pool { slots: Vec::new(), most }
    }

    /// A promise on a free fence, or on a new one `make` makes while the
    /// pool is below its most (`None`: none free, or `make` failed).
    pub(crate) fn take(&mut self, make: impl FnOnce() -> Option<F>) -> Option<Promise> {
        let at = match self.slots.iter().position(|s| !s.busy) {
            Some(at) => at,
            None => {
                if self.slots.len() >= self.most {
                    return None;
                }
                self.slots.push(Slot { fence: make()?, last: 0, busy: false });
                self.slots.len() - 1
            }
        };
        let slot = &mut self.slots[at];
        slot.last += 1;
        slot.busy = true;
        Some(Promise { fence: at, value: slot.last })
    }

    /// Gives the promise's fence back for the next one. Only the promise
    /// that is out on it may (a stale or repeated one is refused). Whether
    /// the fence was given back.
    pub(crate) fn give_back(&mut self, promise: Promise) -> bool {
        match self.slots.get_mut(promise.fence) {
            Some(slot) if slot.busy && slot.last == promise.value => {
                slot.busy = false;
                true
            }
            _ => false,
        }
    }

    pub(crate) fn fence(&self, promise: Promise) -> Option<&F> {
        self.slots.get(promise.fence).map(|s| &s.fence)
    }

    /// The last value handed out on a fence (0: none yet).
    pub(crate) fn last(&self, fence: usize) -> u64 {
        self.slots.get(fence).map_or(0, |s| s.last)
    }

    pub(crate) fn free(&self) -> usize {
        self.slots.iter().filter(|s| !s.busy).count()
    }
}

/// Who signalled a promise: a host queue behind the producer's list, the
/// CPU (a store the watcher saw), or the watchdog (a promise nothing would
/// meet).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Who {
    Gpu = 0,
    Cpu = 1,
    Watchdog = 2,
}

/// What decides that a promise is met: the value check of the wait, and a
/// look at memory now (for the CPU stores the card knows nothing of).
pub(crate) struct Rule {
    /// Whether this value, written at the awaited address, meets the wait
    /// (the wait's comparison and mask, as `ValueWait::holds_for`).
    holds: Box<dyn Fn(u64) -> bool + Send>,
    /// Whether memory holds a value that meets it now.
    met: Box<dyn Fn() -> bool + Send>,
}

impl Rule {
    pub(crate) fn new(holds: impl Fn(u64) -> bool + Send + 'static, met: impl Fn() -> bool + Send + 'static) -> Rule {
        Rule { holds: Box::new(holds), met: Box::new(met) }
    }

    /// The rule of a title's wait for a memory value.
    pub(crate) fn of(wait: crate::list::ValueWait) -> Rule {
        Rule::new(move |v| wait.holds_for(v), move || wait.met())
    }
}

struct Entry {
    /// The address waited for and how many bytes of it.
    address: usize,
    bytes: usize,
    /// What meets it (`None`: the promise is signalled by its maker only).
    rule: Option<Rule>,
    /// When it was made, and the title's frame count then (the watchdog).
    born: std::time::Instant,
    frame: u64,
    promise: Promise,
    /// The host queues a producer may run on (bit per `crate::queues`
    /// index); 0: not known ([`gate`]).
    producers: u8,
    signalled: bool,
    /// A wait for it was put on a host queue ([`Promises::begin_wait`]).
    waiting: bool,
    /// The consumer's flight: its host queue and fence value, once known.
    /// Landed when that queue's fence is at or above it.
    consumer: Option<(usize, u64)>,
}

/// What putting a wait for a promise on a host queue comes to ([`gate`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    /// The producer runs on another host queue: put the wait on the queue.
    Wait,
    /// Every producer runs on the waiting queue itself: the queue's order
    /// holds the part behind it already, no wait.
    NotNeeded,
    /// A producer may be on the waiting queue and behind the wait, or is not
    /// known: a wait could never end. The part stays held as today.
    Refused,
}

/// The bit of `producers` that says the value is stored by the CPU alone
/// (the gate word a write-back job stores): nothing on a host queue can
/// meet it, so a wait cannot be stuck behind its signal, and the watcher
/// signals the promise when it sees the store.
pub(crate) const CPU_ONLY: u8 = 0x80;

/// Where a wait may be put: `producers` is the bit set of host queues the
/// value's producers run on (0: not known; [`CPU_ONLY`]: no queue's work
/// writes it), `consumer` the waiting host queue.
pub(crate) fn gate(consumer: usize, producers: u8) -> Gate {
    let own = 1u8 << consumer;
    // The CPU as one more producer changes nothing for a queue's work
    // (its store cannot be stuck behind a wait): the queues are judged alone.
    let cpu = producers & CPU_ONLY != 0;
    let producers = producers & !CPU_ONLY;
    if producers == 0 && cpu {
        Gate::Wait
    } else if producers == 0 {
        Gate::Refused
    } else if producers == own {
        Gate::NotNeeded
    } else if producers & own != 0 {
        Gate::Refused
    } else {
        Gate::Wait
    }
}

/// The pool and the registry of promises by the address waited for.
pub(crate) struct Promises<F> {
    pool: Pool<F>,
    entries: Vec<Entry>,
    made: u64,
    /// Signalled by: the card, the CPU, the watchdog.
    by: [u64; 3],
    released: u64,
}

impl<F> Promises<F> {
    pub(crate) fn new(most: usize) -> Promises<F> {
        Promises { pool: Pool::new(most), entries: Vec::new(), made: 0, by: [0; 3], released: 0 }
    }

    /// A promise for the wait at `address` (`bytes` wide) whose producers
    /// run on `producers` (see [`gate`]).
    pub(crate) fn open(&mut self, address: usize, bytes: usize, producers: u8, make: impl FnOnce() -> Option<F>) -> Option<Promise> {
        let promise = self.pool.take(make)?;
        self.made += 1;
        self.entries.push(Entry {
            address,
            bytes,
            rule: None,
            born: std::time::Instant::now(),
            frame: 0,
            promise,
            producers,
            signalled: false,
            waiting: false,
            consumer: None,
        });
        Some(promise)
    }

    /// [`Promises::open`] for a title's value wait (`LARP_PROMISE_VALUE`):
    /// `rule` says what meets it, `frame` is the title's frame count now.
    pub(crate) fn open_value(
        &mut self,
        address: usize,
        bytes: usize,
        producers: u8,
        rule: Rule,
        frame: u64,
        make: impl FnOnce() -> Option<F>,
    ) -> Option<Promise> {
        let promise = self.open(address, bytes, producers, make)?;
        if let Some(e) = self.entries.last_mut() {
            e.rule = Some(rule);
            e.frame = frame;
        }
        Some(promise)
    }

    /// A bottom-of-pipe write of `n` bytes at `at` is sent to the card
    /// (`value`: what it stores, `None` if it is not a plain value: a
    /// timestamp, a mapped or answered word). The promises it meets, marked
    /// signalled by `who`; the caller signals their fences, once each.
    /// Only a plain value written at the awaited address, at least as wide
    /// as the wait, and one the wait's comparison accepts, meets a promise
    /// (the rule `late_met` goes by); anything else leaves it, for the CPU's
    /// look at memory or the watchdog.
    pub(crate) fn fulfil_write(&mut self, at: usize, n: usize, value: Option<u64>, who: Who) -> Vec<Promise> {
        let Some(value) = value else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for e in self.entries.iter_mut().filter(|e| !e.signalled && e.address == at && e.bytes <= n) {
            if e.rule.as_ref().is_some_and(|r| (r.holds)(value)) {
                e.signalled = true;
                self.by[who as usize] += 1;
                out.push(e.promise);
            }
        }
        out
    }

    /// The promises whose memory holds a value that meets the wait now (a
    /// CPU store, or a landed write), marked signalled by `who`.
    pub(crate) fn fulfil_met(&mut self, who: Who) -> Vec<Promise> {
        let mut out = Vec::new();
        for e in self.entries.iter_mut().filter(|e| !e.signalled) {
            if e.rule.as_ref().is_some_and(|r| (r.met)()) {
                e.signalled = true;
                self.by[who as usize] += 1;
                out.push(e.promise);
            }
        }
        out
    }

    /// The watchdog: promises not signalled `most` after they were made
    /// (`now`), or `flips` title frames after, marked signalled by the
    /// watchdog. `frame` is the title's frame count now.
    pub(crate) fn expire(&mut self, now: std::time::Instant, frame: u64, flips: u64, most: std::time::Duration) -> Vec<Promise> {
        let mut out = Vec::new();
        for e in self.entries.iter_mut().filter(|e| !e.signalled) {
            if now.saturating_duration_since(e.born) >= most || frame >= e.frame.saturating_add(flips) {
                e.signalled = true;
                self.by[Who::Watchdog as usize] += 1;
                out.push(e.promise);
            }
        }
        out
    }

    /// Promises not signalled yet.
    pub(crate) fn unsignalled(&self) -> usize {
        self.entries.iter().filter(|e| !e.signalled).count()
    }

    /// The promises still to be signalled that a write of `n` bytes at `at`
    /// meets as far as the place goes (the caller checks the value against
    /// the wait, as `late_met` does with `holds_for`); marked signalled,
    /// by `who`. The caller signals their fences, once each.
    pub(crate) fn fulfil(&mut self, at: usize, n: usize, who: Who) -> Vec<Promise> {
        let mut out = Vec::new();
        for e in self.entries.iter_mut().filter(|e| !e.signalled && e.address == at && e.bytes <= n) {
            e.signalled = true;
            self.by[who as usize] += 1;
            out.push(e.promise);
        }
        out
    }

    /// The promises on `address` not signalled yet (the watcher polls the
    /// memory of each).
    pub(crate) fn pending_at(&self, address: usize) -> Vec<Promise> {
        self.entries.iter().filter(|e| !e.signalled && e.address == address).map(|e| e.promise).collect()
    }

    /// Every address with an unsignalled promise, once.
    pub(crate) fn pending_addresses(&self) -> Vec<(usize, usize)> {
        let mut out: Vec<(usize, usize)> = Vec::new();
        for e in self.entries.iter().filter(|e| !e.signalled) {
            if !out.iter().any(|o| o.0 == e.address) {
                out.push((e.address, e.bytes));
            }
        }
        out
    }

    /// The wait for `promise` is about to go on `queue`: the fence to wait
    /// on, if the gate lets it. Marks the promise waited for, so that it is
    /// not given back before the consumer's flight has landed.
    pub(crate) fn begin_wait(&mut self, promise: Promise, queue: usize) -> Option<(&F, Gate)> {
        let e = self.entries.iter_mut().find(|e| e.promise == promise)?;
        let gate = gate(queue, e.producers);
        if gate == Gate::Wait {
            e.waiting = true;
        }
        let fence = self.pool.fence(promise)?;
        Some((fence, gate))
    }

    /// The flight that carries the wait: host queue `queue`, fence value
    /// `value` signalled behind it.
    pub(crate) fn consumer(&mut self, promise: Promise, queue: usize, value: u64) -> bool {
        match self.entries.iter_mut().find(|e| e.promise == promise && e.waiting) {
            Some(e) => {
                e.consumer = Some((queue, value));
                true
            }
            None => false,
        }
    }

    /// A promise nobody waited for (the part was held after all) goes back
    /// at once. Refused for one a wait was put on.
    pub(crate) fn cancel(&mut self, promise: Promise) -> bool {
        let Some(at) = self.entries.iter().position(|e| e.promise == promise && !e.waiting) else {
            return false;
        };
        self.entries.swap_remove(at);
        self.pool.give_back(promise)
    }

    /// The host queues' fences are at `completed`: gives back the fence of
    /// every promise that was signalled and whose consumer flight has landed
    /// (its queue's fence is at or above the flight's value), so that its
    /// wait has retired. Never one still waited for. How many.
    pub(crate) fn land(&mut self, completed: [u64; 2]) -> usize {
        let mut back = Vec::new();
        self.entries.retain(|e| {
            let landed = e.signalled && e.consumer.is_some_and(|(q, v)| completed.get(q).is_some_and(|&c| c >= v));
            if landed {
                back.push(e.promise);
            }
            !landed
        });
        for p in &back {
            let _ = self.pool.give_back(*p);
        }
        self.released += back.len() as u64;
        back.len()
    }

    /// Promises made, signalled by the card, by the CPU, by the watchdog,
    /// given back, and out now.
    pub(crate) fn counts(&self) -> (u64, [u64; 3], u64, usize) {
        (self.made, self.by, self.released, self.entries.len())
    }

    pub(crate) fn fence_of(&self, promise: Promise) -> Option<&F> {
        self.pool.fence(promise)
    }

    /// 12-20, the hang dump: one line per promise out (address, producers,
    /// signalled, waited for, consumer flight), with `completed` reading
    /// the fence's value now. Then the counts.
    fn dump_lines(&self, completed: impl Fn(&F) -> u64) -> Vec<String> {
        let mut out = vec![format!(
            "promises: {} made, signalled by card/CPU/watchdog {:?}, {} given back, {} out now, {} fences free",
            self.made,
            self.by,
            self.released,
            self.entries.len(),
            self.pool.free()
        )];
        for e in &self.entries {
            let now = self.pool.fence(e.promise).map(&completed);
            out.push(format!(
                "promise: pool fence #{} value {} (fence completed now {now:?}), address {:#x} ({} bytes), producers {:#b}, signalled {}, waited for {}, consumer flight {:?}, age {} ms, made at frame {}",
                e.promise.fence,
                e.promise.value,
                e.address,
                e.bytes,
                e.producers,
                e.signalled,
                e.waiting,
                e.consumer,
                e.born.elapsed().as_millis(),
                e.frame
            ));
        }
        out
    }
}

/// 12-20, the hang dump: the promise registry, said line by line. Skipped
/// (one line says so) if another thread holds the registry.
pub(crate) fn dump_lines() -> Vec<String> {
    let Ok(hosted) = HOSTED.try_lock() else {
        return vec!["promises: the registry is locked".to_string()];
    };
    match hosted.as_ref() {
        // SAFETY: a plain query of a live fence.
        Some(p) => p.dump_lines(|f| unsafe { f.GetCompletedValue() }),
        None => vec!["promises: none made (no registry)".to_string()],
    }
}

/// Promises in the layer's own pool: at most this many fences.
const POOL_MOST: usize = 256;

static HOSTED: Mutex<Option<Promises<windows::Win32::Graphics::Direct3D12::ID3D12Fence>>> = Mutex::new(None);

/// Runs `f` on the layer's promises (made when first asked for).
pub(crate) fn with<R>(f: impl FnOnce(&mut Promises<windows::Win32::Graphics::Direct3D12::ID3D12Fence>) -> R) -> R {
    let mut hosted = HOSTED.lock().unwrap_or_else(|e| e.into_inner());
    f(hosted.get_or_insert_with(|| Promises::new(POOL_MOST)))
}

/// Signals the promise's fence from the CPU: the card's wait for it ends.
/// (Once per promise, at its own value, which is above every value signalled
/// on that fence before: the pool's rule.)
pub(crate) fn cpu_signal(promises: &Promises<windows::Win32::Graphics::Direct3D12::ID3D12Fence>, promise: Promise) {
    if let Some(fence) = promises.fence_of(promise) {
        crate::host::hangdump::signal(
            crate::host::hangdump::CPU,
            crate::host::hangdump::Fence::Promise(promise.fence),
            promise.value,
            crate::host::hangdump::Site::PromiseCpu,
        );
        // SAFETY: a pool fence, signalled once at this value.
        if let Err(e) = unsafe { fence.Signal(promise.value) } {
            tracing::warn!(error = %e, "promises: a fence could not be signalled from the CPU");
        }
    }
}

/// Whether the watcher has promises to look at, and its word.
static WATCHING: (Mutex<bool>, std::sync::Condvar) = (Mutex::new(false), std::sync::Condvar::new());

/// How often the watcher reads the memory of the promises out.
const WATCH_EVERY: std::time::Duration = std::time::Duration::from_micros(100);

/// A promise was made: the thread that watches them runs until none is left
/// (started the first time).
pub(crate) fn wake() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("larp-promise-watch".into()).spawn(watcher) {
            tracing::warn!(error = %e, "promises: no thread to watch them; only the card and the watchdog's own checks at each new promise remain");
        }
    });
    let mut watching = WATCHING.0.lock().unwrap_or_else(|e| e.into_inner());
    *watching = true;
    drop(watching);
    WATCHING.1.notify_one();
}

/// One look at the promises: those whose memory is met now are signalled
/// from the CPU; those nothing met in time by the watchdog, with a warning.
/// Takes the promises' lock only (never the queues' or the host's).
fn watch_once(promises: &mut Promises<windows::Win32::Graphics::Direct3D12::ID3D12Fence>) {
    for p in promises.fulfil_met(Who::Cpu) {
        cpu_signal(promises, p);
    }
    let dead = promises.expire(
        std::time::Instant::now(),
        crate::frame::number(),
        WATCHDOG_FLIPS,
        std::time::Duration::from_millis(WATCHDOG_MS),
    );
    if !dead.is_empty() {
        static SEEN: AtomicU64 = AtomicU64::new(0);
        if SEEN.fetch_add(dead.len() as u64, Ordering::Relaxed) < 16 {
            tracing::warn!(
                promises = dead.len(),
                "promises: nothing met a promise in time; the watchdog signalled it from the CPU (this must not happen)"
            );
        }
    }
    for p in dead {
        cpu_signal(promises, p);
    }
}

fn watcher() {
    crate::host::frame_thread();
    loop {
        {
            let mut watching = WATCHING.0.lock().unwrap_or_else(|e| e.into_inner());
            while !*watching {
                watching = WATCHING.1.wait(watching).unwrap_or_else(|e| e.into_inner());
            }
        }
        std::thread::sleep(WATCH_EVERY);
        with(watch_once);
        // Nothing out: sleep. A promise made after this look, before the
        // flag is cleared, waits on the flag's lock for [`wake`].
        let mut watching = WATCHING.0.lock().unwrap_or_else(|e| e.into_inner());
        if with(|p| p.unsignalled()) == 0 {
            *watching = false;
        }
    }
}

/// A new host fence at 0 for the pool.
pub(crate) fn make_fence(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Fence> {
    use windows::Win32::Graphics::Direct3D12::D3D12_FENCE_FLAG_NONE;
    // SAFETY: a plain call on the host device.
    unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_sent_at_once_is_promised_only_a_producer_on_the_other_queue_already_sent() {
        // Consumer on host queue 0.
        assert!(direct_promise_ok(Producer::Sent, Some(1), 0));
        // Same queue, queue not known, or not yet sent: held as today.
        assert!(!direct_promise_ok(Producer::Sent, Some(0), 0));
        assert!(!direct_promise_ok(Producer::Sent, None, 0));
        assert!(!direct_promise_ok(Producer::Cpu, None, 0));
        assert!(!direct_promise_ok(Producer::Ahead, None, 0));
        assert!(!direct_promise_ok(Producer::Held, Some(1), 0));
        assert!(!direct_promise_ok(Producer::Unknown, Some(1), 0));
    }

    #[test]
    fn a_fence_carries_one_promise_and_its_values_only_go_up() {
        let mut pool: Pool<u32> = Pool::new(2);
        let a = pool.take(|| Some(10)).unwrap();
        let b = pool.take(|| Some(11)).unwrap();
        assert_eq!((a.fence, a.value, b.fence, b.value), (0, 1, 1, 1));
        // None free, the pool is at its most.
        assert!(pool.take(|| Some(12)).is_none());
        assert!(pool.give_back(a));
        let c = pool.take(|| panic!("a free fence is reused")).unwrap();
        assert_eq!((c.fence, c.value), (0, 2));
        assert_eq!(pool.last(0), 2);
        assert_eq!(pool.fence(c), Some(&10));
    }

    #[test]
    fn values_stay_monotone_over_many_rounds() {
        let mut pool: Pool<()> = Pool::new(1);
        let mut before = 0;
        for _ in 0..50 {
            let p = pool.take(|| Some(())).unwrap();
            assert!(p.value > before);
            before = p.value;
            assert!(pool.give_back(p));
        }
        assert_eq!(before, 50);
    }

    #[test]
    fn a_stale_or_repeated_give_back_is_refused() {
        let mut pool: Pool<()> = Pool::new(1);
        let p = pool.take(|| Some(())).unwrap();
        assert!(pool.give_back(p));
        assert!(!pool.give_back(p), "given back twice");
        let q = pool.take(|| Some(())).unwrap();
        assert!(!pool.give_back(p), "the old promise does not free the new one");
        assert!(pool.give_back(q));
        assert!(!pool.give_back(Promise { fence: 9, value: 1 }));
    }

    #[test]
    fn a_failed_make_takes_no_slot() {
        let mut pool: Pool<()> = Pool::new(2);
        assert!(pool.take(|| None).is_none());
        assert_eq!(pool.free(), 0);
        assert!(pool.take(|| Some(())).is_some());
    }

    #[test]
    fn the_gate_refuses_what_could_hang_on_one_host_queue() {
        let (g, c) = (crate::queues::GRAPHICS, crate::queues::COMPUTE);
        let bit = |q: usize| 1u8 << q;
        // Producer not known: held as today.
        assert_eq!(gate(g, 0), Gate::Refused);
        // Every producer on the waiting queue: its order holds already.
        assert_eq!(gate(g, bit(g)), Gate::NotNeeded);
        // One of them may be behind the wait on the same queue.
        assert_eq!(gate(g, bit(g) | bit(c)), Gate::Refused);
        // All on the other queue: a wait is safe.
        assert_eq!(gate(g, bit(c)), Gate::Wait);
        assert_eq!(gate(c, bit(g)), Gate::Wait);
    }

    #[test]
    fn a_fence_is_given_back_only_after_the_consumer_flight_landed() {
        let mut p: Promises<u32> = Promises::new(4);
        let promise = p.open(0x1000, 8, 1 << crate::queues::COMPUTE, || Some(7)).unwrap();
        // Waited for on the graphics queue; the flight is value 5 there.
        let (fence, gate) = p.begin_wait(promise, crate::queues::GRAPHICS).unwrap();
        assert_eq!((*fence, gate), (7, Gate::Wait));
        assert!(p.consumer(promise, crate::queues::GRAPHICS, 5));
        // Not signalled yet: not given back even when the flight is said to
        // have landed (it cannot have, but nothing is recycled on a guess).
        assert_eq!(p.land([9, 0]), 0);
        assert_eq!(p.fulfil(0x1000, 8, Who::Gpu), vec![promise]);
        // Signalled, the consumer not landed yet.
        assert_eq!(p.land([4, 99]), 0);
        // A cancel of a promise waited for is refused.
        assert!(!p.cancel(promise));
        assert_eq!(p.land([5, 0]), 1);
        // The fence is free for the next promise, one value up.
        let next = p.open(0x2000, 8, 0, || panic!("reused")).unwrap();
        assert_eq!((next.fence, next.value), (promise.fence, promise.value + 1));
        assert_eq!(p.counts(), (2, [1, 0, 0], 1, 1));
    }

    #[test]
    fn a_promise_is_signalled_once_and_only_for_its_place() {
        let mut p: Promises<()> = Promises::new(4);
        let a = p.open(0x1000, 4, 1, || Some(())).unwrap();
        let b = p.open(0x1000, 8, 1, || Some(())).unwrap();
        let other = p.open(0x3000, 8, 1, || Some(())).unwrap();
        // A 4-byte write meets only the 4-byte wait.
        assert_eq!(p.fulfil(0x1000, 4, Who::Gpu), vec![a]);
        assert_eq!(p.fulfil(0x1000, 4, Who::Gpu), Vec::<Promise>::new());
        assert_eq!(p.fulfil(0x1000, 8, Who::Cpu), vec![b]);
        assert_eq!(p.pending_at(0x3000), vec![other]);
        assert_eq!(p.pending_addresses(), vec![(0x3000, 8)]);
        assert_eq!(p.counts().1, [1, 1, 0]);
    }

    #[test]
    fn a_promise_nobody_waited_for_can_be_cancelled() {
        let mut p: Promises<()> = Promises::new(1);
        let a = p.open(0x10, 8, 0, || Some(())).unwrap();
        assert!(p.open(0x20, 8, 0, || Some(())).is_none(), "one fence, one promise");
        assert!(p.cancel(a));
        assert!(p.open(0x20, 8, 0, || Some(())).is_some());
    }

    #[test]
    fn unmet_waits_count_once_per_wait_a_queue_stands_at() {
        let c = Counts::new();
        assert!(c.note(1, 0x40, Producer::Cpu, Relation::None));
        assert!(!c.note(1, 0x40, Producer::Cpu, Relation::None), "the next pass sees the same wait");
        // Another queue, the same address: its own wait.
        assert!(c.note(2, 0x40, Producer::Sent, Relation::Cross));
        c.passed(1);
        assert!(c.note(1, 0x40, Producer::Sent, Relation::Same));
        // A new wait of queue 2 replaces its old one.
        assert!(c.note(2, 0x80, Producer::Held, Relation::Same));
        let n = c.take();
        let total: u64 = n.iter().flatten().sum();
        assert_eq!(total, 4);
        assert_eq!(n[Producer::Cpu as usize][Relation::None as usize], 1);
        assert_eq!(n[Producer::Sent as usize][Relation::Cross as usize], 1);
        assert_eq!(n[Producer::Sent as usize][Relation::Same as usize], 1);
        assert_eq!(n[Producer::Held as usize][Relation::Same as usize], 1);
        assert_eq!(c.take().iter().flatten().sum::<u64>(), 0);
    }

    /// A rule like a wait "value at least 5" on 4 bytes with the memory at
    /// `now`.
    fn at_least_5(now: u64) -> Rule {
        Rule::new(|v| v as u32 >= 5, move || now as u32 >= 5)
    }

    #[test]
    fn a_cpu_only_value_may_be_waited_for_from_either_queue() {
        let (g, c) = (crate::queues::GRAPHICS, crate::queues::COMPUTE);
        assert_eq!(gate(g, CPU_ONLY), Gate::Wait);
        assert_eq!(gate(c, CPU_ONLY), Gate::Wait);
        // A queue's work beside the CPU is judged by the queue.
        assert_eq!(gate(g, CPU_ONLY | 1 << g), Gate::NotNeeded);
        assert_eq!(gate(g, CPU_ONLY | 1 << g | 1 << c), Gate::Refused);
        assert_eq!(gate(g, CPU_ONLY | 1 << c), Gate::Wait);
    }

    #[test]
    fn only_a_plain_value_that_meets_the_wait_fulfils_it() {
        let mut p: Promises<()> = Promises::new(8);
        let promise = p.open_value(0x1000, 4, 1 << crate::queues::COMPUTE, at_least_5(0), 0, || Some(())).unwrap();
        // Not a plain value (a timestamp, a mapped word, an answer).
        assert!(p.fulfil_write(0x1000, 8, None, Who::Gpu).is_empty());
        // A plain value the comparison refuses.
        assert!(p.fulfil_write(0x1000, 8, Some(4), Who::Gpu).is_empty());
        // The right value at another address, or at an address inside the
        // wait's bytes (not the awaited place).
        assert!(p.fulfil_write(0x1004, 8, Some(9), Who::Gpu).is_empty());
        assert!(p.fulfil_write(0x0ffc, 8, Some(9), Who::Gpu).is_empty());
        // Too narrow: the wait is 4 bytes wide.
        assert!(p.fulfil_write(0x1000, 2, Some(9), Who::Gpu).is_empty());
        assert_eq!(p.counts().1, [0, 0, 0]);
        // The right place, wide enough, a value that meets it.
        assert_eq!(p.fulfil_write(0x1000, 4, Some(5), Who::Gpu), vec![promise]);
        // Once only.
        assert!(p.fulfil_write(0x1000, 8, Some(9), Who::Gpu).is_empty());
        assert_eq!(p.counts().1, [1, 0, 0]);
    }

    #[test]
    fn a_wider_write_meets_a_narrower_wait_and_the_mask_is_the_rules() {
        let mut p: Promises<()> = Promises::new(8);
        // Waits on 4 bytes whose rule masks to the low 32 bits.
        let promise = p.open_value(0x2000, 4, 1, Rule::new(|v| (v as u32) == 7, || false), 0, || Some(())).unwrap();
        // An 8-byte write whose low 32 bits are 7 meets it (the high half is the mask's to drop).
        assert_eq!(p.fulfil_write(0x2000, 8, Some(0x1_0000_0007), Who::Gpu), vec![promise]);
    }

    #[test]
    fn a_promise_made_by_open_has_no_rule_and_no_write_meets_it() {
        let mut p: Promises<()> = Promises::new(4);
        p.open(0x3000, 4, 1, || Some(())).unwrap();
        assert!(p.fulfil_write(0x3000, 8, Some(1), Who::Gpu).is_empty());
        assert!(p.fulfil_met(Who::Cpu).is_empty());
    }

    #[test]
    fn a_store_by_the_cpu_fulfils_the_promise_its_memory_meets() {
        let mut p: Promises<()> = Promises::new(4);
        let unmet = p.open_value(0x10, 4, CPU_ONLY, at_least_5(1), 0, || Some(())).unwrap();
        let met = p.open_value(0x20, 4, CPU_ONLY, at_least_5(6), 0, || Some(())).unwrap();
        assert_eq!(p.fulfil_met(Who::Cpu), vec![met]);
        assert!(p.fulfil_met(Who::Cpu).is_empty(), "once");
        assert_eq!(p.pending_at(0x10), vec![unmet]);
        assert_eq!(p.counts().1, [0, 1, 0]);
    }

    #[test]
    fn the_watchdog_signals_what_nothing_met_after_its_time_or_flips() {
        use std::time::{Duration, Instant};
        let mut p: Promises<()> = Promises::new(8);
        let by_time = p.open_value(0x10, 4, 1, at_least_5(0), 10, || Some(())).unwrap();
        let by_flips = p.open_value(0x20, 4, 1, at_least_5(0), 10, || Some(())).unwrap();
        let by_card = p.open_value(0x30, 4, 1, at_least_5(0), 10, || Some(())).unwrap();
        assert_eq!(p.fulfil_write(0x30, 4, Some(5), Who::Gpu), vec![by_card]);
        let most = Duration::from_millis(100);
        let now = Instant::now();
        // Neither the time nor the flips are up.
        assert!(p.expire(now, 11, 2, most).is_empty());
        assert_eq!(p.counts().1[Who::Watchdog as usize], 0);
        // Two flips later: both unsignalled ones, but not the one the card signalled.
        let mut dead = p.expire(now, 12, 2, most);
        dead.sort_by_key(|d| d.fence);
        assert_eq!(dead, vec![by_time, by_flips]);
        assert_eq!(p.counts().1, [1, 0, 2]);
        // Signalled ones are not signalled again.
        assert!(p.expire(now + Duration::from_secs(5), 99, 2, most).is_empty());
        // By time alone.
        let late = p.open_value(0x40, 4, 1, at_least_5(0), 99, || Some(())).unwrap();
        assert!(p.expire(Instant::now(), 99, 2, most).is_empty());
        assert_eq!(p.expire(Instant::now() + Duration::from_millis(150), 99, 2, most), vec![late]);
        assert_eq!(p.counts().1[Who::Watchdog as usize], 3);
        assert_eq!(p.unsignalled(), 0);
    }

    #[test]
    fn a_signalled_promise_is_given_back_after_its_flight_lands_whoever_signalled() {
        let mut p: Promises<()> = Promises::new(1);
        let a = p.open_value(0x10, 4, 1 << crate::queues::COMPUTE, at_least_5(0), 0, || Some(())).unwrap();
        assert!(p.begin_wait(a, crate::queues::GRAPHICS).is_some());
        assert!(p.consumer(a, crate::queues::GRAPHICS, 3));
        let _ = p.expire(std::time::Instant::now() + std::time::Duration::from_secs(1), 0, 2, std::time::Duration::from_millis(100));
        assert_eq!(p.land([2, 0]), 0);
        assert_eq!(p.land([3, 0]), 1);
        assert!(p.open_value(0x20, 4, 1, at_least_5(0), 0, || panic!("reused")).is_some());
    }

    #[test]
    fn the_relation_compares_host_queues() {
        assert_eq!(Relation::of(0, Some(0)), Relation::Same);
        assert_eq!(Relation::of(0, Some(1)), Relation::Cross);
        assert_eq!(Relation::of(1, None), Relation::None);
    }

    /// A wait on one host queue for a fence another queue signals later:
    /// the wait is on the card first, the signal after. True if the wait
    /// held the queue back until then and the work behind it ran after.
    /// (The same-queue case is never put on a card: it would hang, and
    /// [`gate`] refuses it.)
    unsafe fn cross_queue_wait_before_signal(
        device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    ) -> windows::core::Result<bool> {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        // SAFETY: the caller's device; the queues, fences and event live
        // until the end of the call, after the last wait on them.
        unsafe {
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
            let waiter: ID3D12CommandQueue = device.CreateCommandQueue(&desc)?;
            let producer: ID3D12CommandQueue = device.CreateCommandQueue(&desc)?;
            let promise: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let done: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            waiter.Wait(&promise, 1)?;
            waiter.Signal(&done, 1)?;
            // The wait stands: what is behind it has not run.
            let early = done.GetCompletedValue() >= 1;
            producer.Signal(&promise, 1)?;
            let event = CreateEventW(None, false, false, None)?;
            done.SetEventOnCompletion(1, event)?;
            let reached = WaitForSingleObject(event, 10_000) == WAIT_OBJECT_0;
            let _ = CloseHandle(event);
            Ok(!early && reached && promise.GetCompletedValue() >= 1)
        }
    }

    #[test]
    #[ignore = "requires a D3D12 device"]
    fn a_wait_put_on_the_card_before_its_signal_on_the_other_queue_completes() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        // SAFETY: a device made here and used on this thread only.
        unsafe {
            let mut device = None;
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("D3D12 device");
            let device: ID3D12Device = device.expect("D3D12 device");
            assert!(cross_queue_wait_before_signal(&device).expect("queues and fences"));
        }
        // The same-queue case is the one the gate refuses.
        assert_eq!(gate(crate::queues::GRAPHICS, 1 << crate::queues::GRAPHICS | 1 << crate::queues::COMPUTE), Gate::Refused);
    }
}
