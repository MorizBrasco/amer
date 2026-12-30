//! `LARP_HEAP_DIRECT=1` (opt-in, default off; LarpCity #5707, after Nipeno's
//! `RicerBoy/DropItLikeItsHot#289` design): the fed heap's card buffer in
//! card memory the CPU maps (GPU_UPLOAD, `Shadow::fed_copy`), and an
//! announcement written into it in place where that is as safe as the
//! queued copy it replaces.
//!
//! The queued copy (`Feed::queue`) puts the bytes up on the copy queue just
//! ahead of the next submission, and every submission waits for the copy
//! queue (`Host::behind_copies`): much of the graphics queue's idle a frame
//! is that wait. Written in place, the bytes need no copy and no wait.
//!
//! The cut. A queued copy goes with the first host submission that takes
//! the feed's copies after it was queued (`heapfeed::send`, inside
//! `Host::submit`, under the submission lock). Since submit-ahead the
//! title's `ExecuteCommandLists` usually returns before that: its calls wait
//! in submit-ahead's line or on a queue held at a wait for a memory value,
//! and `Host::submit` runs later on the submit thread. So the moment that
//! decides which submission sees a queued copy is the host submission's cut,
//! not the title's call. Writes in place are numbered by the same moment:
//! [`cut_locked`] is called in every `Host::submit` right after its last
//! take of the feed's copies, under the feed's lock, and it waits for the
//! bytes of every write in place decided before it. A write in place decided
//! before submission `n`'s cut is seen by `n` whole, exactly as a copy queued
//! then would be.
//!
//! Per [`SPAN`]-byte stripe of the heap, two marks, each a host submission
//! number:
//! - `COPY`: the submission whose cut took the newest queued copy into the
//!   stripe, or [`PENDING`] while that copy waits for a cut. Its copy has run
//!   once that submission has finished (`crate::host::finished`). Until then
//!   a write in place could be overwritten by that older copy, so the stripe
//!   is queued.
//! - `DIRECT`: the first submission that can see the stripe's newest write
//!   in place: the one after the newest cut when the write was decided. While
//!   that submission is cut and not finished, a write in place could change
//!   bytes it reads, so the stripe is queued instead, as today: its copy goes
//!   with the next cut.
//!
//! Title submissions waiting in submit-ahead's line (or held at a memory
//! wait) are not counted as in flight, on purpose: none of them is cut yet,
//! so a write in place before their cut reaches each of them whole, and the
//! queued copy that would replace it would be taken by the very same cut and
//! reach the same submission.
//!
//! Needs GPU upload heaps: Windows 11 24H2 or later with a large BAR (on
//! older releases the runtime has none, and the heap is fed through the copy
//! queue whatever the switch says).
//!
//! Direct announcements never use the independent staging shards. With
//! `LARP_HEAP_STRIPED`, a fast decision holds a shared cut gate and the
//! destination locks instead of FEED. Slow decisions take FEED and the
//! same destination locks. The write-combining drain after bytes land
//! uses an `SFENCE` on x86-64 (cheaper than a full `SeqCst` fence); other
//! architectures keep the `SeqCst` fence.

use std::sync::{Mutex, MutexGuard, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};

/// Bytes of a stripe: the heap's title range is cut into stripes of this
/// size from address 0 (the default of [`span`]).
const SPAN: usize = 64 << 10;

/// The stripe size in use: `LARP_HEAP_DIRECT_SPAN` in KiB (a power of two
/// from 4 to 1024; 12-18), else [`SPAN`]. Finer stripes hold back only the
/// bytes near a conflict: a stripe is the unit the marks guard, so a write
/// anywhere in it waits for every reader of any of it.
fn span() -> usize {
    static BYTES: OnceLock<usize> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let asked = std::env::var("LARP_HEAP_DIRECT_SPAN")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|k| k.is_power_of_two() && (4..=1024).contains(k));
        match asked {
            Some(k) => {
                tracing::info!(kib = k, "the fed heap's direct writes guarded in stripes of this size (LARP_HEAP_DIRECT_SPAN)");
                k << 10
            }
            None => SPAN,
        }
    })
}

/// `LARP_HEAP_DIRECT=1` (opt-in, default off): whether the fed heap is requested
/// in CPU-mapped card memory (`D3D12_HEAP_TYPE_GPU_UPLOAD`). Hosts without GPU
/// upload heaps fall back to the copy queue regardless. Read once.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_HEAP_DIRECT").is_ok_and(|v| {
            let v = v.trim();
            v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true")
        })
    })
}

/// Whether the fed heap may be made in CPU-mapped card memory: requires
/// D3D12 GPU upload heap support (`D3D12_FEATURE_D3D12_OPTIONS16::GPUUploadHeapSupported`).
pub(crate) fn mapped_heap_allowed(upload_heaps: bool) -> bool {
    upload_heaps
}

/// A stripe's `COPY` mark while its newest queued copy waits for a cut.
const PENDING: u64 = u64::MAX;

/// Whether a write in place is safe for a stripe whose marks are `copy` and
/// `direct`, with submissions up to `cut` cut and up to `finished` done.
pub(crate) fn may_write(copy: u64, direct: u64, finished: u64, cut: u64) -> bool {
    let copy_landed = copy <= finished;
    let seen_in_flight = direct > finished && direct <= cut;
    copy_landed && !seen_in_flight
}

/// Why a range may not be written in place ([`Marks::check`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    InPlace,
    /// A queued copy into a stripe has not run (or not been cut).
    CopyPending,
    /// A submission in flight is the first to see a stripe's newest write in place.
    InFlight,
}

/// The two marks of every stripe of the heap.
struct Marks {
    copy: Box<[AtomicU64]>,
    direct: Box<[AtomicU64]>,
}

fn stripes_of(from: usize, to: usize) -> std::ops::RangeInclusive<usize> {
    // Every accepted span is a power of two. Avoid two runtime integer
    // divisions on each check, mark and pending probe.
    let shift = span().trailing_zeros();
    (from >> shift)..=((to - 1) >> shift)
}

impl Marks {
    /// For a heap of `heap_len` bytes whose first fill is queued: every
    /// stripe waits for its cut.
    fn new(heap_len: usize) -> Marks {
        let stripes = heap_len.div_ceil(span());
        Marks {
            copy: (0..stripes).map(|_| AtomicU64::new(PENDING)).collect(),
            direct: (0..stripes).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    /// Heap offsets `[from, to)` (`from < to`) against submissions cut up to
    /// `cut` and finished up to `finished`.
    fn check(&self, from: usize, to: usize, finished: u64, cut: u64) -> Verdict {
        let mut verdict = Verdict::InPlace;
        for s in stripes_of(from, to) {
            let (Some(c), Some(d)) = (self.copy.get(s), self.direct.get(s)) else { return Verdict::CopyPending };
            let (c, d) = (c.load(Relaxed), d.load(Relaxed));
            if !may_write(c, d, finished, cut) {
                if c > finished {
                    return Verdict::CopyPending;
                }
                verdict = Verdict::InFlight;
            }
        }
        verdict
    }

    /// `[from, to)` written in place with submissions up to `cut` cut: the
    /// next one is the first to see it.
    fn wrote(&self, from: usize, to: usize, cut: u64) {
        for s in stripes_of(from, to) {
            // Most writes in a burst already have this first viewer.
            if let Some(d) = self.direct.get(s) && d.load(Relaxed) != cut + 1 {
                d.fetch_max(cut + 1, Relaxed);
            }
        }
    }

    /// `[from, to)` queued for a copy: pending until a cut takes it.
    fn queued(&self, from: usize, to: usize) {
        for s in stripes_of(from, to) {
            if let Some(c) = self.copy.get(s) && c.load(Relaxed) != PENDING {
                c.store(PENDING, Relaxed);
            }
        }
    }

    fn pending(&self, from: usize, to: usize) -> bool {
        stripes_of(from, to).any(|s| self.copy.get(s).is_some_and(|c| c.load(Relaxed) == PENDING))
    }

    /// Submission `number`'s cut took the queued copies into `[at, at + len)`
    /// of `ranges`. A partial take reasserts later marks in `sent_batch`.
    fn sent(&self, ranges: impl Iterator<Item = (u64, u64)>, number: u64) {
        for (at, len) in ranges.filter(|&(_, len)| len > 0) {
            for s in stripes_of(at as usize, (at + len) as usize) {
                if let Some(c) = self.copy.get(s) {
                    c.store(number, Relaxed);
                }
            }
        }
    }

    fn sent_batch(&self, ranges: impl Iterator<Item = (u64, u64)>, number: u64, remaining: &[super::SmallWrite]) {
        self.sent(ranges, number);
        // A partial flush can send a prefix that shares a stripe with
        // buffered bytes. The newer copy still has no submission number.
        for w in remaining {
            self.queued(w.at as usize, w.at as usize + w.len as usize);
        }
    }
}

/// Published once, before RANGE. The fed shadow retains the mapping
/// for the run. Fast writers need only this address and the atomic marks.
pub(super) struct Mapping {
    pub(super) base: usize,
    marks: Marks,
}

impl Mapping {
    /// A pending copy cannot land at hand-over. This is a hint only.
    pub(super) fn pending(&self, from: usize, to: usize) -> bool {
        self.marks.pending(from, to)
    }

    /// A speculative miss is retried under FEED. Count only the final
    /// decision in `may`, otherwise one miss can report two queued ranges.
    pub(super) fn may_fast(&self, from: usize, to: usize) -> bool {
        !post_cut() && self.marks.check(from, to, crate::host::finished(), cut_now()) == Verdict::InPlace
    }

    pub(super) fn mark(&self, from: usize, to: usize) {
        self.marks.wrote(from, to, cut_now());
    }
}

static MAPPED: OnceLock<Mapping> = OnceLock::new();

/// The newest host submission past its cut ([`cut_locked`]). Set under the
/// feed's lock.
static CUT: AtomicU64 = AtomicU64::new(0);

/// The newest host submission whose lists were handed to the card
/// ([`executed`], fired from `Host::submit` right after `send_groups` /
/// `send_lists`, on every path past the cut via a guard). P0 (#5707): a
/// write in place decided while `CUT > EXECUTED` would be stamped
/// `CUT + 1` ("first seen by N+1") yet land in card memory ahead of
/// submission N's GPU reads, tearing across them; while the window is open
/// every write falls back to its queued copy instead.
static EXECUTED: AtomicU64 = AtomicU64::new(0);

/// Raised at each cut, under the feed's lock; writes in place decided under
/// it are counted in [`WRITING`] by its parity until their bytes are written.
static EPOCH: AtomicU64 = AtomicU64::new(0);
static WRITING: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Writes in place and bytes; announcements queued instead because of a
/// mark (copy pending, submission in flight) and bytes; and because a cut
/// submission was not handed to the card yet ([`post_cut`]) and bytes;
/// since the last line.
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Whether writes in place are in use (the heap is in card memory the CPU
/// maps and was filled): one load.
pub(super) fn in_use() -> bool {
    mapped().is_some()
}

pub(super) fn mapped() -> Option<&'static Mapping> {
    MAPPED.get()
}

/// The heap's `heap_len` bytes went up whole by a queued copy (the first
/// fill): every stripe waits for its cut.
pub(super) fn start(base: usize, heap_len: usize) {
    let _ = MAPPED.set(Mapping { base, marks: Marks::new(heap_len) });
}

/// Whether a cut submission has not been handed to the card yet (P0,
/// #5707): writes in place must fall back to their queued copies meanwhile.
pub(super) fn post_cut() -> bool {
    CUT.load(Acquire) != EXECUTED.load(Acquire)
}

/// `LARP_HEAP_DIRECT_WAIT_US` (12-18): the longest an announcement waits,
/// with no lock held, for a cut submission to be handed to the card before
/// it decides; 0 (unset) waits not at all.
fn post_cut_wait() -> std::time::Duration {
    static US: OnceLock<u64> = OnceLock::new();
    std::time::Duration::from_micros(*US.get_or_init(|| {
        let us = std::env::var("LARP_HEAP_DIRECT_WAIT_US").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0).min(5_000);
        if us > 0 {
            tracing::info!(us, "the fed heap's direct writes wait for a cut submission's hand-over (LARP_HEAP_DIRECT_WAIT_US)");
        }
        us
    }))
}

/// Waits (yielding, no lock held) while a cut submission is not yet handed to
/// the card, at most [`post_cut_wait`]: the write that follows can then go in
/// place instead of falling back. Counted: waits, microseconds, and waits the
/// limit ended.
pub(super) fn wait_post_cut() {
    if !post_cut() {
        return;
    }
    let most = post_cut_wait();
    if most.is_zero() {
        return;
    }
    let started = std::time::Instant::now();
    // Blocked, not spinning: [`executed`] wakes it (12-19).
    HANDED_WAITERS.fetch_add(1, AcqRel);
    {
        let g = HANDED.0.lock().unwrap_or_else(|e| e.into_inner());
        let (_g, timed) = HANDED
            .1
            .wait_timeout_while(g, most, |_| post_cut())
            .unwrap_or_else(|e| e.into_inner());
        if timed.timed_out() && post_cut() {
            WAITS[2].fetch_add(1, Relaxed);
        }
    }
    HANDED_WAITERS.fetch_sub(1, AcqRel);
    WAITS[0].fetch_add(1, Relaxed);
    WAITS[1].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
}

/// [`wait_post_cut`]'s waits since the last line: count, microseconds, ended
/// by the limit.
static WAITS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Heap offsets `[from, to)` (`from < to`): whether they may be written in
/// place now. Under the feed's lock. Counted.
pub(super) fn may(from: usize, to: usize) -> bool {
    let Some(m) = mapped() else { return false };
    // P0: decided after a cut but before its execute, a write stamped
    // `CUT + 1` would land ahead of that submission's GPU reads.
    if post_cut() {
        COUNTS[6].fetch_add(1, Relaxed);
        COUNTS[7].fetch_add((to - from) as u64, Relaxed);
        return false;
    }
    let verdict = m.marks.check(from, to, crate::host::finished(), cut_now());
    let bytes = (to - from) as u64;
    match verdict {
        Verdict::InPlace => {}
        Verdict::CopyPending => {
            COUNTS[2].fetch_add(1, Relaxed);
            COUNTS[3].fetch_add(bytes, Relaxed);
        }
        Verdict::InFlight => {
            COUNTS[4].fetch_add(1, Relaxed);
            COUNTS[5].fetch_add(bytes, Relaxed);
        }
    }
    verdict == Verdict::InPlace
}

/// Heap offsets `[from, to)` are to be written in place: marked, under the
/// feed's lock.
pub(super) fn wrote(from: usize, to: usize) {
    COUNTS[0].fetch_add(1, Relaxed);
    COUNTS[1].fetch_add((to - from) as u64, Relaxed);
    if let Some(m) = mapped() {
        m.mark(from, to);
    }
}

/// Heap offsets `[from, to)` were queued for a copy. Under the feed's lock.
pub(super) fn queued(from: usize, to: usize) {
    if let Some(m) = mapped() {
        m.marks.queued(from, to);
    }
}

/// Submission `number`'s take of the queued copies (heap-relative offsets).
/// Under the feed's lock.
pub(super) fn sent(ranges: impl Iterator<Item = (u64, u64)>, number: u64, remaining: &[super::SmallWrite]) {
    if let Some(m) = mapped() {
        m.marks.sent_batch(ranges, number, remaining);
    }
}

/// Register under FEED, a fast lane, or OWNED_SENDS. The cut takes the
/// corresponding lock before advancing the epoch it will wait for.
pub(super) fn writing(n: usize) -> u64 {
    let epoch = EPOCH.load(Relaxed);
    WRITING[(epoch & 1) as usize].fetch_add(n as u64, Release);
    epoch
}

/// The `n` writes of `epoch` ([`writing`]) have their bytes in the card
/// buffer. The fence drains the processor's write-combining buffers first:
/// an `SFENCE` on x86-64 (cheaper than a full `SeqCst` fence, and enough:
/// only the CPU's WC stores must land before the GPU is told), a `SeqCst`
/// fence elsewhere.
pub(super) fn written(epoch: u64, n: usize) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: `SFENCE` only orders the CPU's own stores; no memory is
    // touched.
    unsafe {
        std::arch::x86_64::_mm_sfence()
    };
    #[cfg(not(target_arch = "x86_64"))]
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
    WRITING[(epoch & 1) as usize].fetch_sub(n as u64, Release);
}

/// Submission `number` is past its last take of the feed's copies, under the
/// feed's lock (held when the heap is written in place; with buffer objects'
/// writes in place alone, not needed: theirs are decided under their own
/// lock and written inside the close's call): from here on a write in place
/// is first seen by the next one. The epoch whose writes the cut waits for
/// ([`wait_written`]).
pub(super) fn cut_locked(number: u64) -> u64 {
    CUT.fetch_max(number, Relaxed);
    EPOCH.fetch_add(1, Relaxed)
}

/// The newest host submission past its cut ([`cut_locked`]).
pub(super) fn cut_now() -> u64 {
    CUT.load(Relaxed)
}

/// Submission `number`'s lists were handed to the card: from here on a write
/// decided in place is first seen by a later submission, so the post-cut
/// window closes. Fired on every path past the cut (a guard in
/// `Host::submit`); `fetch_max` so a stale fire can never move it back.
pub(super) fn executed(number: u64) {
    let before = EXECUTED.fetch_max(number, Relaxed);
    // Wake the announcements waiting in [`wait_post_cut`] (12-19: they used
    // to spin with `yield_now`, up to 13 game threads at once: CPU profile).
    // Notified under the lock they check under, so no wake is lost.
    // 12-19 (call-time profile: these wakes were ~19 % of the submitting
    // thread): only when this closes the window (no later cut open: waiters
    // would find it still open and sleep again), and notified after passing
    // through the lock, so the woken do not block at once on a held mutex. A
    // waiter that checked under the lock before we took it is waiting by now,
    // so no wake is lost.
    if before < number && HANDED_WAITERS.load(Acquire) > 0 && CUT.load(Acquire) <= number {
        drop(HANDED.0.lock().unwrap_or_else(|e| e.into_inner()));
        HANDED.1.notify_all();
    }
}

/// [`wait_post_cut`]'s waiters block here until [`executed`] moves.
static HANDED: (std::sync::Mutex<()>, std::sync::Condvar) = (std::sync::Mutex::new(()), std::sync::Condvar::new());
/// How many announcements wait in [`wait_post_cut`] (no notify when none).
static HANDED_WAITERS: AtomicU64 = AtomicU64::new(0);

/// The cut's second epoch bump, for object-direct closes: call while holding
/// `OWNED_SENDS` (`crate::shadow`), after [`cut_locked`]. Closes enter their
/// write epoch under that same lock, so one is either counted in an epoch
/// the cut waits for or enters the next one (decided after the cut, hence
/// covered by the [`post_cut`] gate). Returns the waited epoch.
pub(super) fn bump_epoch_locked() -> u64 {
    EPOCH.fetch_add(1, Relaxed)
}

/// A draw record is written after the builder's own write-backs. Only
/// an exact match to a completed direct store in this same interval can
/// be reused. Never compare against write-combined card memory.
pub(super) const DRAW_BYTES: usize = 92;

#[derive(PartialEq, Eq)]
pub(super) struct Draw {
    address: usize,
    frame: u64,
    cut: u64,
    ownership: u64,
    pub(super) bytes: [u8; DRAW_BYTES],
}

impl Draw {
    pub(super) fn snapshot(address: usize, frame: u64, cut: u64, ownership: u64) -> Self {
        let mut bytes = [0; DRAW_BYTES];
        super::take(address, bytes.as_mut_ptr(), DRAW_BYTES);
        Self { address, frame, cut, ownership, bytes }
    }
}

// Two adjacent mutexes on one cache line can still contend on every store.
#[repr(align(64))]
struct OrderLock(Mutex<Option<Draw>>);

const ORDER_SHARDS: usize = u64::BITS as usize;
static ORDER_SHARD: [OrderLock; ORDER_SHARDS] = [const { OrderLock(Mutex::new(None)) }; ORDER_SHARDS];
pub(super) type Order = smallvec::SmallVec<[MutexGuard<'static, Option<Draw>>; 2]>;

/// One bit per destination region, modulo 64. A full turn covers all
/// locks. Rotation also handles the wrap from region 63 to region 0.
fn order_mask(dst: usize, len: usize, shift: u32) -> u64 {
    if len == 0 {
        return 0;
    }
    let first = dst >> shift;
    let last = dst.saturating_add(len - 1) >> shift;
    let n = last - first + 1;
    if n >= ORDER_SHARDS {
        u64::MAX
    } else {
        ((1u64 << n) - 1).rotate_left(first as u32)
    }
}

/// P1. Always take unique regions in increasing lock order. Keep the
/// common one- and two-region cases inline, with no scan of empty slots.
/// Never enter FEED while holding these. The one-lock override maps
/// everything to slot zero on both paths.
fn lock_mask(mut mask: u64) -> Order {
    static ONE: OnceLock<bool> = OnceLock::new();
    if *ONE.get_or_init(|| std::env::var("LARP_HEAP_ORDER_ONE").is_ok_and(|v| v.trim() == "1")) {
        mask = 1;
    }
    let mut held = Order::with_capacity(mask.count_ones() as usize);
    while mask != 0 {
        let i = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        held.push(ORDER_SHARD[i].0.lock().unwrap_or_else(|e| e.into_inner()));
    }
    held
}

/// Original path, with FEED held. Cover the union of the split pieces.
pub(super) fn write_order_of(ranges: &[(usize, *mut u8, usize)]) -> Order {
    lock_mask(ranges.iter().fold(0, |bits, &(_, dst, len)| bits | order_mask(dst as usize, len, 16)))
}

/// Striped path. Take these *before* the decision, even for a queued
/// fallback. Adjacent 4 KiB pages can now proceed independently. This
/// changes only CPU exclusion, never the size of the GPU hazard stripes.
pub(super) fn page_order(dst: usize, len: usize, compare_draw: bool) -> Order {
    let mut order = lock_mask(order_mask(dst, len, 12));
    // A crossing record would need invalidation by either page. Keep
    // just one record per lock. All other writes invalidate every slot
    // they could change, even when they end up in staging.
    if !compare_draw || order.len() != 1 {
        for slot in &mut order {
            **slot = None;
        }
    }
    order
}

/// Waits until the writes in place of `epoch` (decided before its cut) have
/// their bytes in the card buffer: a short spin, then yields, then 1 ms sleep
/// backoff to avoid Windows priority-inversion starvation. The feed's lock is
/// not held.
pub(super) fn wait_written(epoch: u64) {
    let writing = &WRITING[(epoch & 1) as usize];
    for _ in 0..2_000 {
        if writing.load(Acquire) == 0 {
            return;
        }
        std::hint::spin_loop();
    }
    let mut yields = 0u32;
    while writing.load(Acquire) != 0 {
        if yields < 256 {
            yields += 1;
            std::thread::yield_now();
        } else {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

/// The meter's line (`heapfeed::line`), when in use.
pub(super) fn line(frames: f64, fast: u64, fast_bytes: u64) {
    let mut c: [u64; 8] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    c[0] += fast;
    c[1] += fast_bytes;
    if !in_use() {
        return;
    }
    let all = c[0] + c[2] + c[4] + c[6];
    let bytes = c[1] + c[3] + c[5] + c[7];
    tracing::info!(
        "the fed graphics heap written in place (LARP_HEAP_DIRECT=1) per frame: {:.0} ranges ({:.2} MB); \
         queued instead, a copy into the stripe still pending {:.1} ({:.3} MB), \
         the stripe seen by a submission in flight {:.1} ({:.3} MB), \
         a cut submission not yet handed to the card {:.1} ({:.3} MB); {:.2} % in place ({:.2} % of the bytes)",
        c[0] as f64 / frames,
        c[1] as f64 / 1e6 / frames,
        c[2] as f64 / frames,
        c[3] as f64 / 1e6 / frames,
        c[4] as f64 / frames,
        c[5] as f64 / 1e6 / frames,
        c[6] as f64 / frames,
        c[7] as f64 / 1e6 / frames,
        if all == 0 { 0.0 } else { 100.0 * c[0] as f64 / all as f64 },
        if bytes == 0 { 0.0 } else { 100.0 * c[1] as f64 / bytes as f64 },
    );
    let w: [u64; 3] = std::array::from_fn(|i| WAITS[i].swap(0, Relaxed));
    if w[0] > 0 {
        tracing::info!(
            "the fed heap's direct writes waited for a hand-over {:.1} times a frame, {:.3} ms a frame in all, {} ended by the limit",
            w[0] as f64 / frames,
            w[1] as f64 / 1e3 / frames,
            w[2]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Marks, PENDING, SPAN, Verdict, mapped_heap_allowed, may_write};

    #[test]
    fn order_mask_matches_each_touched_region_including_wrap_and_aliases() {
        for shift in [12, 16] {
            let size = 1usize << shift;
            for region in 0..130 {
                for offset in [0, 1, size - 1] {
                    let dst = region * size + offset;
                    for len in [0, 1, 92, size, size + 1, 63 * size, 64 * size, 130 * size] {
                        let mut expected = 0;
                        if len > 0 {
                            for i in region..=(dst + len - 1) / size {
                                expected |= 1u64 << (i % 64);
                            }
                        }
                        assert_eq!(super::order_mask(dst, len, shift), expected);
                    }
                }
            }
        }
        assert_eq!(super::order_mask(usize::MAX - 1, 8, 12), 1 << 63);
        assert_eq!(super::order_mask(4095, 2, 12), 3);
        assert_eq!(super::order_mask(4096, 1, 12), 2);
    }

    // Tests using the process-wide order locks also work with ORDER_ONE.
    static ORDER_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn overlapping_pages_cannot_pass_an_earlier_decision() {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        let _serial = ORDER_TEST.lock().unwrap();
        let boundary = 64 * 4096;
        let first = super::page_order(boundary - 16, 32, false);
        assert!(!first.spilled());
        let card = AtomicU64::new(0);
        let ready = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let second = scope.spawn(|| {
                ready.wait();
                let _order = super::page_order(boundary + 8, 92, false);
                assert_eq!(card.swap(2, Relaxed), 1);
            });
            ready.wait();
            card.store(1, Relaxed);
            drop(first);
            second.join().unwrap();
        });
        assert_eq!(card.load(Relaxed), 2);
        let pieces = [(0, 0x1234usize as *mut u8, 92), (0, 0x1236usize as *mut u8, 4)];
        let same = super::write_order_of(&pieces);
        assert_eq!(same.len(), 1);
        assert!(!same.spilled());
    }

    #[test]
    fn draw_reuse_needs_the_same_bytes_address_frame_cut_and_ownership() {
        use super::{DRAW_BYTES, Draw, page_order};
        let _serial = ORDER_TEST.lock().unwrap();
        let mut bytes = [7u8; DRAW_BYTES + 1];
        let addr = bytes.as_ptr() as usize;
        let dst = 3 * 4096 + 128;
        let snap = |src: &[u8]| Draw::snapshot(src.as_ptr() as usize, 9, 12, 2);
        *page_order(dst, DRAW_BYTES, true)[0] = Some(snap(&bytes));
        {
            let order = page_order(dst, DRAW_BYTES, true);
            let stored = order[0].as_ref().unwrap();
            assert!(stored == &snap(&bytes));
            assert!(stored != &Draw::snapshot(addr + 1, 9, 12, 2));
            assert!(stored != &Draw::snapshot(addr, 10, 12, 2));
            assert!(stored != &Draw::snapshot(addr, 9, 13, 2));
            assert!(stored != &Draw::snapshot(addr, 9, 12, 3));
            bytes[DRAW_BYTES - 1] = 8;
            assert!(stored != &snap(&bytes), "same address, new bytes");
            bytes[DRAW_BYTES - 1] = 7;
            assert!(stored == &snap(&bytes));
        }
        // A partial overwrite from another hook, including a queued
        // write crossing into our page, must invalidate this record.
        drop(page_order(dst - 129, 130, false));
        assert!(page_order(dst, DRAW_BYTES, true)[0].is_none());
    }

    #[test]
    fn striped_writes_copy_current_bytes_and_reject_unsafe_destinations() {
        use super::super::{Event, FAST, LANES, thread_slot, written_striped};
        use super::{DRAW_BYTES, Mapping};
        use std::sync::atomic::Ordering::Relaxed;
        let _serial = ORDER_TEST.lock().unwrap();
        // Ordinary test RAM stands in for the mapped card buffer. Run
        // the actual decision, capture, drain and cache publication.
        #[repr(align(4096))]
        struct Card([u8; 8192]);
        let mut card = Card([0xcc; 8192]);
        let mapping = Mapping { base: card.0.as_mut_ptr() as usize, marks: Marks::new(8192) };
        let mut title = [0x17u8; 8192];
        let send = |src: &[u8], at: usize, len: usize, frame| {
            let start = src.as_ptr() as usize;
            written_striped(&mapping, start, start + at, start + at + len, Event::WriteBack, frame)
        };
        let lane = &FAST[thread_slot() % LANES];
        let hits = || lane.draws[1].load(Relaxed);
        let before = hits();
        assert!(!send(&title, 128, DRAW_BYTES, Some(1)), "first fill is pending");
        assert_eq!(card.0[128], 0xcc);
        mapping.marks.sent([(0, 8192)].into_iter(), 0);
        assert!(send(&title, 128, DRAW_BYTES, Some(1)));
        assert!(send(&title, 128, DRAW_BYTES, Some(1)));
        assert_eq!(hits(), before + 1);
        title[129] = 0xab;
        assert!(send(&title, 128, DRAW_BYTES, Some(1)));
        assert_eq!(card.0[129], 0xab);
        assert!(send(&title, 128, DRAW_BYTES, Some(2)));
        title[129] = 0x33;
        assert!(send(&title, 129, 1, None));
        title[129] = 0xab;
        assert!(send(&title, 128, DRAW_BYTES, Some(2)));
        assert_eq!(card.0[129], 0xab, "a partial overwrite invalidates a previous match");
        assert_eq!(hits(), before + 1);
        assert!(send(&title, 4096 - 16, DRAW_BYTES, Some(2)));
        assert_eq!(&card.0[4080..4080 + DRAW_BYTES], &title[4080..4080 + DRAW_BYTES]);
        mapping.marks.queued(4096, 4097);
        title[4096] = 0x81;
        assert!(!send(&title, 4080, DRAW_BYTES, Some(2)));
        assert_eq!(card.0[4096], 0x17);
        assert_eq!(card.0[127], 0xcc);
        assert_eq!(card.0[128 + DRAW_BYTES], 0xcc);
    }

    #[test]
    fn queued_scratch_blocks_only_its_stripes_and_survives_a_partial_take() {
        use super::super::SmallWrite;
        let span = super::span();
        let marks = Marks::new(3 * span);
        marks.sent([(0, (3 * span) as u64)].into_iter(), 0);
        marks.queued(0, 64);
        marks.queued(span - 16, span + 16);
        assert!(marks.pending(0, 1));
        assert!(marks.pending(span, span + 1));
        assert!(!marks.pending(2 * span, 2 * span + 1));
        assert_eq!(marks.check(2 * span, 2 * span + 1, 7, 7), Verdict::InPlace);
        let pending = SmallWrite { at: (span - 16) as u64, scratch_off: 0, len: 32 };
        marks.sent_batch([(0, 64)].into_iter(), 8, &[pending]);
        assert_eq!(marks.check(0, 1, 8, 8), Verdict::CopyPending);
        marks.sent_batch([(pending.at, 32)].into_iter(), 9, &[]);
        assert!(!marks.pending(0, 2 * span));
        assert_eq!(marks.check(0, 2 * span, 8, 9), Verdict::CopyPending);
        assert_eq!(marks.check(0, 2 * span, 9, 9), Verdict::InPlace);
    }

    #[test]
    fn extending_a_staged_copy_marks_the_next_stripe_until_completion() {
        let marks = Marks::new(2 * SPAN);
        marks.sent([(0, (2 * SPAN) as u64)].into_iter(), 0);
        let at = SPAN - 6;
        let mut len = 5u64;
        marks.queued(at, at + len as usize);
        assert_eq!(marks.check(SPAN, SPAN + 1, 4, 4), Verdict::InPlace);
        let offset = super::super::extend_staged(at as u64, &mut len, 16, (SPAN - 2) as u64, 3, |a, b| marks.queued(a, b));
        assert_eq!((offset, len), (Some(4), 7));
        assert_eq!(marks.check(SPAN, SPAN + 1, 4, 4), Verdict::CopyPending);
        marks.sent([(at as u64, len)].into_iter(), 5);
        assert_eq!(marks.check(SPAN, SPAN + 1, 4, 5), Verdict::CopyPending);
        assert_eq!(marks.check(SPAN, SPAN + 1, 5, 5), Verdict::InPlace);
    }

    #[test]
    fn a_pending_copy_keeps_the_stripe_queued() {
        // Copy cut by submission 10; 9 finished: not yet run.
        assert!(!may_write(10, 0, 9, 9));
        assert!(!may_write(10, 0, 9, 12));
        // 10 finished: the copy has run.
        assert!(may_write(10, 0, 10, 12));
        // Not cut yet: never landed, whatever has finished.
        assert!(!may_write(PENDING, 0, u64::MAX - 1, u64::MAX - 1));
    }

    #[test]
    fn a_submission_in_flight_that_sees_the_stripe_keeps_it_queued() {
        // Written in place for submission 7, which is cut (7) and not finished (6).
        assert!(!may_write(0, 7, 6, 7));
        // Not yet cut (waiting in submit-ahead's line, say): more writes for it are fine.
        assert!(may_write(0, 7, 6, 6));
        // Finished: fine.
        assert!(may_write(0, 7, 7, 9));
    }

    #[test]
    fn untouched_stripes_are_written_in_place() {
        assert!(may_write(0, 0, 0, 0));
        assert!(may_write(3, 2, 5, 8));
    }

    #[test]
    fn a_copy_not_cut_yet_holds_past_finished_submissions() {
        let m = Marks::new(4 * SPAN);
        m.sent([(0, 4 * SPAN as u64)].into_iter(), 10);
        m.queued(SPAN + 5, SPAN + 9);
        assert_eq!(m.check(SPAN, SPAN + 16, 11, 11), Verdict::CopyPending);
        assert_eq!(m.check(0, 16, 11, 11), Verdict::InPlace);
        m.sent([((SPAN + 5) as u64, 4)].into_iter(), 12);
        assert_eq!(m.check(SPAN, SPAN + 16, 11, 12), Verdict::CopyPending);
        assert_eq!(m.check(SPAN, SPAN + 16, 12, 12), Verdict::InPlace);
        // A range over two stripes is held by either.
        assert_eq!(m.check(SPAN - 4, SPAN + 4, 11, 12), Verdict::CopyPending);
    }

    #[test]
    fn the_first_fill_holds_every_stripe_until_it_has_run() {
        let m = Marks::new(3 * SPAN + 1);
        assert_eq!(m.check(0, 1, 50, 50), Verdict::CopyPending);
        assert_eq!(m.check(3 * SPAN, 3 * SPAN + 1, 50, 50), Verdict::CopyPending);
        m.sent([(0, (3 * SPAN + 1) as u64)].into_iter(), 51);
        assert_eq!(m.check(0, 3 * SPAN + 1, 50, 51), Verdict::CopyPending);
        assert_eq!(m.check(0, 3 * SPAN + 1, 51, 51), Verdict::InPlace);
        // Past the heap: not in place.
        assert_eq!(m.check(4 * SPAN, 4 * SPAN + 1, 51, 51), Verdict::CopyPending);
    }

    #[test]
    fn a_write_in_place_holds_its_stripe_while_its_first_viewer_runs() {
        let m = Marks::new(2 * SPAN);
        m.sent([(0, 2 * SPAN as u64)].into_iter(), 1);
        // Written with submissions cut up to 7: 8 sees it first.
        m.wrote(10, 20, 7);
        // 8 not cut (its call waits in submit-ahead's line): still in place.
        assert_eq!(m.check(0, 30, 7, 7), Verdict::InPlace);
        // 8 cut and running: queued.
        assert_eq!(m.check(0, 30, 7, 8), Verdict::InFlight);
        // The other stripe is free.
        assert_eq!(m.check(SPAN, SPAN + 30, 7, 8), Verdict::InPlace);
        // 8 finished.
        assert_eq!(m.check(0, 30, 8, 9), Verdict::InPlace);
        // A copy queued meanwhile wins over the in-flight reason.
        m.wrote(10, 20, 9);
        m.queued(0, 4);
        assert_eq!(m.check(0, 30, 9, 10), Verdict::CopyPending);
    }

    #[test]
    fn the_first_viewer_is_the_queued_copys_submission_under_submit_ahead() {
        let m = Marks::new(SPAN);
        let mut x = 0x2545_F491_4F6C_DD1Du64;
        let (mut cut, mut calls) = (0u64, 0u64);
        let mut line: std::collections::VecDeque<u64> = std::collections::VecDeque::new();
        let mut waiting: Vec<(u64, Option<u64>)> = Vec::new();
        let mut seen_by_waiting_call = 0;
        for _ in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            match x % 7 {
                0 | 1 => {
                    calls += 1;
                    line.push_back(calls);
                }
                2..=4 if !line.is_empty() || x.is_multiple_of(5) => {
                    let call = line.pop_front();
                    cut += 1;
                    for (marked, oldest) in waiting.drain(..) {
                        assert_eq!(marked, cut, "the queued copy would go with cut {cut}");
                        if oldest.is_some() {
                            assert_eq!(call, oldest, "a call made before the write gets its bytes");
                            seen_by_waiting_call += 1;
                        }
                    }
                }
                _ => {
                    m.wrote(0, 8, cut);
                    waiting.push((m.direct[0].load(std::sync::atomic::Ordering::Relaxed), line.front().copied()));
                }
            }
        }
        assert!(seen_by_waiting_call > 0);
    }

    #[test]
    fn no_upload_heaps_falls_back_to_the_copy_queue() {
        assert!(!mapped_heap_allowed(false));
        assert!(mapped_heap_allowed(true));
    }

    #[test]
    fn post_cut_window_and_epoch_wait() {
        use std::sync::atomic::Ordering::Relaxed;
        let _serial = ORDER_TEST.lock().unwrap();
        // P0: CUT past EXECUTED reads as post-cut until the execute fires.
        // (Kept in one test so no other test can interleave on the globals.)
        let cut = super::CUT.load(Relaxed).max(super::EXECUTED.load(Relaxed)) + 1;
        super::cut_locked(cut);
        assert!(super::post_cut(), "a cut without an execute must read as post-cut");
        let mapping = super::Mapping { base: 0, marks: Marks::new(SPAN) };
        mapping.marks.sent([(0, SPAN as u64)].into_iter(), 0);
        assert!(!mapping.may_fast(0, 92), "even an untouched stripe must wait for hand-over");
        super::executed(cut);
        assert!(!super::post_cut(), "the execute must close the window");
        assert!(mapping.may_fast(0, 92));
        // P2: the shared epoch carries an in-flight write past a cut: the
        // cut's waited epoch is the entered one, and its wait blocks until
        // the bytes land. (This is the exact pattern `objdirect::written`
        // and `heapfeed::cut` use.)
        let epoch = super::writing(1);
        let waited = super::cut_locked(super::CUT.load(Relaxed) + 1);
        assert_eq!(waited, epoch);
        std::thread::scope(|s| {
            let waiter = s.spawn(|| super::wait_written(waited));
            std::thread::sleep(std::time::Duration::from_millis(20));
            assert!(!waiter.is_finished(), "the cut must wait for the entered write's bytes");
            super::written(epoch, 1);
            waiter.join().unwrap();
        });
        // Leave no trace: close the second cut's window again.
        super::executed(super::CUT.load(Relaxed));
        assert!(!super::post_cut());

        // A fast decision in any lane must enter WRITING before the cut
        // can bump the epoch, even though it never holds FEED.
        use super::super::{FastLane, pause_lanes};
        let lanes = [FastLane::new(), FastLane::new()];
        let next = super::cut_now() + 1;
        let gate = lanes[1].gate.read().unwrap();
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let cut_thread = scope.spawn(|| {
                let waited = {
                    let _pause = pause_lanes(&lanes);
                    assert!(lanes[0].gate.try_read().is_err());
                    assert!(lanes[1].gate.try_read().is_err());
                    super::cut_locked(next)
                };
                sent.send(waited).unwrap();
                super::wait_written(waited);
                super::executed(next);
            });
            let epoch = super::writing(1);
            drop(gate);
            assert_eq!(received.recv().unwrap(), epoch);
            assert!(super::post_cut());
            assert!(!cut_thread.is_finished());
            super::written(epoch, 1);
            cut_thread.join().unwrap();
        });
        assert!(!super::post_cut());
    }
}
