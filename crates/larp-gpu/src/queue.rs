//! Command queues. Submitted lists run on the host GPU and are waited for,
//! so fence signals complete at once.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::object::{self, E_INVALIDARG, HRESULT, Iid, Object, QUEUE, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

const QUEUE_IIDS: [Iid; 4] = [
    guid(
        0x0ec870a6,
        0x5d7e,
        0x4c22,
        [0x8c, 0xfc, 0x5b, 0xaa, 0xe0, 0x76, 0x16, 0xed],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueDesc {
    kind: u32,
    priority: i32,
    flags: u32,
    nodes: u32,
}

/// The title reads the list type right after the header.
#[repr(C)]
struct Queue {
    object: Object,
    kind: u32,
    desc: QueueDesc,
    /// What the queue was given after a wait for a fence that had not been
    /// reached, in order; it runs when the fence gets there.
    held: std::sync::Mutex<VecDeque<Held>>,
    /// `LARP_FENCE_ON_CARD`: per host queue, the fence value the queue's
    /// next submission goes behind on the card, for a wait put there
    /// ([`wait_now`]); taken by that submission ([`take_after`]).
    after: [AtomicU64; 2],
}
const _: () = assert!(std::mem::offset_of!(Queue, kind) == 0x10);

/// `LARP_FENCE_ON_CARD`: the highest compute queue fence value a wait put
/// on the card asked for since the last present (the present goes behind
/// it, [`present`]'s path).
static PRESENT_AFTER: AtomicU64 = AtomicU64::new(0);

/// What a wait put on the card asks of the queue's next submission (and
/// nothing more of later ones: they follow it on its host queue).
fn take_after(this: This) -> [u64; 2] {
    let q = queue(this);
    [q.after[0].swap(0, Ordering::AcqRel), q.after[1].swap(0, Ordering::AcqRel)]
}

/// One thing a waiting queue holds back.
enum Held {
    /// The queue waits for the fence to reach the value.
    Wait(crate::fence::FenceRef, u64),
    /// A list of the next submission waits for a memory value.
    Value(crate::list::ValueWait),
    /// A submission: the lists' host sides, taken from the title's lists
    /// (which it may reset meanwhile), and the order they run in; and per
    /// host queue (`crate::queues`) the fence value from which the card has
    /// run what came before the bottom-of-pipe write that met a wait before
    /// it ([`value_met`]; 0: none); and the promises (`LARP_PROMISE_VALUE`)
    /// of the waits before it that memory did not meet, which its host queue
    /// waits for on the card before the lists ([`promise_for`], taken in
    /// [`drain_held`] as the wait is passed).
    Run(Vec<crate::list::Detached>, Vec<usize>, [u64; 2], Vec<crate::promise::Promise>),
    /// A signal of the queue's, due after what it holds before it.
    Signal(crate::fence::FenceRef, u64),
    /// `LARP_PRESENT_BEHIND`: the title's present, made once every queue
    /// that held something at it has reached it ([`hold_present`]).
    Present(PresentMark),
    /// `LARP_PC_INSTREAM`: a job of a PC pass, whose place is behind what the queue holds ([`pass_in_order`]).
    Pass(Box<dyn FnOnce() + Send>),
}

/// `LARP_PRESENT_BEHIND=1` (12-19, the console's present): a present made
/// while queues hold parts of the title's frame (its graphics lists behind
/// the CPU gate word a write-back job stores) is held behind them and made
/// by whichever thread releases them, and the title goes on at once, as on
/// the console, where the present waits on the GPU behind the gate and the
/// CPU builds the next frame. The real flip counts held presents as on the
/// card (`crate::host::wait_presents_in_flight`), so the title still never
/// rewrites what a frame not yet done reads, and no longer waits for the
/// gate at every flip (the owner's play, Native 6.9: 578 of 600 flips,
/// 4.6 ms each). Needs the real flip and late submission.
pub(crate) fn present_behind() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PRESENT_BEHIND").is_ok_and(|v| v.trim() == "1")
            && crate::host::late()
            && crate::frame::real_flip_on();
        if on {
            tracing::info!("presents: held behind what the queues hold of the frame, the title goes on (LARP_PRESENT_BEHIND=1)");
        }
        on
    })
}

/// A present held behind what queues hold ([`present_behind`]).
pub(crate) struct HeldPresent {
    texture: std::sync::Arc<crate::resource::HostTexture>,
    over: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    frame: u64,
    resource: usize,
    /// Queues still to reach it, and one for its maker while it is put in
    /// place ([`hold_present`]).
    remaining: std::sync::atomic::AtomicUsize,
    since: std::time::Instant,
}

/// One queue's place for a held present: when it is dropped (the queue
/// reached it, a forced pass took it, or the queue went), the present has
/// one queue fewer to wait for; with none left it is ready to be made.
pub(crate) struct PresentMark(std::sync::Arc<HeldPresent>);

impl Drop for PresentMark {
    fn drop(&mut self) {
        if self.0.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            lock(&READY_PRESENTS).push_back(self.0.clone());
        }
    }
}

/// Held presents every queue has reached, in order, to be made
/// ([`make_ready_presents`]).
static READY_PRESENTS: std::sync::Mutex<VecDeque<std::sync::Arc<HeldPresent>>> = std::sync::Mutex::new(VecDeque::new());
/// Presents taken from the title and not yet made (held or ready): on the
/// card as far as the real flip is concerned.
static HELD_PRESENTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// One maker of presents at a time, so they are made in order.
static MAKING: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// Since the last line: presents held, microseconds from the title's
/// present to its making.
static HELD_PRESENT_STATS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Presents taken from the title and not made yet: held behind the queues
/// ([`HELD_PRESENTS`]) or queued behind the frame's submissions
/// ([`QUEUED_PRESENTS`]). On the card, as far as the real flip goes.
pub(crate) fn held_presents() -> usize {
    HELD_PRESENTS.load(Ordering::Acquire) + QUEUED_PRESENTS.load(Ordering::Acquire)
}

/// Presents held behind what queues hold (a forced pass makes them).
pub(crate) fn held_behind() -> usize {
    HELD_PRESENTS.load(Ordering::Acquire)
}

/// For the real flip's line: presents held since the last, and their
/// average hold in milliseconds.
pub(crate) fn held_present_line() -> (u64, f64) {
    let [n, us] = std::array::from_fn(|i| HELD_PRESENT_STATS[i].swap(0, Ordering::Relaxed));
    (n, if n == 0 { 0.0 } else { us as f64 / n as f64 / 1e3 })
}

/// Shows a picture now: the swap chain's present of the planes.
fn make_present(
    host: &crate::host::Host,
    texture: &crate::resource::HostTexture,
    over: &[std::sync::Arc<crate::resource::HostTexture>],
    frame: u64,
    resource: usize,
) {
    let reflex = crate::reflex::present_begin();
    let shown = host.present(texture, over, frame);
    crate::reflex::present_end(reflex);
    #[cfg(feature = "diagnostics")]
    blinks(frame, resource as This, shown);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (shown, resource);
}

/// Holds the present behind every queue that holds something now (a mark
/// at its back), or makes it at once if, by the time it looks, none does.
fn hold_present(
    texture: std::sync::Arc<crate::resource::HostTexture>,
    over: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    frame: u64,
    resource: usize,
) {
    let job = std::sync::Arc::new(HeldPresent {
        texture,
        over,
        frame,
        resource,
        remaining: std::sync::atomic::AtomicUsize::new(1),
        since: std::time::Instant::now(),
    });
    HELD_PRESENTS.fetch_add(1, Ordering::AcqRel);
    {
        // A queue is freed only with `RELEASING` or `WAITING` held: the
        // copy of the list is read under the former, as a pass does.
        let _one = releasing(Releaser::Present);
        let queues = lock(&WAITING).clone();
        for q in queues {
            // SAFETY: a live queue, as in [`drain_held`].
            let held = unsafe { &(*(q as *const Queue)).held };
            let mut held = lock(held);
            if !held.is_empty() {
                job.remaining.fetch_add(1, Ordering::AcqRel);
                held.push_back(Held::Present(PresentMark(job.clone())));
            }
        }
    }
    // The maker's own count: with no queue to wait for, it is ready now.
    drop(PresentMark(job));
    // The gate may have opened meanwhile: a pass, then what is ready.
    release_held(false, Releaser::Present);
}

/// Makes the held presents every queue has reached, in order.
fn make_ready_presents() {
    if HELD_PRESENTS.load(Ordering::Acquire) == 0 {
        return;
    }
    let _making = lock(&MAKING);
    loop {
        let Some(p) = lock(&READY_PRESENTS).pop_front() else {
            break;
        };
        if let Some(host) = crate::host::host() {
            make_present(host, &p.texture, &p.over, p.frame, p.resource);
        }
        HELD_PRESENT_STATS[0].fetch_add(1, Ordering::Relaxed);
        HELD_PRESENT_STATS[1].fetch_add(p.since.elapsed().as_micros() as u64, Ordering::Relaxed);
        // After the present went on the card (`host.present` counted it in
        // flight), so the real flip's count never dips in between.
        HELD_PRESENTS.fetch_sub(1, Ordering::AcqRel);
        crate::host::presents_changed();
    }
}

/// The queues that hold something (their addresses). A queue is taken off
/// it and freed with this lock and [`RELEASING`] held ([`release`]): who
/// reads a queue through it holds one of the two.
static WAITING: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
/// Lock-free mirror of `WAITING.len()` so `release_held()` skips the mutex
/// completely when no queue is waiting.
static WAITING_LEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many of the title's queues hold submissions behind a wait now (not
/// yet sent to the card): the real flip (`LARP_REAL_FLIP`,
/// `crate::frame::wait`) waits for none, as the console's flip comes after
/// everything queued before the present has run.
pub(crate) fn queues_holding() -> usize {
    WAITING_LEN.load(Ordering::Acquire)
}

/// 12-20, the hang dump ([`crate::host::hangdump`]): the title's queues that
/// hold something and each one's held items in order (a wait with the
/// fence's value now, a memory value wait, a run with its lists, orders and
/// promises, a signal, a present), and [`WAITING_LEN`]. Takes no lock it
/// would wait for: a locked list says so and is left out.
pub(crate) fn dump_held() -> Vec<String> {
    let mut out = vec![format!(
        "title queues: WAITING_LEN {}, presents held behind queues {}, queued {}",
        WAITING_LEN.load(Ordering::Acquire),
        HELD_PRESENTS.load(Ordering::Acquire),
        QUEUED_PRESENTS.load(Ordering::Acquire),
    )];
    let Ok(waiting) = WAITING.try_lock() else {
        out.push("title queues: the list of waiting queues is locked".to_string());
        return out;
    };
    for &q in waiting.iter() {
        // SAFETY: a live queue: one is freed only with `WAITING` held, as in
        // [`hold_present`].
        let queue = unsafe { &*(q as *const Queue) };
        let Ok(held) = queue.held.try_lock() else {
            out.push(format!("title queue {q:#x}: its held list is locked"));
            continue;
        };
        out.push(format!(
            "title queue {q:#x} (list type {}, runs on the {} host queue) holds {} items, oldest first:",
            queue.kind,
            crate::queues::name(crate::queues::for_kind(queue.kind)),
            held.len()
        ));
        for (i, item) in held.iter().enumerate().take(64) {
            let what = match item {
                Held::Wait(fence, value) => {
                    format!("Wait for fence {:#x} >= {value} (fence now {})", fence.addr(), crate::fence::value(fence.as_this()))
                }
                Held::Value(_) => "Value: a list waits for a memory value".to_string(),
                Held::Run(lists, order, after, promises) => {
                    format!("Run: {} lists, run order {order:?}, behind fences {after:?} (graphics, compute), promises {promises:?}", lists.len())
                }
                Held::Signal(fence, value) => {
                    format!("Signal fence {:#x} = {value} (fence now {})", fence.addr(), crate::fence::value(fence.as_this()))
                }
                Held::Present(_) => "Present".to_string(),
                Held::Pass(_) => "a PC pass".to_string(),
            };
            out.push(format!("  held {i}: {what}"));
        }
        if held.len() > 64 {
            out.push(format!("  ... {} more", held.len() - 64));
        }
    }
    out
}

// A second queue could mask a missing first-wait registration in these tests.
#[cfg(test)]
pub(crate) static QUEUE_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// One pass of [`release_held`] at a time. A queue's own submissions keep
/// their order without it: a pass holds the queue's `held` lock from
/// taking a submission off its front until the submission is sent, so a
/// second pass cannot send the one behind it first. What it orders is the
/// pass's last word, [`STANDS_AT_VALUE`]: each pass says whether a queue
/// is left standing at an unmet memory value, and with two passes at once
/// an older pass's "no" could land after a newer pass's "yes", and the
/// watcher ([`watch_values`]) would sleep while a queue stands at the gate.
/// It is held for the whole pass, waits for the card included, and is not
/// narrowed: every wait for the card inside a pass is also under the host's
/// submission lock (a submission sent or waited for, a settle for a value
/// wait), which any caller that could send work needs as well, so a
/// narrower lock would free no one to send. It also keeps a queue from
/// being freed while a pass reads it from its copy of [`WAITING`]
/// ([`release`]).
static RELEASING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Who waits to take [`RELEASING`] ([`RELEASE_WAITED`]'s places).
#[derive(Clone, Copy)]
pub(crate) enum Releaser {
    /// The title's queue calls: a submission, a wait, the release of a
    /// queue.
    Queue = 0,
    /// The title's present.
    Present = 1,
    /// A fence set at once by a signal (`crate::fence`): the title's
    /// signal on the fence, or a queue's that nothing holds back.
    Fence = 2,
    /// The thread that looks at the queues after a landing
    /// (`crate::host`).
    Helper = 3,
    /// The thread that watches the memory value a queue stands at
    /// ([`watch_values`]).
    Watcher = 4,
}

/// Since the last frame-rate line: microseconds spent waiting to take
/// [`RELEASING`], by [`Releaser`].
static RELEASE_WAITED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// [`RELEASING`], taken for `by`, its wait counted.
fn releasing(by: Releaser) -> std::sync::MutexGuard<'static, ()> {
    let waiting = std::time::Instant::now();
    let one = lock(&RELEASING);
    RELEASE_WAITED[by as usize].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
    one
}

/// For the frame-rate line: [`RELEASE_WAITED`] since the last one, and
/// zeroed.
pub(crate) fn release_waited() -> [u64; 5] {
    RELEASE_WAITED.each_ref().map(|w| w.swap(0, Ordering::Relaxed))
}

/// Whether a queue stands at a wait for a memory value that is not met
/// ([`release_held`] says so each time it has looked), and the word for the
/// thread that watches such memory ([`watch_values`]).
static STANDS_AT_VALUE: (std::sync::Mutex<bool>, std::sync::Condvar) =
    (std::sync::Mutex::new(false), std::sync::Condvar::new());

/// How often the memory of a value wait a queue stands at is read.
const VALUE_WATCH: std::time::Duration = std::time::Duration::from_micros(100);

/// The thread that reads the memory value a queue stands at, while one
/// does, and has the queues looked at once it is met.
///
/// A queue's wait for a memory value is the card's on the console: the
/// card goes on when the value is there, whoever stored it. The title
/// stores one such value with its CPU, with no call of ours behind the
/// store: its CPU gate word, by a job that nothing on its CPU waits for.
/// Everything else that
/// looks at the queues is a call of the title's or a landing of ours
/// ([`release_held`]'s callers), and the title need not make one: its
/// render thread, in a synchronous texture read-back, submits and then
/// spins on its fence's memory, the signal of which the queue holds behind
/// the gate's wait. With the store after the last look, no frame followed
/// (five runs, the first frame of the world at a cap of
/// 60).
fn watch_values() {
    crate::host::frame_thread();
    loop {
        {
            let mut stands = lock(&STANDS_AT_VALUE.0);
            while !*stands {
                let _noted = crate::stall::doing(crate::stall::Doing::Idle, 0);
                stands = STANDS_AT_VALUE.1.wait(stands).unwrap_or_else(|e| e.into_inner());
            }
        }
        std::thread::sleep(VALUE_WATCH);
        // Without a wait for a lock a looker holds: it looks itself.
        let met = WAITING.try_lock().is_ok_and(|waiting| {
            waiting.iter().any(|&q| {
                // SAFETY: a live queue: one is freed and taken off the list with the list locked ([`release`]).
                let held = unsafe { &(*(q as *const Queue)).held };
                held.try_lock().is_ok_and(|held| matches!(held.front(), Some(Held::Value(wait)) if wait.met()))
            })
        });
        if met {
            static SEEN: AtomicU64 = AtomicU64::new(0);
            let seen = SEEN.fetch_add(1, Ordering::Relaxed) + 1;
            if seen <= 4 || seen.is_power_of_two() {
                tracing::debug!(
                    times = seen,
                    "queues: a memory value a queue stood at was stored with no call behind it; the queues are looked at"
                );
            }
            release_held(false, Releaser::Watcher);
        }
    }
}

/// Says whether a queue stands at an unmet wait for a memory value
/// ([`STANDS_AT_VALUE`]), and starts the thread that watches for it.
fn stands_at_value(stands: bool) {
    let mut now = lock(&STANDS_AT_VALUE.0);
    if *now == stands {
        return;
    }
    *now = stands;
    drop(now);
    if stands {
        static WATCHER: std::sync::Once = std::sync::Once::new();
        WATCHER.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("larp-value-wait".into()).spawn(watch_values) {
                tracing::warn!(error = %e, "queues: no thread to watch the memory values they wait for");
            }
        });
        STANDS_AT_VALUE.1.notify_one();
    }
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

// Queues wait for fences, and a list is cut into host lists at its waits
// for memory values (`crate::list::cut`): a queue runs a submission part by
// part ([`submit_cut`]), standing at each wait until the value is in
// memory, with everything recorded before the wait run and its
// bottom-of-pipe writes done, as on the console.
//
// Holding a submission whole made the title's queues wait for each other:
// a graphics submission was held for a value a compute list writes, and
// that compute list for a value an earlier list of the same graphics
// submission writes. Nothing moved until the present forced it, and the
// title reached its present only after waiting about 2.5 s, every frame
// (four runs: 2.4-2.9 s from the last submission to the present call,
// 13-32 ms before waits were honoured; the frame's main graphics
// submissions, 88 lists, ran forced, the compute lists before them).
// Held list by list a wait still held its whole list: the title's lists
// are chains of jobs, each behind a wait for a value another queue's list
// writes in the middle of its own chain (one frame: a compute
// list of 433 commands with 13 waits; graphics lists of the form "341
// dispatches, wait, draws"), so two lists each waited for a write behind
// the other's wait and only the present moved them, in the wrong order.
//
// A present runs what queues still hold: a wait is not kept across frames.

/// A submission to a queue whose lists are cut at their waits.
/// The lists before the first one that waits run at once if the queue
/// holds nothing; the rest goes behind what the queue holds, part by part
/// (`crate::list::detach_parts`): the waits of a part, then its host
/// lists. [`release_held`] runs the queue's line as far as the values are
/// there, now and whenever a submission has run.
fn submit_cut(this: This, lists: &[This], cuts: Vec<crate::instream::Cut>) {
    let Some(host) = crate::host::host() else {
        crate::instream::dropped(&cuts, "no host device");
        return;
    };
    // `LARP_SUBMIT_AHEAD`: detach host lists on the title thread and prepare/submit on the layer thread.
    if crate::submitahead::on() {
        let began = std::time::Instant::now();
        if !cuts.is_empty() {
            submit_in_stream(this, lists, &cuts, began);
            return;
        }
        let ahead = Ahead::take(this, lists);
        crate::dlssfg::submitted(lists);
        crate::submitahead::push_lists(ahead, began);
        return;
    }
    // (`crate::instream::find` finds nothing unless the PC submit worker is in use, so there are no cuts here.)
    crate::instream::dropped(&cuts, "the submission is not queued to the PC worker");
    let held = lock(&queue(this).held);
    let first = if held.is_empty() {
        lists
            .iter()
            .position(|&l| crate::list::cut_list(l))
            .unwrap_or(lists.len())
    } else {
        0
    };
    #[cfg(feature = "diagnostics")]
    crate::capture::op(this as usize, || {
        let named: Vec<String> = lists
            .iter()
            .map(|&l| match crate::list::host_list(l) {
                Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                None => format!("title {l:?}"),
            })
            .collect();
        format!(
            "SUBMIT queue kind {:?} held {} lists {named:?} (the first {first} run at once, the rest part by part)",
            Some(queue(this).kind),
            first < lists.len()
        )
    });
    let late = first > 0 && crate::host::late();
    // A concurrent signal or wait on this title queue goes after every
    // group of the immediate submission.
    let sent = late && crate::host::sendprep::execute(host, &lists[..first], crate::queues::for_kind(queue(this).kind));
    drop(held);
    if late && !sent {
        // Sent to the card and not waited for: their host sides are taken
        // from the title's lists (which it may reset before they have run)
        // and come back, with their tables' slots, when they are settled.
        let (taken, order) = crate::list::detach(&lists[..first]);
        host.execute_late(taken, order, crate::queues::for_kind(queue(this).kind), [0; 2]);
    } else if first > 0 && !late {
        let now: Vec<_> = lists[..first]
            .iter()
            .flat_map(|&l| crate::list::host_lists_of(l))
            .collect();
        host.execute(&now);
        // They have run: their descriptor tables' slots are free again, as
        // on the path without cuts ([`execute`]). This path replaced that
        // one without the call, so the lists that run at once kept their
        // slots until the title's reset and the ring ran out as before
        // (one run: 3,143 of 15,942 tables refused in one frame).
        crate::list::tables_done(&lists[..first]);
    }
    // An upscaler dispatch among them is the one the next present's frame
    // generation goes by, whether its list runs now or is held at a wait:
    // the present runs what the queues still hold before it shows anything.
    crate::dlssfg::submitted(lists);
    if first < lists.len() {
        let parts = crate::list::detach_parts(&lists[first..]);
        // `LARP_PROMISE_NOHOLD`: the parts whose waits are met or promised
        // go to the card at once; the rest is held as before.
        let parts = send_parts_direct(this, parts, false);
        static SEEN: AtomicU64 = AtomicU64::new(0);
        if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
            tracing::debug!(
                kind = queue(this).kind,
                lists = lists.len(),
                run_at_once = first,
                parts = parts.len(),
                waits = parts.iter().map(|p| p.0.len()).sum::<usize>(),
                "queues: a submission is given to its queue part by part (its lists wait for memory values)"
            );
        }
        // Nothing held (all sent at once): the queue is not marked waiting.
        let any_held = !parts.is_empty();
        {
            let mut held = lock(&queue(this).held);
            for (waits, taken, order) in parts {
                held.extend(waits.into_iter().map(Held::Value));
                held.push_back(Held::Run(taken, order, [0; 2], Vec::new()));
                crate::promise::part(false);
            }
        }
        if any_held {
            mark_waiting(this);
        }
    }
    // What ran may be what another queue waits for, and what was just
    // given to the queue may be free to run already.
    release_held(false, Releaser::Queue);
}

/// `LARP_PC_INSTREAM=1` (`crate::instream`): the submission given to the PC worker in pieces. The title's
/// lists before a cut go as one submission, the PC pass of the cut follows as a job of its own (a closed PC
/// list run on the same host queue, behind them, with no fence), then the lists from the cut go on, the
/// next cut the same way; a pass that wants an end job (the check's copy of the engine's output) gets it
/// behind the last piece. The pieces are given in order under the title thread's one call, so the worker
/// runs them in that order.
fn submit_in_stream(this: This, lists: &[This], cuts: &[crate::instream::Cut], began: std::time::Instant) {
    let _timed = InStreamTimer(std::time::Instant::now());
    // As the plain path does, before anything is given to the worker: frame generation keys the submission's upscaler dispatch
    // by the title's lists, and the worker may run the first piece as soon as it is given (a note made after it was run is a note the
    // present's frame generation did not have).
    crate::dlssfg::submitted(lists);
    let to = crate::queues::for_kind(queue(this).kind);
    let me = this as usize;
    let total = lists.len();
    let mut from = 0;
    for cut in cuts {
        let at = cut.index.min(total);
        if at > from {
            crate::submitahead::push_lists(Ahead::take(this, &lists[from..at]), began);
            from = at;
        }
        let (ticket, index) = (cut.ticket, at);
        crate::submitahead::push_pass(move || crate::instream::run(me as This, ticket, to, index, total));
    }
    if from < total {
        crate::submitahead::push_lists(Ahead::take(this, &lists[from..]), began);
    }
    for cut in cuts.iter().filter(|c| c.end) {
        let ticket = cut.ticket;
        crate::submitahead::push_pass(move || crate::instream::end(me as This, ticket, to));
    }
}

/// Counts the time [submit_in_stream] took on its thread (crate::instream::split_stats).
struct InStreamTimer(std::time::Instant);

impl Drop for InStreamTimer {
    fn drop(&mut self) {
        crate::instream::note_split(self.0.elapsed());
    }
}

/// Runs a PC pass's job in its place in the title queue's order, on the submit worker: at once if the queue
/// holds nothing, else as the last thing the queue holds, run by the pass that releases what is in front of
/// it. A list that waits for a fence or a memory value is held here on the CPU, so a job that went straight
/// to the host queue would overtake it: a job behind the submission would read what the lists wrote a frame
/// ago. `job` is told whether it was held. (Only the worker adds to what queues hold, and it is here, so
/// nothing can come in between; a release that is under way has the lock until its part is on the queue.)
pub(crate) fn pass_in_order(this: This, job: impl FnOnce(bool) + Send + 'static) {
    {
        let mut held = lock(&queue(this).held);
        if !held.is_empty() {
            held.push_back(Held::Pass(Box::new(move || job(true))));
            return;
        }
    }
    job(false);
}

/// Why `LARP_SUBMIT_MERGE` sent a waiting title submission on its own
/// ([`Ahead::can_absorb`]; the cap is counted by `crate::submitahead`).
pub(crate) const MERGE_HELD: usize = 0;
pub(crate) const MERGE_OTHER_QUEUE: usize = 1;
pub(crate) const MERGE_CUT: usize = 2;
pub(crate) const MERGE_AFTER: usize = 3;
pub(crate) const MERGE_CAP: usize = 4;
pub(crate) const MERGE_REFUSALS: usize = 5;
pub(crate) const MERGE_REFUSAL_NAMES: [&str; MERGE_REFUSALS] =
    ["held", "other host queue", "cut part", "card wait", "list cap"];

/// `LARP_SUBMIT_AHEAD` (`crate::submitahead`): detached title submission sent on the layer thread.
/// Ported from LarpCity PR #5706 (GPL-3.0-or-later), adapted to VODKA's
/// queue (`VecDeque<Held>` with the `WAITING_LEN` mirror).
pub(crate) struct Ahead {
    queue: usize,
    to: usize,
    head: Vec<(Vec<crate::list::Detached>, Vec<usize>)>,
    tail: crate::list::Parts,
    lists: usize,
}

// SAFETY: detached host command lists are Send, and the queue stays live until `release`,
// which drains `submitahead` first.
unsafe impl Send for Ahead {}

impl Ahead {
    fn take(this: This, lists: &[This]) -> Ahead {
        let cut = lists.iter().position(|&l| crate::list::cut_list(l)).unwrap_or(lists.len());
        let head = if cut > 0 { vec![crate::list::detach(&lists[..cut])] } else { Vec::new() };
        let tail = if cut < lists.len() { crate::list::detach_parts(&lists[cut..]) } else { Vec::new() };
        Ahead {
            queue: this as usize,
            to: crate::queues::for_kind(queue(this).kind),
            head,
            tail,
            lists: lists.len(),
        }
    }

    pub(crate) fn lists(&self) -> usize {
        self.lists
    }

    /// `LARP_SUBMIT_MERGE` (`crate::submitahead`), on its worker with the
    /// line locked: whether `next`, queued right behind this submission (with
    /// at most queue `Signal`s between), can go to the card in the same host
    /// submission, or why not ([`MERGE_REFUSAL_NAMES`]). Nothing held by any
    /// queue (only this worker adds to what queues hold, and it is here:
    /// none can be added before the group runs), neither cut at a
    /// memory-value wait, the same host queue, and no card-side wait asked
    /// of `next`'s queue (one asked of this one's is taken for the group).
    pub(crate) fn can_absorb(&self, next: &Ahead) -> Result<(), usize> {
        if WAITING_LEN.load(Ordering::Acquire) != 0 {
            return Err(MERGE_HELD);
        }
        if self.to != next.to {
            return Err(MERGE_OTHER_QUEUE);
        }
        if !self.tail.is_empty() || !next.tail.is_empty() || self.head.len() != 1 || next.head.len() != 1 {
            return Err(MERGE_CUT);
        }
        if next.queue != self.queue {
            let q = queue(next.queue as This);
            if q.after[0].load(Ordering::Acquire) != 0 || q.after[1].load(Ordering::Acquire) != 0 {
                return Err(MERGE_AFTER);
            }
        }
        Ok(())
    }

    /// Appends `next` ([`Ahead::can_absorb`]) to this submission's lists, in
    /// order after its own.
    pub(crate) fn absorb(&mut self, mut next: Ahead) {
        let Some((lists, order)) = self.head.first_mut() else { return };
        let Some((more, more_order)) = next.head.pop() else { return };
        let base = lists.len();
        lists.extend(more);
        order.extend(more_order.into_iter().map(|i| i + base));
        self.lists += next.lists;
    }

    pub(crate) fn run(self) {
        let this = self.queue as This;
        let Some(host) = crate::host::host() else {
            return;
        };
        let (now, behind) = if lock(&queue(this).held).is_empty() {
            (self.head, Vec::new())
        } else {
            (Vec::new(), self.head)
        };
        // `LARP_FENCE_ON_CARD`: a wait put on the card goes with the first
        // of what follows it (sent now or held), as a held part's met wait
        // does ([`drain_held`]); the rest follow it on its host queue.
        for (taken, order) in now {
            host.execute_late(taken, order, self.to, take_after(this));
        }
        // `LARP_PROMISE_NOHOLD`: not past what the queue holds (a head that
        // was held keeps the tail behind it).
        let tail = if behind.is_empty() { send_parts_direct(this, self.tail, true) } else { self.tail };
        let mut pushed = false;
        {
            let mut held = lock(&queue(this).held);
            for (taken, order) in behind {
                held.push_back(Held::Run(taken, order, take_after(this), Vec::new()));
                crate::promise::part(false);
                pushed = true;
            }
            for (waits, taken, order) in tail {
                held.extend(waits.into_iter().map(Held::Value));
                held.push_back(Held::Run(taken, order, take_after(this), Vec::new()));
                crate::promise::part(false);
                pushed = true;
            }
        }
        if pushed {
            mark_waiting(this);
        }
        release_held(false, Releaser::Queue);
    }
}

/// Keep the fast path in `release_held` in sync with every source of waits,
/// including a queue waiting on its first fence (vodka-rdna 66a9a94).
fn mark_waiting(this: This) {
    let mut waiting = lock(&WAITING);
    if !waiting.contains(&(this as usize)) {
        waiting.push(this as usize);
        WAITING_LEN.store(waiting.len(), Ordering::Release);
    }
}

/// Adds `what()` to what the queue holds, if it holds anything (it waits
/// for a fence): whether it was added.
fn hold(this: This, what: impl FnOnce() -> Held) -> bool {
    if this.is_null() {
        return false;
    }
    let mut held = lock(&queue(this).held);
    if held.is_empty() {
        return false;
    }
    held.push_back(what());
    true
}

/// Runs what waiting queues hold as far as their fences have been reached
/// (`all`: all of it), each queue's in the order it was given. Called
/// where a fence may have moved: after a signal and after a submission (a
/// list's bottom-of-pipe write may be into a fence), never from inside
/// one. `by` says who calls, for the count of waits to take
/// [`RELEASING`].
pub(crate) fn release_held(all: bool, by: Releaser) {
    release_held_queues(all, by);
    // `LARP_PRESENT_BEHIND`: presents every queue has reached now.
    make_ready_presents();
}

fn release_held_queues(all: bool, by: Releaser) {
    if WAITING_LEN.load(Ordering::Acquire) == 0 {
        return;
    }
    if lock(&WAITING).is_empty() {
        return;
    }
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Release);
    // `LARP_OPT_RELEASE_HELD`: passes that do not wait for another.
    if crate::renderopt::release_held() {
        release_held_flagged(all, by);
        return;
    }
    let _one = releasing(by);
    drain_held(all);
}

/// `LARP_OPT_RELEASE_HELD` (ported from the newer source tree): set by a
/// pass that found [`RELEASING`] held and left; the holder, having let the
/// lock go, finds it and runs one more pass (not forced).
///
/// Nothing is lost: the flag is set (sequentially consistent) before the
/// failed try-lock, so the holder that made it fail lets the lock go after
/// the set, and every holder reads the flag after letting the lock go; a
/// holder clears it only right before a pass, which then sees what the
/// flag was set for. A holder that finds the flag but cannot take the lock
/// again leaves it to the thread that has the lock, which reads the flag
/// in its turn. Every holder of [`RELEASING`] does so ([`release`] too).
static RECHECK: AtomicBool = AtomicBool::new(false);

/// [`release_held`] with `LARP_OPT_RELEASE_HELD`: a title queue call, the
/// helper and the value watcher, not forcing, leave at a held lock (the
/// flag set); a fence signal and the present wait for it as before.
fn release_held_flagged(all: bool, by: Releaser) {
    let speculative = !all && matches!(by, Releaser::Queue | Releaser::Helper | Releaser::Watcher);
    let mut one = if speculative {
        RECHECK.store(true, Ordering::SeqCst);
        match RELEASING.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                return;
            }
        }
    } else {
        releasing(by)
    };
    let mut all = all;
    loop {
        RECHECK.store(false, Ordering::SeqCst);
        drain_held(all);
        drop(one);
        if !RECHECK.load(Ordering::SeqCst) {
            break;
        }
        // A rerun never forces: what was left for it is a speculative pass.
        all = false;
        one = match RELEASING.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                break;
            }
        };
    }
}

/// One pass over the waiting queues, [`RELEASING`] held by the caller.
fn drain_held(all: bool) {
    // Whether a queue is left standing at a memory value: the last pass
    // over the queues says (it moves nothing).
    let mut at_value;
    loop {
        at_value = false;
        let queues = lock(&WAITING).clone();
        let mut moved = false;
        for q in queues.iter().copied() {
            // SAFETY: a live queue: one is freed and taken off the list
            // only with `RELEASING` held, which this pass holds
            // ([`release`]).
            let held = unsafe { &(*(q as *const Queue)).held };
            let mut held = lock(held);
            loop {
                // `LARP_PROMISE_VALUE`: the promise the queue passes a wait
                // on, which the part behind it waits for on the card.
                let mut promised = None;
                // `LARP_NATIVE_LABELS`: the wait is made a host queue wait.
                let mut labelled = false;
                let met = match held.front() {
                    None => break,
                    // (A real fence's wait is never held here: it is a wait of
                    // the host queue, made when the queue gets to it.)
                    // (12-20) A real fence's wait goes on as a card wait once its
                    // signal is out ([`crate::fence::native_issued`]); before that
                    // it is held on the word, as an emulated fence's wait is.
                    Some(Held::Wait(fence, value))
                        if !all
                            && !crate::fence::native_issued(fence.as_this(), *value)
                            && crate::fence::value(fence.as_this()) < *value =>
                    {
                        break;
                    }
                    // (12-20) `LARP_NATIVE_LABELS`: a wait for a label whose signal
                    // is out is the host queue's wait for its fence, before
                    // the memory is looked at; any other goes on as before.
                    Some(Held::Value(wait)) if !all && crate::labels::on() && label_wait(q, wait) => {
                        labelled = true;
                        Some([0; 2])
                    }
                    Some(Held::Value(wait)) => match value_met(wait) {
                        None if !all => {
                            // SAFETY: a live queue, as above.
                            let own = crate::queues::for_kind(unsafe { (*(q as *const Queue)).kind });
                            // `LARP_NATIVE_FENCE`: a wait for a real fence's
                            // word is the host queue's wait for the fence,
                            // put on the card before the part behind it.
                            if let Some(counter) = wait.counter_value()
                                && crate::fence::word_wait(wait.place().0, |f| {
                                    crate::host::host().is_some_and(|host| host.title_wait(own, f, counter))
                                })
                            {
                                Some([0; 2])
                            } else {
                                match promise_for(own, wait) {
                                    Some(p) => {
                                        promised = Some(p);
                                        Some([0; 2])
                                    }
                                    None => {
                                        note_unmet_value(q, &queues, wait);
                                        at_value = true;
                                        break;
                                    }
                                }
                            }
                        }
                        met => met,
                    },
                    Some(_) => None,
                };
                match held.pop_front().expect("the queue holds the entry just checked") {
                    Held::Wait(fence, value) => {
                        if crate::fence::native_issued(fence.as_this(), value)
                            && crate::fence::value(fence.as_this()) < value
                            && let Some(host) = crate::host::host()
                        {
                            // SAFETY: a live queue, as above.
                            let own = crate::queues::for_kind(unsafe { (*(q as *const Queue)).kind });
                            host.title_wait(own, fence.as_this(), value);
                        }
                    }
                    Held::Value(wait) => {
                        // (`LARP_NATIVE_LABELS`: one not made a card wait is counted by why.)
                        if !labelled && crate::labels::on() {
                            crate::labels::passed(q, &wait);
                        }
                        // The part behind the wait goes behind the write
                        // that meets it, on whichever host queue.
                        if let Some(after) = met
                            && let Some(Held::Run(_, _, behind, _)) = held.iter_mut().find(|h| matches!(h, Held::Run(..)))
                        {
                            raise(behind, after);
                        }
                        // ... and waits for the promise on the card.
                        if let Some(p) = promised {
                            match held.iter_mut().find(|h| matches!(h, Held::Run(..))) {
                                Some(Held::Run(_, _, _, promises)) => promises.push(p),
                                _ => {
                                    crate::promise::with(|reg| reg.cancel(p));
                                }
                            }
                        }
                        // `LARP_PROMISE_STATS`: one forced at a present
                        // without a look before is counted now; the queue's
                        // next wait counts again.
                        if all && met.is_none() {
                            note_unmet_value(q, &queues, &wait);
                        }
                        crate::promise::passed(q);
                        // Passed at a present without being met: what the
                        // queue stood at.
                        if all && met.is_none() {
                            static SEEN: AtomicU64 = AtomicU64::new(0);
                            if SEEN.fetch_add(1, Ordering::Relaxed) < 16 {
                                tracing::warn!(
                                    queue = format_args!("{q:#x}"),
                                    ?wait,
                                    "queues: a wait for a memory value was not met at a present; the queue runs on"
                                );
                            }
                        }
                    }
                    Held::Run(lists, order, after, promises) => {
                        // Diagnostics: the fed heap's check names the
                        // lists a released part (`crate::heapfeed::Released`).
                        #[cfg(feature = "diagnostics")]
                        let _released = crate::heapfeed::Released::part();
                        #[cfg(feature = "diagnostics")]
                        crate::capture::op(q, || {
                            format!(
                                "RUN held submission of {} lists (forced {all})",
                                order.len()
                            )
                        });
                        // Diagnostics: the part behind this one stands at
                        // waits that are met already, so the two could have
                        // been one host submission (one wait for the card,
                        // each range shaders write compared once).
                        #[cfg(feature = "diagnostics")]
                        {
                            let waits = held.iter().take_while(|h| matches!(h, Held::Value(_))).count();
                            if waits > 0
                                && matches!(held.get(waits), Some(Held::Run(..)))
                                && held.iter().take(waits).all(|h| matches!(h, Held::Value(w) if w.met()))
                            {
                                crate::copystat::add(crate::copystat::C::PartsTogether, 1);
                            }
                        }
                        if crate::host::late()
                            && let Some(host) = crate::host::host()
                        {
                            // Not waited for: the host keeps the lists
                            // until they are settled.
                            // SAFETY: a live queue, as above.
                            let kind = unsafe { (*(q as *const Queue)).kind };
                            // (The same call a part sent at once makes: [`put_on_card`].)
                            put_on_card(host, lists, order, crate::queues::for_kind(kind), after, &promises);
                        } else {
                            let _ = after;
                            for p in promises {
                                // (None are made without late submission.)
                                crate::promise::with(|reg| reg.cancel(p));
                            }
                            let ran = {
                                let runs: Vec<&crate::host::HostList> =
                                    order.iter().map(|&i| lists[i].host()).collect();
                                match crate::host::host() {
                                    Some(host) => {
                                        host.execute(&runs);
                                        true
                                    }
                                    None => false,
                                }
                            };
                            // They have run: their host lists are used again.
                            if ran {
                                crate::list::recycle(lists, &order);
                            }
                        }
                        if all {
                            #[cfg(feature = "diagnostics")]
                            crate::copystat::add(crate::copystat::C::Forced, 1);
                            static ONCE: AtomicBool = AtomicBool::new(false);
                            if !ONCE.swap(true, Ordering::Relaxed) {
                                tracing::warn!(
                                    "queues: a queue still held a submission at a present; its fence was not reached"
                                );
                            }
                        }
                    }
                    // Behind what was sent to the card and not waited
                    // for, if anything was.
                    Held::Signal(fence, value) => {
                        if crate::fence::is_native(fence.as_this()) {
                            // SAFETY: a live queue, as above.
                            let own = crate::queues::for_kind(unsafe { (*(q as *const Queue)).kind });
                            signal_native(own, fence.as_this(), value);
                        } else if !crate::host::late_signal(fence.addr(), value) {
                            crate::fence::set(fence.as_this(), value);
                        }
                    }
                    // Dropped: the present has this queue's part behind it.
                    Held::Present(_reached) => {}
                    // On the host queue behind the part released before it (which takes the same locks to get there).
                    Held::Pass(job) => job(),
                }
                moved = true;
            }
            if held.is_empty() {
                let mut waiting = lock(&WAITING);
                waiting.retain(|&w| w != q);
                WAITING_LEN.store(waiting.len(), Ordering::Release);
            }
        }
        if !moved {
            break;
        }
    }
    stands_at_value(at_value);
}

/// `LARP_PROMISE_STATS` (12-19, measurement only): queue `q` stands at
/// `wait`, which memory does not meet when its part is taken. Counts who
/// produces the value ([`crate::host::promise_producer`]; if nothing sent or
/// ahead names it, a part another queue of `queues` holds counts as the
/// producer), and whether that producer is on the part's own host queue.
/// Looks without waiting on a queue that is locked. Changes nothing.
fn note_unmet_value(q: usize, queues: &[usize], wait: &crate::list::ValueWait) {
    use crate::promise::Producer;
    if !crate::promise::stats_on() {
        return;
    }
    let (mut producer, mut on) = crate::host::promise_producer(wait);
    if matches!(producer, Producer::Cpu | Producer::Unknown) {
        for &other in queues.iter().filter(|&&o| o != q) {
            // SAFETY: a live queue, as in [`drain_held`] (`RELEASING` held).
            let other = unsafe { &*(other as *const Queue) };
            if let Ok(held) = other.held.try_lock()
                && held.iter().any(|h| matches!(h, Held::Run(..)))
            {
                producer = Producer::Held;
                on = Some(crate::queues::for_kind(other.kind));
                break;
            }
        }
    }
    // SAFETY: a live queue, as above.
    let own = crate::queues::for_kind(unsafe { (*(q as *const Queue)).kind });
    crate::promise::note_unmet(q, wait.place().0, producer, crate::promise::Relation::of(own, on));
}

/// What each waiting queue holds, for the stall report (`crate::stall`):
/// its kind, what it stands at with the value there now, and what is
/// behind that. A title thread that waits for a fence a queue holds a
/// signal of, before the present that would run the queue on, waits for
/// good (the title's synchronous texture read-back does, in three runs).
/// Looks without waiting: a lock found held is said.
pub(crate) fn held_report() -> Vec<String> {
    let Ok(waiting) = WAITING.try_lock() else {
        return vec!["queues: the list of waiting queues is locked".into()];
    };
    let mut lines = Vec::new();
    for &q in waiting.iter() {
        // SAFETY: a live queue: one is freed and taken off the list with the list locked ([`release`]).
        let queue = unsafe { &*(q as *const Queue) };
        let Ok(held) = queue.held.try_lock() else {
            lines.push(format!("queue {q:#x} kind {}: what it holds is locked", queue.kind));
            continue;
        };
        let stands = match held.front() {
            None => "nothing".to_string(),
            Some(Held::Wait(fence, value)) => {
                format!("a wait for the fence {:#x} to reach {value} (now {})", fence.addr(), crate::fence::value(fence.as_this()))
            }
            Some(Held::Value(wait)) => format!("{wait:?} (in memory now: {:?})", wait.now()),
            Some(Held::Run(_, order, _, _)) => format!("a submission of {} lists", order.len()),
            Some(Held::Signal(fence, value)) => format!("a signal of the fence {:#x} to {value}", fence.addr()),
            Some(Held::Present(mark)) => format!("the present of frame {}", mark.0.frame),
            Some(Held::Pass(_)) => "a PC pass".to_string(),
        };
        let count = |f: fn(&Held) -> bool| held.iter().filter(|h| f(h)).count();
        let signals: Vec<String> = held
            .iter()
            .filter_map(|h| match h {
                Held::Signal(fence, value) => {
                    Some(format!("{:#x} to {value} (now {})", fence.addr(), crate::fence::value(fence.as_this())))
                }
                _ => None,
            })
            .take(4)
            .collect();
        lines.push(format!(
            "queue {q:#x} kind {} stands at {stands}; behind it {} fence waits, {} value waits, {} submissions, {} signals {signals:?}",
            queue.kind,
            count(|h| matches!(h, Held::Wait(..))),
            count(|h| matches!(h, Held::Value(_))),
            count(|h| matches!(h, Held::Run(..))),
            count(|h| matches!(h, Held::Signal(..))),
        ));
    }
    lines
}

/// `LARP_NATIVE_LABELS` (12-20): queue `q`'s wait for a memory value as the
/// host queue's wait for the label's fence, if the address is a label and
/// its signal is out ([`crate::labels::wait`]). Whether it was put.
fn label_wait(q: usize, wait: &crate::list::ValueWait) -> bool {
    let Some(host) = crate::host::host() else { return false };
    // SAFETY: a live queue ([`drain_held`] holds `RELEASING`).
    let own = crate::queues::for_kind(unsafe { (*(q as *const Queue)).kind });
    crate::labels::wait(q, wait, |address, fence, value| host.title_label_wait(own, address, fence, value))
}

/// Whether a queue may pass `wait`: memory holds the value, or, with
/// submissions sent to the card without a wait (`crate::host::late`), it
/// will once those in the air have run. If it may, per host queue the
/// fence value from which the card has run what came before the
/// bottom-of-pipe write that meets it (0: none), which the part behind the
/// wait goes behind.
fn value_met(wait: &crate::list::ValueWait) -> Option<[u64; 2]> {
    if wait.met() {
        return Some([0; 2]);
    }
    if crate::host::late() { crate::host::late_met(wait) } else { None }
}

/// `LARP_PROMISE_VALUE`: a promise the card waits for in place of the wait
/// for `wait`, which memory does not meet and [`value_met`] found no write
/// for, for a part on host queue `consumer`; `None`: the part is held as
/// before. Only where the value's producer is known and cannot be stuck
/// behind the wait ([`crate::promise::gate`]): a flight already sent on the
/// other host queue, or the CPU alone (nothing sent, ahead or held).
fn promise_for(consumer: usize, wait: &crate::list::ValueWait) -> Option<crate::promise::Promise> {
    use crate::promise::{CPU_ONLY, Gate};
    if !crate::promise::value_on() {
        return None;
    }
    // 12-20 (hang dump of run hang102): no promise for "the CPU alone". That
    // reading means only that nothing sent, ahead or held names the address
    // yet; the title can still submit the producer later. In hang102 a compute
    // part (sub 33107) went to the card waiting on such a promise (#0 >= 3).
    // The layer then ordered the next graphics submission behind it (sub 33108,
    // an untold texture: graphics waits compute >= 54), and the title's
    // graphics flight that wrote the value came after that wait (sub 33109,
    // signal #0 = 3). Each queue waited for the other. Held on the CPU, the
    // consumer is submitted after its producer, so ordering by submission is
    // one-way. A promise is made only for a producer already sent to the
    // other host queue, as for parts sent at once (`direct_promise_ok`).
    let _ = CPU_ONLY;
    let producers = match crate::host::promise_producer(wait) {
        (producer, Some(on)) if crate::promise::direct_promise_ok(producer, Some(on), consumer) => 1u8 << on,
        _ => return None,
    };
    if crate::promise::gate(consumer, producers) != Gate::Wait {
        return None;
    }
    crate::host::late_promise(wait, producers)
}

/// `LARP_PROMISE_NOHOLD` (12-20): [`promise_for`] for a part sent at once,
/// which is stricter: only a producer that is a flight already sent to the
/// OTHER host queue ([`crate::promise::direct_promise_ok`]). A value only the
/// CPU stores (nothing sent, ahead or held) is never promised here: held at
/// a queue the part can be let go from by a present, it cannot hang the card;
/// as a promise the card waits for it with nothing that forces it (the
/// 12-19 prom981 hang: parts sent at once, the card wait never ended).
fn direct_promise(consumer: usize, wait: &crate::list::ValueWait) -> Option<crate::promise::Promise> {
    use crate::promise::{Gate, direct_promise_ok};
    if !crate::promise::value_on() {
        return None;
    }
    let (producer, on) = crate::host::promise_producer(wait);
    if !direct_promise_ok(producer, on, consumer) {
        return None;
    }
    let producers = 1u8 << on?;
    if crate::promise::gate(consumer, producers) != Gate::Wait {
        return None;
    }
    crate::host::late_promise(wait, producers)
}

/// `LARP_PROMISE_NOHOLD`: the parts of a submission to queue `this` that can
/// go to the card at once, each with its host queue waiting for the promises
/// of its waits, are sent ([`crate::host::Host::execute_late_promised`]); the
/// rest, from the first part with a wait that is neither met nor promised on,
/// comes back to be held in order. Nothing is sent if the queue holds
/// something (the part must not pass it), so a queue that holds nothing
/// holds nothing after. `use_after`: the first part sent takes what the
/// queue's `after` asks of it ([`take_after`]).
fn send_parts_direct(this: This, parts: crate::list::Parts, use_after: bool) -> crate::list::Parts {
    if !crate::promise::nohold_on() || !crate::host::late() || parts.is_empty() {
        return parts;
    }
    let Some(host) = crate::host::host() else {
        return parts;
    };
    // 12-20: a part sent at once is sent as a held one is, in a pass of
    // [`drain_held`]: with [`RELEASING`] and the queue's own lock held from
    // looking at what the queue holds until its last part is on the card.
    // Without them (as sent before this) another thread's pass (a present,
    // the helper, the watcher) could look at the other queues in the gap
    // between a part going to the card and its flight, with the
    // bottom-of-pipe writes the other queues wait for, joining the line
    // ([`Host::execute_late_group_with`]), and a release could free the
    // queue under it. A pass that finds [`RELEASING`] held leaves
    // [`RECHECK`] set, and the caller's [`release_held`] after this runs it.
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Release);
    let _one = releasing(Releaser::Queue);
    let held = lock(&queue(this).held);
    if !held.is_empty() {
        crate::promise::direct(crate::promise::DIRECT_QUEUE_HOLDS, parts.len());
        return parts;
    }
    let to = crate::queues::for_kind(queue(this).kind);
    let mut parts = parts.into_iter();
    let mut rest = Vec::new();
    let mut first = true;
    while let Some((waits, taken, order)) = parts.next() {
        let looked = take_part(
            &waits,
            value_met,
            |wait| direct_promise(to, wait),
        );
        let mut sent = match looked {
            Ok(sent) => sent,
            Err(promises) => {
                for p in promises {
                    crate::promise::with(|reg| reg.cancel(p));
                }
                // This part and all behind it are held, in order.
                let (waits_len, behind) = (1, parts.len());
                crate::promise::direct(crate::promise::DIRECT_UNMET, waits_len + behind);
                rest.push((waits, taken, order));
                rest.extend(parts.by_ref());
                break;
            }
        };
        crate::promise::direct(
            if sent.promises.is_empty() { crate::promise::DIRECT_MET } else { crate::promise::DIRECT_PROMISED },
            1,
        );
        if first && use_after {
            raise(&mut sent.after, take_after(this));
        }
        first = false;
        // Diagnostics: named as a released part is (the fed heap's check and
        // the frame's `ops` file see a part sent at once as they see one a
        // queue held).
        #[cfg(feature = "diagnostics")]
        let _released = crate::heapfeed::Released::part();
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || format!("RUN part of {} lists sent at once", order.len()));
        put_on_card(host, taken, order, to, sent.after, &sent.promises);
        crate::promise::part(true);
    }
    drop(held);
    rest
}

/// Raises `into` to at least `by`, per host queue: what a part goes behind
/// on the card, from each wait that a bottom-of-pipe write meets
/// ([`value_met`]). A held part gets it as its waits are passed
/// ([`drain_held`]), one sent at once from [`take_part`].
fn raise(into: &mut [u64; 2], by: [u64; 2]) {
    for (a, b) in into.iter_mut().zip(by) {
        *a = (*a).max(b);
    }
}

/// What looking at a part's waits gives when it is taken ([`take_part`]).
#[derive(Debug, PartialEq, Eq)]
struct Sent {
    /// Per host queue, the fence value the part goes behind ([`raise`]d by
    /// each met wait).
    after: [u64; 2],
    /// The promises of the waits memory did not meet.
    promises: Vec<crate::promise::Promise>,
}

/// A part's waits looked at one after the other, as [`drain_held`] passes
/// them: `met` says whether one is met (and what it goes behind),
/// `promise` whether one that is not can be a promise the card waits for.
/// `Err`: one is neither; the promises made for the waits before it, to be
/// given back.
fn take_part<W>(
    waits: &[W],
    mut met: impl FnMut(&W) -> Option<[u64; 2]>,
    mut promise: impl FnMut(&W) -> Option<crate::promise::Promise>,
) -> Result<Sent, Vec<crate::promise::Promise>> {
    let mut sent = Sent { after: [0; 2], promises: Vec::new() };
    for wait in waits {
        if let Some(behind) = met(wait) {
            raise(&mut sent.after, behind);
        } else if let Some(p) = promise(wait) {
            sent.promises.push(p);
        } else {
            return Err(sent.promises);
        }
    }
    Ok(sent)
}

/// Where a part goes to the card, not waited for: a host that takes
/// submissions with [`crate::host::late`] (or a recorder, in the tests).
trait PartSink<L> {
    fn put(&self, lists: Vec<L>, order: Vec<usize>, queue: usize, after: [u64; 2], promises: &[crate::promise::Promise]);
}

impl PartSink<crate::list::Detached> for crate::host::Host {
    fn put(
        &self,
        lists: Vec<crate::list::Detached>,
        order: Vec<usize>,
        queue: usize,
        after: [u64; 2],
        promises: &[crate::promise::Promise],
    ) {
        if promises.is_empty() {
            self.execute_late(lists, order, queue, after);
        } else {
            self.execute_late_promised(lists, order, queue, after, promises);
        }
    }
}

/// The one place a part (held and released, or sent at once) is given to the
/// card, so that both do the same.
fn put_on_card<L>(
    sink: &impl PartSink<L>,
    lists: Vec<L>,
    order: Vec<usize>,
    queue: usize,
    after: [u64; 2],
    promises: &[crate::promise::Promise],
) {
    sink.put(lists, order, queue, after, promises);
}

fn queue<'a>(this: This) -> &'a Queue {
    // SAFETY: called from queue methods only.
    unsafe { &*this.cast::<Queue>() }
}

/// Read-only, for `pc_interop` (`docs/PC_SUBMISSION.md`): if `this` is one of
/// our queues, its kind (the D3D12 list type of its description: 0 direct, 2
/// compute, 3 copy), its flags, and how many things it holds back for a fence
/// (`None` if the lock is busy: it is never waited for).
///
/// # Safety
/// `this` is null or readable for 8 bytes (the table pointer).
pub(crate) unsafe fn peek_kind(this: This) -> Option<(u32, u32, Option<usize>)> {
    if this.is_null() {
        return None;
    }
    // SAFETY: by the caller.
    let table = unsafe { (*this).table() };
    if table != FUNCTIONS.0.as_ptr() && table != NEWER_FUNCTIONS.0.as_ptr() {
        return None;
    }
    let q = queue(this);
    Some((q.kind, q.desc.flags, q.held.try_lock().ok().map(|h| h.len())))
}

pub(crate) extern "system" fn create(
    _: This,
    desc: *const QueueDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "queues: command queue made");
    let queue = Box::new(Queue {
        object: if crate::device::newer() {
            Object::new(&NEWER_FUNCTIONS)
        } else {
            Object::new(&FUNCTIONS)
        },
        kind: desc.kind,
        desc,
        held: Default::default(),
        after: [AtomicU64::new(0), AtomicU64::new(0)],
    });
    object::hand_out(QUEUE, queue, iid, &QUEUE_IIDS, out)
}

/// The console's queue description: an engine or pipe and a queue on it
/// in place of PC's priority and node mask.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct QueueDescX {
    kind: u32,
    flags: u32,
    engine_or_pipe: u32,
    queue: u32,
}

/// Device method `CreateCommandQueueX`. The host picks engines itself, so
/// the queue is created as on PC.
pub(crate) extern "system" fn create_x(
    this: This,
    desc: *const QueueDescX,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&x) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(desc = ?x, "queues: console command queue made");
    let desc = QueueDesc {
        kind: x.kind,
        priority: 0,
        flags: x.flags,
        nodes: 1,
    };
    create(this, &desc, iid, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        QUEUE,
        iid,
        object::is(iid, &QUEUE_IIDS).then_some(this),
        out,
    )
}
/// The title's release of a queue reference. The last one frees the queue,
/// which may still be in [`WAITING`]; whoever reads a queue through that
/// list holds [`RELEASING`] (a pass of [`release_held`], from its copy of
/// the list to its end) or the list's own lock (the memory value watcher,
/// the stall report). So the last release takes both, in a pass's order,
/// takes the queue off the list and frees it before either is let go: no
/// one finds it there freed. A release that leaves a reference takes
/// neither.
extern "system" fn release(this: This) -> u32 {
    let left = object::release_boxed_held::<Queue, _>(this, || {
        crate::submitahead::drain(crate::submitahead::Drain::Release);
        let one = releasing(Releaser::Queue);
        let mut waiting = lock(&WAITING);
        waiting.retain(|&q| q != this as usize);
        WAITING_LEN.store(waiting.len(), Ordering::Release);
        (one, waiting)
    });
    // `LARP_OPT_RELEASE_HELD`: a holder of `RELEASING` too, so it reads the
    // flag a pass that left it set ([`RECHECK`]).
    if crate::renderopt::release_held() && RECHECK.load(Ordering::SeqCst) {
        release_held(false, Releaser::Queue);
    }
    left
}

/// Runs the lists' host lists and waits for them (decision 0007). A queue
/// that waits for a fence keeps them until the fence is reached.
extern "system" fn execute(this: This, count: u32, lists: *const This) {
    if lists.is_null() {
        return;
    }
    let _timed = crate::framewaits::call(crate::framewaits::Call::Execute);
    if let Some(host) = crate::host::host() {
        // SAFETY: the title passes `count` lists.
        let lists = unsafe { std::slice::from_raw_parts(lists, count as usize) };
        let raw = lists;
        // Lists whose calls are written down: the lists of ours made from them.
        let made;
        let lists = if crate::list::thin_on() {
            made = crate::list::thin_submitted(lists);
            &made[..]
        } else {
            lists
        };
        // `LARP_PC_INSTREAM`: the PC passes whose dispatch is in one of these lists, with where they go
        // between the lists (`crate::instream`); the engine's moment, on the title's thread.
        let cuts = if this.is_null() { Vec::new() } else { crate::instream::find(raw, lists, queue(this).kind) };
        larp_tracy::title_thread_name("title: submits");
        let _zones = crate::submitzones::enter(crate::submitzones::Place::Queue);
        #[cfg(feature = "diagnostics")]
        crate::passes::submitted(
            this as usize,
            if this.is_null() { u32::MAX } else { queue(this).kind },
            lists.iter().flat_map(|&l| crate::list::host_parts(l)),
        );
        if !this.is_null() {
            submit_cut(this, lists, cuts);
            return;
        }
        crate::submitahead::drain(crate::submitahead::Drain::Other);
        let kept = hold(this, || {
            let (taken, order) = crate::list::detach(lists);
            Held::Run(taken, order, [0; 2], Vec::new())
        });
        // Diagnostics: the order submissions are made in, next to the
        // commands of the frame's `ops` file (which are in recording order).
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || {
            let kind = (!this.is_null()).then(|| queue(this).kind);
            // The lists as the frame's other lines name them (their host sides).
            let named: Vec<String> = lists
                .iter()
                .map(|&l| match crate::list::host_list(l) {
                    Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                    None => format!("title {l:?}"),
                })
                .collect();
            format!("SUBMIT queue kind {kind:?} held {kept} lists {named:?}")
        });
        if kept {
            return;
        }
        let host_lists: Vec<_> = lists
            .iter()
            .flat_map(|&l| crate::list::host_lists_of(l))
            .collect();
        host.execute(&host_lists);
        crate::list::tables_done(lists);
        // What the lists wrote at the bottom of the pipe may be a fence
        // another queue waits for.
        release_held(false, Releaser::Queue);
        return;
    }
    let _ = this;
    static ONCE: AtomicBool = AtomicBool::new(false);
    if !ONCE.swap(true, Ordering::Relaxed) {
        tracing::warn!(count, "queues: command lists submitted with no host device to run them");
    }
}

/// A present's plane as the title fills it (`frame_submit_thread_main`,
/// 72 bytes each): frame token, the plane's resources, then the part of
/// each that is shown and where on the screen (the title gives the whole
/// of one resource over the whole screen, `crate::planes`) and its colour
/// space.
#[repr(C)]
pub(crate) struct Plane {
    token: u64,
    count: u32,
    resources: *const This,
    _source: *const u8,
    _placement: *const u8,
    colour_space: u32,
    _rest: [u32; 7],
}
const _: () = assert!(std::mem::size_of::<Plane>() == 72);
/// Submission tagged with the frame it belongs to `(count, lists, frame
/// token, flags)`; frames are paced elsewhere, so it runs as a plain one.
extern "system" fn execute_x(this: This, count: u32, lists: *const This, _token: u64, _flags: u32) {
    execute(this, count, lists);
}
/// Signal with sync settings for the top and bottom of the pipe; our
/// submissions are complete when they return, so it signals at once.
extern "system" fn signal2_x(
    this: This,
    fence: This,
    value: u64,
    _bottom: *const u8,
    _top: *const u8,
) -> HRESULT {
    signal(this, fence, value)
}
/// Markers and events only matter to profilers.
extern "system" fn marker(_: This) {}
extern "system" fn signal(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Signal);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Signal);
    crate::framewaits::signalled(fence as usize, value);
    if !this.is_null() && crate::submitahead::busy() {
        let (queue, fence) = (this as usize, crate::fence::FenceRef::retain(fence));
        crate::submitahead::push_signal(move || {
            let _ = signal_now(queue as This, fence.as_this(), value);
        });
        return S_OK;
    }
    signal_now(this, fence, value)
}

/// `LARP_NATIVE_FENCE`: the title queue's signal of a real fence, as a
/// signal of host queue `to` behind everything sent to it so far. The title
/// is told once the flights before it have landed ([`crate::fence::set`]),
/// at once if there are none.
fn signal_native(to: usize, fence: This, value: u64) {
    if let Some(host) = crate::host::host() {
        host.title_signal(to, fence, value);
    }
    if !crate::host::late_signal(fence as usize, value) {
        crate::fence::set(fence, value);
    }
}

fn signal_now(this: This, fence: This, value: u64) -> HRESULT {
    if crate::fence::is_native(fence) {
        // A queue that waits (for a memory value) signals after what it holds.
        if hold(this, || Held::Signal(crate::fence::FenceRef::retain(fence), value)) {
            return S_OK;
        }
        let to = if this.is_null() { crate::queues::GRAPHICS } else { crate::queues::for_kind(queue(this).kind) };
        signal_native(to, fence, value);
        return S_OK;
    }
    // A queue that waits signals after what it holds.
    if hold(this, || Held::Signal(crate::fence::FenceRef::retain(fence), value)) {
        return S_OK;
    }
    // Behind the submissions sent to the card and not waited for: the
    // fence is set when they are settled.
    if crate::host::late_signal(fence as usize, value) {
        return S_OK;
    }
    let _ = this;
    crate::fence::signal(fence, value)
}
/// From here on the queue runs nothing it is given until `fence` reaches
/// `value`: how the console orders work between queues (the title's
/// compute queue waits for the depth the graphics queue draws). Our
/// submissions run when they are made, so a wait for a value already
/// reached is nothing; otherwise what the queue is given next is held
/// ([`Held`]) until a signal or a list's bottom-of-pipe write gets the
/// fence there.
extern "system" fn wait(this: This, fence: This, value: u64) -> HRESULT {
    if fence.is_null() {
        return E_INVALIDARG;
    }
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Wait);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Wait);
    if !this.is_null() && crate::submitahead::busy() {
        let (queue, fence) = (this as usize, crate::fence::FenceRef::retain(fence));
        crate::submitahead::push_call(move || wait_now(queue as This, fence.as_this(), value));
        return S_OK;
    }
    wait_now(this, fence, value);
    S_OK
}

/// `LARP_NATIVE_FENCE`: the title queue's wait for a real fence, as a wait
/// of host queue `to` (what is sent to it after runs once the fence has
/// reached `value`); nothing is held on the CPU. Behind what the queue holds
/// for memory values it is held in its place, and put on the host queue when
/// the queue gets to it ([`drain_held`]).
fn wait_native(this: This, fence: This, value: u64) {
    let to = crate::queues::for_kind(queue(this).kind);
    {
        let mut held = lock(&queue(this).held);
        // (12-20) A card wait only for a signal already out; otherwise the
        // queue holds the wait on the fence's word, as before.
        if held.is_empty() && crate::host::host().is_some_and(|host| host.title_wait(to, fence, value)) {
            return;
        }
        if held.is_empty() && crate::fence::value(fence) >= value {
            return;
        }
        held.push_back(Held::Wait(crate::fence::FenceRef::retain(fence), value));
    }
    // The queue was given something to hold already, and may be free to go.
    release_held(false, Releaser::Queue);
}

fn wait_now(this: This, fence: This, value: u64) {
    if !this.is_null() && crate::fence::is_native(fence) {
        wait_native(this, fence, value);
        return;
    }
    if !this.is_null() {
        let now = crate::fence::value(fence);
        // Whether the title uses this at all (the first calls).
        {
            static CALLS: AtomicU64 = AtomicU64::new(0);
            if CALLS.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::debug!(kind = queue(this).kind, now, value, "queues: a queue is told to wait for a fence");
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::capture::op(this as usize, || format!("WAIT queue kind {} for fence {fence:?} value {value} (now {now})", queue(this).kind));
        let behind = {
            let mut held = lock(&queue(this).held);
            let mut behind = !held.is_empty() || now < value;
            // `LARP_FENCE_ON_CARD`: a queue that holds nothing, told to wait
            // for a value whose signal stands behind flights in the air:
            // its next submission goes behind those flights on the card
            // instead (this runs on the submit-ahead thread, in the title's
            // order of its calls, so "next" is the title's next).
            if behind
                && held.is_empty()
                && crate::host::fence_on_card()
                && let Some(after) = crate::host::late_fence_after(fence as usize, value)
            {
                let q = queue(this);
                q.after[0].fetch_max(after[0], Ordering::AcqRel);
                q.after[1].fetch_max(after[1], Ordering::AcqRel);
                PRESENT_AFTER.fetch_max(after[crate::queues::COMPUTE], Ordering::AcqRel);
                behind = false;
            }
            if behind {
                held.push_back(Held::Wait(crate::fence::FenceRef::retain(fence), value));
            }
            behind
        };
        if behind {
            static SEEN: AtomicU64 = AtomicU64::new(0);
            if SEEN.fetch_add(1, Ordering::Relaxed) < 8 {
                tracing::debug!(
                    kind = queue(this).kind,
                    now,
                    value,
                    "queues: a queue waits for a fence not reached yet"
                );
            }
        }
        if behind {
            mark_waiting(this);
            // The fence may have got there meanwhile.
            release_held(false, Releaser::Queue);
        }
    }
    let _ = (this, value);
}
/// Ticks per second of GPU timestamps (see [`Written::GpuTimestamp`]).
extern "system" fn timestamp_frequency(_: This, out: *mut u64) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null.
    unsafe { out.write(TIMESTAMP_FREQUENCY) };
    S_OK
}
const TIMESTAMP_FREQUENCY: u64 = 100_000_000;

/// What a list's bottom-of-pipe write stores when the list has run.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Written {
    Value(u64),
    /// The GPU clock: [`TIMESTAMP_FREQUENCY`] ticks per second since the
    /// process started (our GPU work is done on the CPU's timeline).
    GpuTimestamp,
    /// The CPU's performance counter.
    SystemTimestamp,
    /// The qword at this address of a mapped host buffer the list keeps,
    /// as the list's work left it (a host structure's compacted size).
    Mapped(usize),
    /// The answer of a title query at this address (`crate::query`), as
    /// the lists that counted it left it.
    Answer(usize),
    /// Into the layer's own memory, not the title's (`crate::query`'s
    /// answers): this value.
    Own(u64),
    /// Into the layer's own memory: the qword there plus the one at this
    /// address of a mapped host buffer the list keeps (a host query's
    /// count).
    Add(usize),
}

impl Written {
    /// Stores the low `bytes` (4 or 8) of the value at `at`.
    pub(crate) fn write(self, at: *mut u8, bytes: usize) {
        // The layer's own words: an aligned qword held while the list that
        // writes it is.
        let own = || {
            // SAFETY: as above.
            unsafe { &*at.cast::<std::sync::atomic::AtomicU64>() }
        };
        match self {
            Written::Own(v) => {
                own().store(v, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            Written::Add(from) => {
                // SAFETY: a qword of a mapping the list keeps.
                let n = unsafe { std::ptr::read_volatile(from as *const u64) };
                own().fetch_add(n, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            _ => {}
        }
        let value = match self {
            Written::Value(v) => v,
            Written::GpuTimestamp => {
                static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
                let elapsed = START.get_or_init(std::time::Instant::now).elapsed();
                (elapsed.as_nanos() / (1_000_000_000 / u128::from(TIMESTAMP_FREQUENCY))) as u64
            }
            Written::SystemTimestamp => system_timestamp(),
            // SAFETY: a mapped buffer the list keeps until its reset.
            Written::Mapped(from) => unsafe { std::ptr::read_volatile(from as *const u64) },
            Written::Answer(from) => crate::query::landed(from),
            Written::Own(_) | Written::Add(_) => return,
        };
        // SAFETY: the title names writable GPU memory (unified with ours).
        unsafe {
            if bytes == 4 {
                at.cast::<u32>().write_unaligned(value as u32);
            } else {
                at.cast::<u64>().write_unaligned(value);
            }
        }
        // Into a live piece's system copy: the piece does not see it
        // (counted).
        #[cfg(feature = "diagnostics")]
        crate::pieces::ours(at as usize, bytes, crate::pieces::Ours::BottomOfPipe);
        // Into the heap fed in the card's memory: likewise.
        crate::heapfeed::layer_wrote(at as usize, bytes);
    }
}

fn system_timestamp() -> u64 {
    let mut count = 0;
    // SAFETY: a valid out pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut count) };
    count as u64
}

/// Frames presented so far.
static FRAMES: AtomicU64 = AtomicU64::new(0);

/// What runs after each present, on the presenting thread, once the host's
/// Present has returned (`larp-hle` gameinput: the time from a change of
/// pad state to the presents after it).
static ON_PRESENT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Sets what runs after each present.
pub fn on_present(hook: fn()) {
    let _ = ON_PRESENT.set(hook);
}

/// Frames presented so far ([`FRAMES`]).
pub(crate) fn presented() -> u64 {
    FRAMES.load(Ordering::Relaxed)
}

/// Somebody else than [`present`] is about to show a frame: its number.
pub(crate) fn next_frame() -> u64 {
    let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    crate::capture::frame_drew(frame, crate::draw::drawn());
    frame
}

/// Somebody else than [`present`] has shown it.
pub(crate) fn frame_shown() {
    if let Some(hook) = ON_PRESENT.get() {
        hook();
    }
    larp_tracy::frame_mark();
}

/// Shows the planes' first resources in our window, the later planes laid
/// over the first (`crate::planes`).
///
/// shortcut: every plane whole over the whole window, whatever part and
/// placement its parameters give; the sources expected in the common
/// state.
extern "system" fn present(
    _: This,
    planes: u32,
    plane_parameters: *const Plane,
    _parameters: *const u8,
) -> HRESULT {
    larp_tracy::title_thread_name("title: presents");
    let _zones = crate::submitzones::enter(crate::submitzones::Place::Present);
    let _timed = crate::framewaits::call(crate::framewaits::Call::Present);
    // `LARP_PRESENT_AHEAD`: no drain; the present is one more call queued
    // behind the frame's submissions ([`present_ahead`]).
    //
    // `LARP_NATIVE_PRESENT` (12-20): the present is made at the call, on the
    // title's thread, as the swap chain's Present: neither queued behind the
    // frame's submissions nor held behind the queues. What the title's lists
    // still hold is released before it as ever (they must be on the card's
    // queue for its Present to come after them).
    let native = crate::native_present::on();
    let ahead = !native && present_ahead();
    if !ahead {
        crate::submitahead::drain(crate::submitahead::Drain::Present);
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::present_begins();
    #[cfg(feature = "diagnostics")]
    crate::passrec::present_begins();
    let behind = !native && present_behind();
    if !ahead {
        present_release(behind);
    }
    let frame = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    if frame.is_power_of_two() {
        let (draws, dispatches) = crate::list::take_counts();
        let (drawn, dispatched) = {
            static DRAWN: AtomicU64 = AtomicU64::new(0);
            static DISPATCHED: AtomicU64 = AtomicU64::new(0);
            let since = |last: &AtomicU64, now: u64| now - last.swap(now, Ordering::Relaxed);
            (
                since(&DRAWN, crate::draw::drawn()),
                since(&DISPATCHED, crate::draw::dispatched()),
            )
        };
        tracing::debug!(
            frame,
            draws,
            drawn,
            dispatches,
            dispatched,
            "present: draws and dispatches since the last line, and those run on the host"
        );
        if frame >= 256 {
            let (hits, misses) = crate::shader_cache::counts();
            tracing::debug!(hits, misses, "shaders: from the cache and translated so far");
        }
    }
    crate::capture::frame_drew(frame, crate::draw::drawn());
    #[cfg(feature = "diagnostics")]
    if crate::capture::listed(frame) {
        crate::capture::dump_targets(frame);
    }
    let picture = picture_of(planes, plane_parameters, frame);
    if ahead {
        // Counted as on the card from here (the real flip), until made or
        // held behind the queues ([`present_show`]).
        QUEUED_PRESENTS.fetch_add(1, Ordering::AcqRel);
        crate::submitahead::push_present(move || {
            present_release(true);
            present_show(picture, frame, true);
            QUEUED_PRESENTS.fetch_sub(1, Ordering::AcqRel);
            crate::host::presents_changed();
        });
    } else {
        present_show(picture, frame, behind);
    }
    // Diagnostics: the pass recorder's frame, triggers and saves.
    #[cfg(feature = "diagnostics")]
    crate::passrec::presented(frame);
    if let Some(hook) = ON_PRESENT.get() {
        hook();
    }
    // The profiler's frame: from present to present.
    larp_tracy::frame_mark();
    S_OK
}

/// What a present shows: the base plane's host texture, the planes laid
/// over it, and the base plane's title resource (for diagnostics).
type Picture = (std::sync::Arc<crate::resource::HostTexture>, Vec<std::sync::Arc<crate::resource::HostTexture>>, usize);

/// The planes' host textures, taken on the title's thread (their title
/// objects are read here, not later).
fn picture_of(planes: u32, plane_parameters: *const Plane, frame: u64) -> Option<Picture> {
    if planes == 0 || plane_parameters.is_null() {
        return None;
    }
    // SAFETY: the title passes `planes` plane descriptions.
    let all = unsafe { std::slice::from_raw_parts(plane_parameters, planes as usize) };
    // Under HDR10 with two planes (Series S), `frame_end` passes the sRGB HUD
    // plane first and the HDR10 scene plane (DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 = 12)
    // second. The HDR10 scene is the base and the HUD blends over it.
    const HDR10_COLOUR_SPACE: u32 = 12;
    let base = all
        .iter()
        .position(|p| p.colour_space == HDR10_COLOUR_SPACE && p.count > 0 && !p.resources.is_null())
        .unwrap_or(0);
    let plane = all.get(base)?;
    if plane.count == 0 || plane.resources.is_null() {
        return None;
    }
    // SAFETY: the plane lists `count` resources.
    let resource = unsafe { *plane.resources };
    let (texture, _) = crate::resource::host_side(resource)?;
    #[cfg(feature = "diagnostics")]
    if crate::capture::listed(frame) {
        tracing::debug!(frame, resource = ?resource, layouts = ?texture.layouts(), "present: a captured frame's picture");
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = frame;
    // The remaining planes, laid over the base plane in order.
    let over: Vec<_> = all
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != base)
        // SAFETY: each plane lists `count` resources.
        .filter_map(|(_, plane)| unsafe {
            (plane.count > 0 && !plane.resources.is_null())
                .then(|| crate::resource::host_copy(*plane.resources))
                .flatten()
        })
        .collect();
    Some((texture, over, resource as usize))
}

/// `LARP_PRESENT_AHEAD=1` (12-19): the title's present does not wait for
/// the submit-ahead line to run dry (`crate::submitahead::drain`, 3.96 ms a
/// frame once the held present took the flip's wait away): it is one more
/// call in that line, behind the frame's submissions, as the console's
/// present is a command behind the frame's work. The title takes the
/// planes' host textures and goes on; the real flip counts the queued
/// present as on the card, so the title is at most a frame ahead, as
/// before. Needs [`present_behind`] and submit ahead; not with frame
/// generation, which presents on the title's present thread.
pub(crate) fn present_ahead() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PRESENT_AHEAD").is_ok_and(|v| v.trim() == "1")
            && present_behind()
            && crate::submitahead::on();
        if on {
            tracing::info!("presents: queued behind the frame's submissions, the title does not wait for them (LARP_PRESENT_AHEAD=1)");
        }
        on
    })
}

/// Presents queued on the submit-ahead line, not yet made or held
/// ([`present_ahead`]).
static QUEUED_PRESENTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Shows `picture` now, or holds it behind what the queues hold.
fn present_show(picture: Option<Picture>, frame: u64, behind: bool) {
    let Some((texture, over, resource)) = picture else {
        return;
    };
    if behind && queues_holding() > 0 {
        hold_present(texture, over, frame, resource);
    } else if let Some(host) = crate::host::host() {
        make_present(host, &texture, &over, frame, resource);
    }
}

/// What a present does with what the queues hold, before it shows its
/// picture (on the title's thread, or queued with [`present_ahead`]).
fn present_release(behind: bool) {
    // The present is sent ahead too: what waits for a value a flight will
    // write runs behind that flight, and nothing is settled here; what a
    // queue holds runs in its own order before anything is forced.
    if crate::host::late() {
        release_held(false, Releaser::Present);
    }
    // `LARP_FENCE_ON_CARD`: a wait put on the card that no submission has
    // carried yet still goes before the present, on the present's queue.
    let pending = PRESENT_AFTER.swap(0, Ordering::AcqRel);
    if pending != 0
        && let Some(host) = crate::host::host()
    {
        host.order_for_present(pending);
    }
    // shortcut: what a queue still holds at a present runs now, whatever
    // its fence or memory value: a wait is not kept across frames.
    //
    // On the console the queue that stands at a wait stays there, and the
    // present, posted behind it on the same queue, waits with it. The one
    // wait the title leaves to time is its CPU gate:
    // the frame's
    // graphics lists wait on the GPU for the gate word, which a write-back
    // job stores, and nothing on the title's CPU waits for that job before
    // the present of the same frame is posted. So only time orders the
    // gate's store before the present; on the console the present simply
    // runs once the queue has passed the gate. Serving that faithfully
    // means a present held in the queue behind the wait and made by another
    // thread once the queue reaches it. The layer instead runs, at the
    // present, everything a queue still holds, the wait passed unmet. A
    // run's log shows when it happens: "a wait for a memory value was not
    // met at a present" (each wait passed so, the first 16) and "a queue
    // still held a submission at a present" (once).
    //
    // `LARP_PRESENT_BEHIND`: the faithful way above. The present waits
    // behind what the queues hold ([`hold_present`]) and nothing is forced;
    // only a present still held from an earlier frame (a gate that did not
    // open by the next present, past the real flip's wait) is forced out,
    // with what holds it, as before.
    if !behind || HELD_PRESENTS.load(Ordering::Acquire) > 0 {
        release_held(true, Releaser::Present);
    }
}
/// Diagnostics: logs a presented frame that is black after one that was
/// not, with what was presented and how many draws ran since.
#[cfg(feature = "diagnostics")]
fn blinks(frame: u64, resource: This, shown: Option<bool>) {
    static LAST: std::sync::Mutex<(bool, u64, u64)> = std::sync::Mutex::new((false, 0, 0));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let drawn = crate::draw::drawn();
    let black = shown.unwrap_or(false);
    let draws = crate::draw::take_frame();
    if black && !last.0 {
        last.2 += 1;
        tracing::debug!(
            frame,
            resource = ?resource,
            draws = drawn - last.1,
            copied = shown.is_some(),
            black_frames = last.2,
            levels = ?crate::capture::recent_levels(),
            "present: a black frame after a frame that was not"
        );
        for d in draws {
            tracing::trace!("present: black frame {frame}, draw: {d}");
        }
        AFTER.store(frame + 6, Ordering::Relaxed);
    }
    // Six frames on: the levels around it (a fade or a single drop).
    static AFTER: AtomicU64 = AtomicU64::new(0);
    if AFTER.load(Ordering::Relaxed) == frame {
        tracing::debug!(frame, levels = ?crate::capture::recent_levels(), "present: levels six frames after the black frame");
    }
    *last = (black, drawn, last.2);
}

extern "system" fn desc(this: This, out: *mut QueueDesc) {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a description.
        unsafe { out.write(queue(this).desc) };
    }
}

/// The queue methods by their slot in older titles' queues (the 2020-era
/// layout): IUnknown 3, object 4, device child 1, queue 26 (12 as on PC,
/// then console ones).
const METHODS: [(usize, *const ()); 14] = [
    (0, query as *const ()),
    (2, release as *const ()),
    (7, object::parent_device as *const ()), // 0x38
    (10, execute as *const ()),              // 0x50
    (11, marker as *const ()),               // 0x58 set marker
    (12, marker as *const ()),               // 0x60 begin event
    (13, marker as *const ()),               // 0x68 end event
    (14, signal as *const ()),               // 0x70
    (15, wait as *const ()),                 // 0x78
    (16, timestamp_frequency as *const ()),  // 0x80
    (26, desc as *const ()),                 // 0xd0
    // 29 (0xe8) `CopyPageMappingsBatchX`: the title's streaming pager calls
    // it, and it does not run (`crate::pager`); a call is said by the
    // slot's report.
    (30, present as *const ()),              // 0xf0
    (33, execute_x as *const ()),            // 0x108
    (32, signal2_x as *const ()),            // 0x100
];

/// Newer titles' queues have two more methods before Signal, which moved
/// from 0x70 to 0x80: every slot from 0x70 on is two later (taken here as
/// starting exactly at 0x70, the methods before it kept in place).
/// Inferred from the title's calls: Signal 0x80 `(fence,
/// value)`, timestamp frequency 0x90 (title+0x24841a6), suspend and resume
/// 0xb8/0xc0, PresentX 0x100, the frame-token submission 0x118 `(count,
/// lists, token, flags)` (title+0x24821dd).
const fn newer_slot(slot: usize) -> usize {
    if slot >= 14 { slot + 2 } else { slot }
}

/// The table has the newer queues' length, 38 methods (to 0x128): a call of
/// one we do not have is answered and said, not a jump past the table.
const fn queue_table(newer: bool) -> [*const (); 38] {
    let mut f = object::d3d12_object(object::missing_table::<QUEUE, 38>());
    let mut i = 0;
    while i < METHODS.len() {
        let (slot, method) = METHODS[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    f
}

static FUNCTIONS: Table<38> = Table(queue_table(false));
static NEWER_FUNCTIONS: Table<38> = Table(queue_table(true));

#[cfg(test)]
mod tests {
    use super::*;

    /// What was given to the card: lists, order, host queue, after, promises.
    type Put = (Vec<u32>, Vec<usize>, usize, [u64; 2], Vec<crate::promise::Promise>);

    /// A card that writes down what it is given.
    #[derive(Default)]
    struct Record(std::cell::RefCell<Vec<Put>>);

    impl PartSink<u32> for Record {
        fn put(&self, lists: Vec<u32>, order: Vec<usize>, queue: usize, after: [u64; 2], promises: &[crate::promise::Promise]) {
            self.0.borrow_mut().push((lists, order, queue, after, promises.to_vec()));
        }
    }

    /// A part as a queue holds it ([`drain_held`]): its waits passed one by
    /// one, each raising what the `Held::Run` behind goes behind, then the
    /// run put on the card.
    fn held_way(card: &Record, waits: &[Option<[u64; 2]>], promised: &[crate::promise::Promise]) {
        let mut behind = [0u64; 2];
        let mut promises = Vec::new();
        for (i, wait) in waits.iter().enumerate() {
            match wait {
                Some(after) => raise(&mut behind, *after),
                None => promises.push(promised[i]),
            }
        }
        put_on_card(card, vec![7, 8], vec![0, 1], 1, behind, &promises);
    }

    /// The same part sent at once ([`send_parts_direct`]).
    fn direct_way(card: &Record, waits: &[Option<[u64; 2]>], promised: &[crate::promise::Promise]) {
        let sent = take_part(
            &(0..waits.len()).collect::<Vec<_>>(),
            |&i| waits[i],
            |&i| Some(promised[i]),
        )
        .expect("every wait is met or promised");
        put_on_card(card, vec![7, 8], vec![0, 1], 1, sent.after, &sent.promises);
    }

    /// A part whose waits are met (by memory, or by a write of a flight on
    /// either host queue) is given to the card with the same lists, order,
    /// queue, `after` and promises whether its queue held it or it was sent
    /// at once; with promises too.
    #[test]
    fn a_part_sent_at_once_does_what_a_held_part_does() {
        let promise = |value| crate::promise::Promise { fence: 0, value };
        let cases: [(Vec<Option<[u64; 2]>>, Vec<crate::promise::Promise>); 4] = [
            (vec![], vec![]),
            (vec![Some([0, 0])], vec![promise(1)]),
            (vec![Some([0, 0]), Some([3, 0]), Some([0, 7]), Some([2, 5])], vec![promise(1); 4]),
            (vec![Some([4, 0]), None, Some([0, 9])], vec![promise(1), promise(2), promise(3)]),
        ];
        for (waits, promised) in &cases {
            let (held, direct) = (Record::default(), Record::default());
            held_way(&held, waits, promised);
            direct_way(&direct, waits, promised);
            assert_eq!(*held.0.borrow(), *direct.0.borrow(), "waits {waits:?}");
        }
        // What a flight's write met is the highest per host queue.
        let card = Record::default();
        direct_way(&card, &[Some([0, 0]), Some([3, 0]), Some([0, 7]), Some([2, 5])], &[promise(1); 4]);
        assert_eq!(card.0.borrow()[0].3, [3, 7]);
        assert!(card.0.borrow()[0].4.is_empty());
        // A promised wait is kept, in order.
        let card = Record::default();
        direct_way(&card, &[Some([4, 0]), None, Some([0, 9])], &[promise(1), promise(2), promise(3)]);
        assert_eq!(card.0.borrow()[0].3, [4, 9]);
        assert_eq!(card.0.borrow()[0].4, vec![promise(2)]);
    }

    /// A wait neither met nor promised stops the part, and the promises made
    /// for the waits before it come back to be given up.
    #[test]
    fn a_part_with_an_unmet_wait_is_not_sent_and_gives_its_promises_back() {
        let promise = |value| crate::promise::Promise { fence: 0, value };
        let looked = take_part(
            &[0usize, 1, 2],
            |&i| (i == 0).then_some([1, 0]),
            |&i| (i == 1).then_some(promise(5)),
        );
        assert_eq!(looked, Err(vec![promise(5)]));
    }

    /// A PC pass's job runs at once on a queue that holds nothing; behind a wait it is held, says so, and runs in its place
    /// when the wait is met: before what the queue was given after it, never before what was given before it.
    #[test]
    fn a_pc_pass_runs_in_the_queues_order_held_or_not() {
        let _guard = QUEUE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let mut fence: This = std::ptr::null();
        assert_eq!(crate::fence::create(std::ptr::null(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut fence), S_OK);
        let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 0 };
        let mut q: This = std::ptr::null();
        assert_eq!(create(std::ptr::null(), &raw const desc, &QUEUE_IIDS[0], &mut q), S_OK);
        let ran = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let pass = |n: u32| {
            let ran = ran.clone();
            pass_in_order(q, move |held| ran.lock().unwrap().push((n, held)));
        };
        pass(1);
        assert_eq!(*ran.lock().unwrap(), [(1, false)], "nothing is held: at once");
        lock(&queue(q).held).push_back(Held::Wait(crate::fence::FenceRef::retain(fence), 5));
        mark_waiting(q);
        pass(2);
        lock(&queue(q).held).push_back(Held::Wait(crate::fence::FenceRef::retain(fence), 9));
        pass(3);
        release_held(false, Releaser::Queue);
        assert_eq!(*ran.lock().unwrap(), [(1, false)], "both stand behind a wait that is not met");
        crate::fence::set(fence, 5);
        release_held(false, Releaser::Queue);
        assert_eq!(*ran.lock().unwrap(), [(1, false), (2, true)], "the first wait is met, the second is not");
        crate::fence::set(fence, 9);
        release_held(false, Releaser::Queue);
        assert_eq!(*ran.lock().unwrap(), [(1, false), (2, true), (3, true)]);
        assert!(lock(&queue(q).held).is_empty());
        pass(4);
        assert_eq!(ran.lock().unwrap().last(), Some(&(4, false)));
        for obj in [q, fence] {
            // SAFETY: a live object of ours; slot 2 of its table is Release.
            let rel: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*(*obj).table().add(2)) };
            rel(obj);
        }
    }

    /// A held wait and a held signal keep a reference of their own to their
    /// fence (#3033): the title may release its last one first. Draining
    /// drops it; so does releasing the queue that still holds them.
    #[test]
    fn queued_wait_and_signal_retain_fence_until_drained_or_queue_released() {
        let _guard = QUEUE_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let make_fence = |initial: u64| -> This {
            let mut out: This = std::ptr::null();
            assert_eq!(
                crate::fence::create(std::ptr::null(), initial, 0, &crate::fence::FENCE_IIDS[0], &mut out),
                S_OK
            );
            out
        };
        let make_queue = || -> This {
            let desc = QueueDesc { kind: 0, priority: 0, flags: 0, nodes: 0 };
            let mut q: This = std::ptr::null();
            assert_eq!(create(std::ptr::null(), &raw const desc, &QUEUE_IIDS[0], &mut q), S_OK);
            q
        };
        let release_com = |obj: This| -> u32 {
            // SAFETY: a live object of ours; slot 2 of its table is Release.
            let rel: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*(*obj).table().add(2)) };
            rel(obj)
        };
        let refs = |obj: This| -> u32 {
            object::add_ref(obj);
            release_com(obj)
        };

        let (q, gate, signalled) = (make_queue(), make_fence(0), make_fence(0));
        assert_eq!(refs(gate), 1);
        assert_eq!(wait(q, gate, 1), S_OK);
        assert_eq!(refs(gate), 2, "a held wait retains its fence");
        assert_eq!(signal(q, signalled, 3), S_OK);
        assert_eq!(refs(signalled), 2, "a held signal retains its fence");

        // The title lets its own reference go while the wait is held: the
        // fence lives until the wait is drained.
        assert_eq!(release_com(gate), 1);
        assert_eq!(crate::fence::value(gate), 0);

        crate::fence::set(gate, 1);
        release_held(false, Releaser::Fence);
        assert_eq!(crate::fence::value(signalled), 3);
        assert_eq!(refs(signalled), 1, "a drained signal drops its reference");
        assert!(lock(&queue(q).held).is_empty());
        assert_eq!(release_com(signalled), 0);
        assert_eq!(release_com(q), 0);

        // A queue released with a wait still held drops the fence's reference.
        let (q, gate) = (make_queue(), make_fence(0));
        assert_eq!(wait(q, gate, 1), S_OK);
        assert_eq!(refs(gate), 2);
        assert_eq!(release_com(q), 0);
        assert_eq!(refs(gate), 1, "releasing the queue drops held fence references");
        assert_eq!(release_com(gate), 0);
    }
}
