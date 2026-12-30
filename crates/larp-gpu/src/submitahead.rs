//! Opt-in `LARP_SUBMIT_AHEAD=1`: offloads the title's queue submissions and
//! subsequent queue `Signal`/`Wait` calls onto a dedicated layer thread
//! (`larp-submit-ahead`), preserving strict call order while letting the
//! title's `ExecuteCommandLists` return as soon as host-side command lists are
//! detached.
//!
//! Ported from LarpCity PR #5706 (`LARP_SUBMIT_AHEAD`, GPL-3.0-or-later) and
//! adapted to VODKA's queue (`VecDeque<Held>`, `WAITING_LEN` mirror,
//! `Releaser::Queue` pass accounting).
//!
//! What runs where:
//! - On the title's thread, at `ExecuteCommandLists`: what touches the title's
//!   lists (`crate::list::detach`, `detach_parts` from the first list cut at a
//!   memory-value wait, and frame-generation's note of an upscaler dispatch).
//!   The title may reset its lists immediately once the call returns: the
//!   detached host sides (`crate::list::Detached`: its `HostList`, upload
//!   memory and draw state) are owned by the queued call, exactly as with a
//!   submission a waiting queue holds (`Held::Run`, "the title may reset the
//!   list meanwhile").
//! - On `larp-submit-ahead`, in the order of the title's calls across all
//!   queues: submission preparation and host `ExecuteCommandLists`
//!   (`crate::queue::Ahead::run`), plus any queue `Signal` or `Wait` made while
//!   queued calls are still pending.
//!
//! Drain points ([`drain`]) where the title thread waits until every call
//! queued so far has executed: `PresentX`, final queue `Release`, blocking
//! `SetEventOnCompletion` with no event handle, and a null-queue
//! `ExecuteCommandLists`. (Upstream also drains on queue `Suspend`; this tree
//! has no queue suspend method, so there is no such drain point here.)
//! Fences still signal when their flights land after the worker submits them,
//! so title fence waits remain ordered.
//!
//! Lease lifetimes are thread-independent: [`keep_small`](crate::host)'s
//! `(lease, list)` holds and `Deferred::copies_held` travel with the
//! detached lists and are kept until the flight the worker's `execute_late`
//! starts lands, whichever thread started it. `cardzones::frame()` runs on
//! the title's present after the present drain, so no detached list can race
//! it.
//!
//! Disabled automatically when `LARP_GPU_TIMING` is enabled (no late flights).
//! Logs a periodic summary line alongside the frame line ([`line`]).

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Instant;

/// Maximum queued calls before the title thread waits for room (counted).
const MOST_QUEUED: usize = 64;

/// Whether an opt-in switch value enables the feature (`1`, `on`, `true`).
fn opted_value(v: &str) -> bool {
    let v = v.trim();
    v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true")
}

/// Whether the title's queue calls run on a worker: `LARP_SUBMIT_AHEAD=1` (the
/// emulation's own `larp-submit-ahead`) or `LARP_PC_SUBMIT=1` (the PC
/// renderer's worker, [`crate::submit_port`]). Opt-in, default off.
pub(crate) fn on() -> bool {
    crate::submit_port::active().is_some() || ahead_on()
}

/// Whether `LARP_SUBMIT_AHEAD=1` is active (opt-in, default off).
fn ahead_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !std::env::var("LARP_SUBMIT_AHEAD").is_ok_and(|v| opted_value(&v)) {
            return false;
        }
        if !crate::host::late() {
            tracing::warn!("submit ahead (LARP_SUBMIT_AHEAD): requires late submission, and LARP_GPU_TIMING is set; off");
            return false;
        }
        tracing::info!(
            "submit ahead (LARP_SUBMIT_AHEAD=1): title queue calls run in order on larp-submit-ahead; \
             ExecuteCommandLists returns once host lists are detached"
        );
        true
    })
}

/// A call queued for `larp-submit-ahead`.
enum Work {
    /// A detached title submission.
    Lists(crate::queue::Ahead),
    /// A queue `Signal` or `Wait`.
    Call(Box<dyn FnOnce() + Send>),
    /// A queue `Signal` ([`push_signal`]): `LARP_SUBMIT_MERGE` may run it
    /// after a title submission queued behind it (it only lands later).
    Signal(Box<dyn FnOnce() + Send>),
    /// A present queued behind the frame's submissions ([`push_present`]).
    Present(Box<dyn FnOnce() + Send>),
    /// A PC pass in the stream ([`push_pass`], `crate::instream`): only with the PC submit worker.
    Pass(Box<dyn FnOnce() + Send>),
}

/// `LARP_SUBMIT_MERGE=1` (12-19, call-time CPU profile: the submitting
/// thread 95 % busy, 87 % of it in the kernel, one host submission, fence
/// signal and wakeup per title `ExecuteCommandLists`): the worker sends the
/// title submissions already waiting in its line one after another as one
/// host submission, as a PC renderer submits its frame's lists together.
/// Only consecutive ones for the same host queue with nothing held anywhere,
/// no part cut at a memory-value wait and no card-side wait asked of the
/// later one; queue `Signal`s between them run after the group (their fence
/// lands with it: later, never earlier); any `Wait`, present or other call
/// ends the group. Groups at most [`MERGE_MOST_LISTS`] lists.
fn merge_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_SUBMIT_MERGE").is_ok_and(|v| opted_value(&v));
        if on {
            tracing::info!("submit merge (LARP_SUBMIT_MERGE=1): waiting title submissions go to the card as one");
        }
        on
    })
}

/// The most lists one merged host submission gathers.
const MERGE_MOST_LISTS: usize = 96;

/// Pending calls in FIFO order, plus monotonic pushed/done counters.
struct Line {
    queue: VecDeque<(Work, Instant)>,
    pushed: u64,
    done: u64,
}

static LINE: Mutex<Line> = Mutex::new(Line { queue: VecDeque::new(), pushed: 0, done: 0 });
/// Signalled when work is pushed to [`LINE`].
static GIVEN: Condvar = Condvar::new();
/// Signalled when the worker completes work (wakes drains and full-queue waiters).
static RAN: Condvar = Condvar::new();
/// Lock-free mirror of [`Line::pushed`] and [`Line::done`] for [`busy`] (updated under [`LINE`]).
static PUSHED: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// True on the `larp-submit-ahead` worker thread.
    static WORKER: Cell<bool> = const { Cell::new(false) };
}

fn lock() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether any queued calls have not yet finished running. False when off.
pub(crate) fn busy() -> bool {
    on() && PUSHED.load(SeqCst) != DONE.load(SeqCst)
}

/// Reason the title thread drained the worker ([`drain`]).
#[derive(Clone, Copy)]
pub(crate) enum Drain {
    Present = 0,
    Fence = 1,
    Release = 2,
    Other = 3,
}

// Per-interval telemetry counters.
const CALLS: usize = 0;
const LISTS: usize = 1;
const OTHER: usize = 2;
const TAKE_US: usize = 3;
const RUN_US: usize = 4;
const DELAY_US: usize = 5;
const DELAY_MOST_US: usize = 6;
const QUEUED_MOST: usize = 7;
const FULL: usize = 8;
const FULL_US: usize = 9;
const RUNS: usize = 10;
/// Drains that waited, and their microseconds, by [`Drain`] (2 slots each).
const DRAINS: usize = 11;
/// Runs begun more than [`LATE_US`] after enqueue.
const LATE: usize = DRAINS + 8;
/// `LARP_SUBMIT_MERGE`: title submissions sent inside another's group, signals
/// run after a group, groups of two or more, and why a group ended with a
/// title submission waiting (held anywhere, another host queue, a part cut,
/// a card wait asked, the list cap).
const MERGED: usize = LATE + 1;
const SUNK: usize = MERGED + 1;
const GROUPS: usize = SUNK + 1;
const NOT_MERGED: usize = GROUPS + 1;
const N: usize = NOT_MERGED + crate::queue::MERGE_REFUSALS;

/// Threshold (8 ms, half a 60 FPS frame) past which a queued run is counted late ([`LATE`]).
const LATE_US: u64 = 8_000;

static STATS: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

fn add(i: usize, n: u64) {
    STATS[i].fetch_add(n, Relaxed);
}

/// Spawns `larp-submit-ahead` once; returns false if spawning failed (calls run inline).
fn started() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| match std::thread::Builder::new().name("larp-submit-ahead".into()).spawn(worker) {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(error = %e, "submit ahead (LARP_SUBMIT_AHEAD): failed to spawn worker thread; running inline");
            false
        }
    })
}

/// The PC worker's cap on calls taken and not yet run: a title thread only
/// waits for room above it (counted), never below.
const PC_MOST_QUEUED: usize = 1024;

/// Enqueues `work` in FIFO order behind previously queued calls.
fn push(work: Work) {
    if let Some(port) = crate::submit_port::active() {
        push_port(port, work);
        return;
    }
    if !started() {
        run(work);
        return;
    }
    let mut line = lock();
    if line.queue.len() >= MOST_QUEUED {
        let began = Instant::now();
        while line.queue.len() >= MOST_QUEUED {
            line = RAN.wait(line).unwrap_or_else(|e| e.into_inner());
        }
        add(FULL, 1);
        add(FULL_US, began.elapsed().as_micros() as u64);
    }
    line.queue.push_back((work, Instant::now()));
    line.pushed += 1;
    PUSHED.store(line.pushed, SeqCst);
    STATS[QUEUED_MOST].fetch_max(line.queue.len() as u64, Relaxed);
    drop(line);
    GIVEN.notify_one();
}

/// `LARP_PC_SUBMIT`: hands `work` to the PC renderer's worker. The port is
/// given the job under the line's lock, so the order it receives is the order
/// of [`Line::pushed`]; it never blocks. The line keeps the counts the drain
/// points wait on.
fn push_port(port: &std::sync::Arc<dyn crate::submit_port::SubmitPort>, work: Work) {
    use crate::submit_port::{Job, Kind};
    let (kind, lists) = match &work {
        Work::Lists(a) => (Kind::Lists, a.lists()),
        Work::Call(_) => (Kind::Wait, 0),
        Work::Signal(_) => (Kind::Signal, 0),
        Work::Present(_) => (Kind::Present, 0),
        Work::Pass(_) => (Kind::Pass, 0),
    };
    let mut line = lock();
    if (line.pushed - line.done) as usize >= PC_MOST_QUEUED {
        let began = Instant::now();
        while (line.pushed - line.done) as usize >= PC_MOST_QUEUED {
            line = RAN.wait(line).unwrap_or_else(|e| e.into_inner());
        }
        add(FULL, 1);
        add(FULL_US, began.elapsed().as_micros() as u64);
    }
    line.pushed += 1;
    PUSHED.store(line.pushed, SeqCst);
    STATS[QUEUED_MOST].fetch_max(line.pushed - line.done, Relaxed);
    let at = Instant::now();
    port.submit(Job::new(kind, lists, at, Box::new(move || run_on_port(work, at))));
    drop(line);
}

/// A job on the PC worker: the same accounting as `worker`, then the run.
fn run_on_port(work: Work, at: Instant) {
    WORKER.set(true);
    let delay = at.elapsed().as_micros() as u64;
    add(RUNS, 1);
    add(DELAY_US, delay);
    STATS[DELAY_MOST_US].fetch_max(delay, Relaxed);
    if delay > LATE_US {
        add(LATE, 1);
    }
    crate::teststall::maybe(crate::teststall::Place::Submit);
    let began = Instant::now();
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(work))).is_err() {
        tracing::error!("pc submit (LARP_PC_SUBMIT): a queued title call panicked on the PC submit worker; aborting");
        std::process::abort();
    }
    add(RUN_US, began.elapsed().as_micros() as u64);
    {
        let mut line = lock();
        line.done += 1;
        DONE.store(line.done, SeqCst);
    }
    RAN.notify_all();
}

/// Marks the calling thread as the submit worker ([`crate::submit_port::enter_worker`]).
pub(crate) fn mark_worker() {
    WORKER.set(true);
}

/// Enqueues a detached title submission (taken starting at `began`).
pub(crate) fn push_lists(ahead: crate::queue::Ahead, began: Instant) {
    add(CALLS, 1);
    add(LISTS, ahead.lists() as u64);
    push(Work::Lists(ahead));
    add(TAKE_US, began.elapsed().as_micros() as u64);
}

/// Enqueues a queue `Signal` or `Wait` behind pending calls ([`busy`]).
pub(crate) fn push_call(call: impl FnOnce() + Send + 'static) {
    add(OTHER, 1);
    push(Work::Call(Box::new(call)));
}

/// Enqueues a queue `Signal` behind pending calls ([`Work::Signal`]).
pub(crate) fn push_signal(call: impl FnOnce() + Send + 'static) {
    add(OTHER, 1);
    push(Work::Signal(Box::new(call)));
}

/// Enqueues a present behind pending calls ([`Work::Present`]).
pub(crate) fn push_present(call: impl FnOnce() + Send + 'static) {
    add(OTHER, 1);
    push(Work::Present(Box::new(call)));
}

/// Enqueues a PC pass at its place in the stream (`crate::instream`): only with the PC submit worker
/// (`LARP_PC_SUBMIT=1`), which runs it after the submissions queued before it and before those after.
pub(crate) fn push_pass(call: impl FnOnce() + Send + 'static) {
    add(OTHER, 1);
    push(Work::Pass(Box::new(call)));
}

/// Waits until every call enqueued before this point has run.
/// No-op on the worker thread itself or when the switch is off.
pub(crate) fn drain(why: Drain) {
    if !busy() || WORKER.get() {
        return;
    }
    wait_all(why);
}

fn wait_all(why: Drain) {
    let began = Instant::now();
    let mut line = lock();
    let target = line.pushed;
    if line.done >= target {
        return;
    }
    while line.done < target {
        line = RAN.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    drop(line);
    add(DRAINS + 2 * why as usize, 1);
    add(DRAINS + 2 * why as usize + 1, began.elapsed().as_micros() as u64);
}

fn run(work: Work) {
    match work {
        Work::Lists(ahead) => ahead.run(),
        Work::Call(call) | Work::Signal(call) | Work::Present(call) | Work::Pass(call) => call(),
    }
}

/// `LARP_SUBMIT_MERGE`: with `work` just taken from the line (under its
/// lock), takes the title submissions waiting right behind it that can go
/// with it, and the queue `Signal`s between them, to run after it. Returns
/// how many items were taken.
fn gather(work: &mut Work, line: &mut Line, sunk: &mut Vec<Box<dyn FnOnce() + Send>>) -> u64 {
    let Work::Lists(group) = work else { return 0 };
    if !merge_on() {
        return 0;
    }
    let mut taken = 0;
    let mut merged = 0;
    // Signals taken that no later submission joined: they still run right
    // after the group, in their order, so taking them changes nothing.
    loop {
        if group.lists() >= MERGE_MOST_LISTS {
            if matches!(line.queue.front(), Some((Work::Lists(_), _))) {
                add(NOT_MERGED + crate::queue::MERGE_CAP, 1);
            }
            break;
        }
        match line.queue.front() {
            Some((Work::Signal(_), _)) => {
                let Some((Work::Signal(call), _)) = line.queue.pop_front() else { break };
                sunk.push(call);
                taken += 1;
            }
            Some((Work::Lists(next), _)) => {
                if let Err(why) = group.can_absorb(next) {
                    add(NOT_MERGED + why, 1);
                    break;
                }
                let Some((Work::Lists(next), _)) = line.queue.pop_front() else { break };
                group.absorb(next);
                taken += 1;
                merged += 1;
            }
            _ => break,
        }
    }
    if merged > 0 {
        add(MERGED, merged);
        add(GROUPS, 1);
    }
    add(SUNK, sunk.len() as u64);
    taken
}

/// Worker loop for `larp-submit-ahead`: executes queued calls in strict FIFO order.
fn worker() {
    WORKER.set(true);
    crate::host::frame_thread();
    // Match the title's submit thread priority so queued submissions are not delayed behind bulk workers.
    // SAFETY: GetCurrentThread returns a valid pseudo-handle for this thread.
    unsafe {
        use windows::Win32::System::Threading::*;
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    loop {
        let mut sunk = Vec::new();
        let (work, at, taken) = {
            let mut line = lock();
            while line.queue.is_empty() {
                line = GIVEN.wait(line).unwrap_or_else(|e| e.into_inner());
            }
            let Some((mut work, at)) = line.queue.pop_front() else { continue };
            let taken = gather(&mut work, &mut line, &mut sunk);
            (work, at, taken)
        };
        let delay = at.elapsed().as_micros() as u64;
        add(RUNS, 1);
        add(DELAY_US, delay);
        STATS[DELAY_MOST_US].fetch_max(delay, Relaxed);
        if delay > LATE_US {
            add(LATE, 1);
        }
        // `LARP_TEST_STALL`: a test stall before the item runs (counted in its run time).
        crate::teststall::maybe(crate::teststall::Place::Submit);
        let began = Instant::now();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(work);
            for call in sunk {
                call();
            }
        }))
        .is_err()
        {
            // Mirror the title-thread FFI boundary where unwinding is impossible.
            tracing::error!("submit ahead (LARP_SUBMIT_AHEAD): a queued title call panicked on larp-submit-ahead; aborting");
            std::process::abort();
        }
        add(RUN_US, began.elapsed().as_micros() as u64);
        {
            let mut line = lock();
            line.done += 1 + taken;
            DONE.store(line.done, SeqCst);
        }
        RAN.notify_all();
    }
}

/// Logs per-frame `LARP_SUBMIT_AHEAD` telemetry alongside the periodic frame line.
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let s: [u64; N] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed));
    let per = |v: u64| v as f64 / frames;
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let runs = s[RUNS].max(1);
    let drain = |d: Drain| (per(s[DRAINS + 2 * d as usize]), ms(s[DRAINS + 2 * d as usize + 1]));
    let (present, fence, release, other) =
        (drain(Drain::Present), drain(Drain::Fence), drain(Drain::Release), drain(Drain::Other));
    tracing::info!(
        "submit ahead (LARP_SUBMIT_AHEAD), a frame over {frames:.0} frames: {:.1} title submissions ({:.1} lists) \
         and {:.1} signals and waits behind them; on the title's threads {:.3} ms taking the lists, {:.3} ms waiting \
         at present ({:.1}), {:.3} at a fence ({:.1}), {:.3} at queue release ({:.1}), {:.3} elsewhere ({:.1}), \
         {:.3} for room in a full line ({:.1}); on larp-submit-ahead {:.3} ms running them, begun {:.3} ms after \
         enqueue on average and {:.3} at most, {} runs over 8 ms late; at most {} calls waiting",
        per(s[CALLS]),
        per(s[LISTS]),
        per(s[OTHER]),
        ms(s[TAKE_US]),
        present.1,
        present.0,
        fence.1,
        fence.0,
        release.1,
        release.0,
        other.1,
        other.0,
        ms(s[FULL_US]),
        per(s[FULL]),
        ms(s[RUN_US]),
        s[DELAY_US] as f64 / 1e3 / runs as f64,
        s[DELAY_MOST_US] as f64 / 1e3,
        s[LATE],
        s[QUEUED_MOST],
    );
    if merge_on() {
        let not: Vec<String> = (0..crate::queue::MERGE_REFUSALS)
            .map(|i| format!("{} {:.1}", crate::queue::MERGE_REFUSAL_NAMES[i], per(s[NOT_MERGED + i])))
            .collect();
        tracing::info!(
            "submit merge (LARP_SUBMIT_MERGE), a frame: {:.1} title submissions sent inside {:.1} groups, {:.1} \
             signals run after a group; a group ended with a submission waiting: {}",
            per(s[MERGED]),
            per(s[GROUPS]),
            per(s[SUNK]),
            not.join(", "),
        );
    }
    if let Some((batches, lists)) = crate::host::copy_batch_counts() {
        tracing::info!(
            "copy batch (LARP_COPY_BATCH), a frame: {:.1} copy-queue submissions of {:.1} lists",
            per(batches),
            per(lists),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Drain, Work, opted_value, push, wait_all};
    use std::sync::{Arc, Mutex};

    #[test]
    fn opt_in_parsing_accepts_expected_values() {
        assert!(opted_value("1"));
        assert!(opted_value(" 1 "));
        assert!(opted_value("on"));
        assert!(opted_value("ON"));
        assert!(opted_value("true"));
        assert!(!opted_value("0"));
        assert!(!opted_value("off"));
        assert!(!opted_value("false"));
        assert!(!opted_value(""));
        assert!(!opted_value("2"));
    }

    /// Calls run in strict FIFO order even past a full line, and `wait_all` waits for completion.
    #[test]
    fn calls_run_in_order_and_a_drain_waits_for_them() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        for i in 0..200u32 {
            let seen = Arc::clone(&seen);
            push(Work::Call(Box::new(move || {
                if i % 50 == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                seen.lock().unwrap().push(i);
            })));
        }
        wait_all(Drain::Other);
        assert_eq!(*seen.lock().unwrap(), (0..200).collect::<Vec<_>>());
    }
}
