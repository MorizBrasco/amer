//! Tracy zones for the submit path: the title's queue calls and present,
//! the frame event wait, the layer's places around a submission ([`enter`]),
//! the stages of a submission one after another inside it ([`submission`],
//! [`to`]), and the waits and host calls inside those ([`within`], [`host`]).
//! `LARP_SUBMIT_TIMES=1` accumulates the same submit-stage markers in release
//! builds, without requiring Tracy.
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".

use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;
use larp_tracy::Zone;

/// A place or stage with a Tracy zone and, for submit stages, an optional release timer.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
    /// The release-build timer for the stage this thread is in.
    static STAGE_TIMER: RefCell<Option<(Place, Instant)>> = const { RefCell::new(None) };
    /// The stages of the submission this thread is in, so far (`LARP_SUBMIT_TIMES`): what its
    /// guard reports when it ends ([`submission_ended`]).
    static SUBMISSION: RefCell<Option<[u64; STAGES]>> = const { RefCell::new(None) };
}

fn of(place: Place) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under 256 lists"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    timer_outer: Option<Place>,
    /// The guard of a submission whose stages it adds up when it goes (`LARP_SUBMIT_TIMES`).
    submission: bool,
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    let timing = times();
    if !larp_tracy::ON && !timing {
        return Opened { zone: None, outer: None, timer_outer: None, submission: false };
    }
    let zone = larp_tracy::ON.then(|| of(place));
    let outer = larp_tracy::ON.then(|| STAGE.with(|s| s.take())).flatten();
    let timer_outer = timing.then(|| {
        STAGE_TIMER.with(|s| {
            s.take().map(|(place, since)| {
                record(place, since);
                place
            })
        })
    }).flatten();
    Opened { zone, outer, timer_outer, submission: false }
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    let timing = times();
    if !larp_tracy::ON && !timing {
        return Opened { zone: None, outer: None, timer_outer: None, submission: false };
    }
    let zone = larp_tracy::ON.then(|| larp_tracy::zone!("submission"));
    let outer = larp_tracy::ON.then(|| STAGE.with(|s| s.replace(Some(of(Place::Lock))))).flatten();
    let timer_outer = timing.then(|| {
        STAGE_TIMER.with(|s| {
            s.replace(Some((Place::Lock, Instant::now()))).map(|(place, since)| {
                record(place, since);
                place
            })
        })
    }).flatten();
    // Its own stages from here on, the stage it interrupts counted above to whatever that is
    // part of. (One submission at a time on a thread: one inside another adds to the outer one's.)
    let submission = timing && SUBMISSION.with(|c| {
        let mut c = c.borrow_mut();
        c.is_none() && {
            *c = Some([0; STAGES]);
            true
        }
    });
    Opened { zone, outer, timer_outer, submission }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if larp_tracy::ON {
            // Its last stage, then itself, then the stage it interrupted
            // goes on: zones end in the order they began.
            drop(STAGE.with(|s| s.take()));
            drop(self.zone.take());
            let outer = self.outer.take();
            STAGE.with(|s| *s.borrow_mut() = outer);
        }
        if times() {
            STAGE_TIMER.with(|s| {
                if let Some((place, since)) = s.take() {
                    record(place, since);
                }
                if let Some(place) = self.timer_outer.take() {
                    *s.borrow_mut() = Some((place, Instant::now()));
                }
            });
            if self.submission
                && let Some(stages) = SUBMISSION.with(|c| c.borrow_mut().take())
            {
                submission_ended(stages);
            }
        }
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    let timing = times();
    if !larp_tracy::ON && !timing {
        return;
    }
    if timing {
        STAGE_TIMER.with(|s| {
            let next = stage_index(place).map(|_| (place, Instant::now()));
            if let Some((previous, since)) = s.replace(next) {
                record(previous, since);
            }
        });
    }
    if larp_tracy::ON {
        drop(STAGE.with(|s| s.take()));
        let next = of(place);
        STAGE.with(|s| *s.borrow_mut() = Some(next));
    }
}

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Zone {
    use larp_tracy::location as at;
    if !larp_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
    })
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}

const STAGES: usize = 17;
static STAGE_US: [AtomicU64; STAGES] = [const { AtomicU64::new(0) }; STAGES];

/// Whether release-build submit-stage timings were requested (`LARP_SUBMIT_TIMES=1`, off by
/// default: a clock read at each stage of every submission).
pub(crate) fn times() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_SUBMIT_TIMES")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
    })
}

/// A submission whose stages took this long or more is said at once, with its slowest stages
/// (Hustler: what a hitch's preparation went to, beside the hitch line).
const SLOW_SUBMISSION_US: u64 = 20_000;

/// The slowest submission since the last report: its microseconds and its stages.
static WORST: std::sync::Mutex<(u64, [u64; STAGES])> = std::sync::Mutex::new((0, [0; STAGES]));

/// The slowest of `stages` (microseconds by stage index) as "name ms, ...", at most `most`.
fn slowest_stages(stages: &[u64; STAGES], most: usize) -> String {
    let mut by: Vec<(usize, u64)> = stages.iter().copied().enumerate().filter(|&(_, us)| us > 0).collect();
    by.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    by.truncate(most);
    by.into_iter()
        .map(|(index, us)| format!("{} {:.1} ms", stage_name(index), us as f64 / 1000.0))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A submission's guard went with its stages added up: kept if the slowest since the last
/// report, said at once if [`SLOW_SUBMISSION_US`] or more.
fn submission_ended(stages: [u64; STAGES]) {
    let total: u64 = stages.iter().sum();
    {
        let mut worst = WORST.lock().unwrap_or_else(|e| e.into_inner());
        if total > worst.0 {
            *worst = (total, stages);
        }
    }
    if total >= SLOW_SUBMISSION_US {
        tracing::info!(
            "slow submission (LARP_SUBMIT_TIMES): {:.1} ms: {}",
            total as f64 / 1000.0,
            slowest_stages(&stages, 6)
        );
    }
}

/// The `Host::submit` stages measured in release builds. Places outside the submit path are
/// deliberately excluded, even when they have Tracy zones of their own.
fn stage_index(place: Place) -> Option<usize> {
    Some(match place {
        Place::Lock => 0,
        Place::Plan => 1,
        Place::Blocked => 2,
        Place::Sweep => 3,
        Place::Begin => 4,
        Place::AskOnce => 5,
        Place::Steps => 6,
        Place::Preludes => 7,
        Place::Flush => 8,
        Place::Snapshots => 9,
        Place::PiecesSend => 10,
        Place::TextureSend => 11,
        Place::SmallSend => 12,
        Place::CardBefore => 13,
        Place::Execute => 14,
        Place::After => 15,
        Place::Sync => 16,
        _ => return None,
    })
}

fn stage_name(index: usize) -> &'static str {
    match index {
        0 => "lock",
        1 => "plan",
        2 => "blocked",
        3 => "sweep",
        4 => "begin",
        5 => "ask-once",
        6 => "steps",
        7 => "preludes",
        8 => "flush",
        9 => "snapshots",
        10 => "pieces-send",
        11 => "texture-send",
        12 => "small-send",
        13 => "card-before",
        14 => "execute",
        15 => "after",
        16 => "sync",
        _ => "unknown",
    }
}

fn record(place: Place, since: Instant) {
    if let Some(index) = stage_index(place) {
        let micros = since.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        STAGE_US[index].fetch_add(micros, Ordering::Relaxed);
        // (and to the submission this thread is in, if one: `submission_ended`)
        SUBMISSION.with(|c| {
            if let Some(stages) = c.borrow_mut().as_mut() {
                stages[index] = stages[index].saturating_add(micros);
            }
        });
    }
}

/// The deferred lists' translation under `LARP_SUBMIT_TIMES` (12-19): nanoseconds the workers
/// spent in `crate::list::thin`'s `translate` of a chunk (waits inside calls included), its
/// chunks and calls, and of that time the draw path's descriptor-table lists
/// (`crate::draw::State::table_lists`) and their binds. Added on each thread and given to these
/// totals every [`TRANSLATION_TOGETHER`] adds, so the workers share no counter per draw.
const TRANSLATION: usize = 5;
const T_NS: usize = 0;
const T_CHUNKS: usize = 1;
const T_CALLS: usize = 2;
const T_TABLE_NS: usize = 3;
const T_TABLE_BINDS: usize = 4;
static TRANSLATION_TOTAL: [AtomicU64; TRANSLATION] = [const { AtomicU64::new(0) }; TRANSLATION];
const TRANSLATION_TOGETHER: u32 = 64;

thread_local! {
    static TRANSLATION_LOCAL: std::cell::Cell<([u64; TRANSLATION], u32)> =
        const { std::cell::Cell::new(([0; TRANSLATION], 0)) };
}

fn translation_add(adds: &[(usize, u64)]) {
    TRANSLATION_LOCAL.with(|local| {
        let (mut values, mut n) = local.get();
        for &(i, by) in adds {
            values[i] = values[i].saturating_add(by);
        }
        n += 1;
        if n >= TRANSLATION_TOGETHER {
            for (total, value) in TRANSLATION_TOTAL.iter().zip(values) {
                if value != 0 {
                    total.fetch_add(value, Ordering::Relaxed);
                }
            }
            (values, n) = ([0; TRANSLATION], 0);
        }
        local.set((values, n));
    });
}

/// A worker translated a chunk of `calls` calls in `ns` (`LARP_SUBMIT_TIMES`).
pub(crate) fn translated(ns: u64, calls: u64) {
    translation_add(&[(T_NS, ns), (T_CHUNKS, 1), (T_CALLS, calls)]);
}

/// A bind's descriptor-table lists took `ns` (`LARP_SUBMIT_TIMES`).
pub(crate) fn tables(ns: u64) {
    translation_add(&[(T_TABLE_NS, ns), (T_TABLE_BINDS, 1)]);
}

/// The translating threads' time by step under `LARP_SUBMIT_TIMES` (12-19): each [`lap`]
/// gives the time since the thread's last lap to its step, so a draw's, a dispatch's or an
/// indirect execution's setup is told by its parts. A worker laps once at each call
/// ([`L_OTHER`]: what came after a call's last step, and the calls with no steps) and starts
/// and stops at each chunk ([`lap_begin`], [`lap_stop`]).
pub(crate) const LAPS: usize = 14;
pub(crate) const L_OTHER: usize = 0;
pub(crate) const L_SETUP: usize = 1;
pub(crate) const L_TABLES: usize = 2;
pub(crate) const L_MEMORY: usize = 3;
pub(crate) const L_PROMOTED: usize = 4;
pub(crate) const L_USER: usize = 5;
pub(crate) const L_ROOTS: usize = 6;
pub(crate) const L_AFTER: usize = 7;
pub(crate) const L_INPUTS: usize = 8;
pub(crate) const L_ARGUMENTS: usize = 9;
pub(crate) const L_HOST: usize = 10;
/// Inside the descriptor-table lists: a list built or its owed work done (`stand`), a stage's
/// own list made (twins, views of bytes), the stage's lists put in one scratch chunk.
pub(crate) const L_T_STAND: usize = 11;
pub(crate) const L_T_OWN: usize = 12;
pub(crate) const L_T_PUT: usize = 13;
const LAP_NAMES: [&str; LAPS] = [
    "other (state calls, a call's tail)",
    "bind setup (replay, heaps, root signature, pipeline)",
    "table lists: found standing, and the rest",
    "memory by address",
    "promoted views",
    "user data",
    "root views",
    "after the stages",
    "vertex/index inputs and targets",
    "indirect arguments (find, refresh, clamps)",
    "the host call (draw, dispatch, indirect)",
    "table lists: built or owed work done (stand)",
    "table lists: a stage's own list",
    "table lists: put in one chunk",
];
static LAP_TOTAL: [AtomicU64; LAPS] = [const { AtomicU64::new(0) }; LAPS];
const LAPS_TOGETHER: u32 = 512;

thread_local! {
    static LAP_AT: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    static LAP_LOCAL: std::cell::Cell<([u64; LAPS], u32)> = const { std::cell::Cell::new(([0; LAPS], 0)) };
}

/// A chunk's translation begins on this thread (`LARP_SUBMIT_TIMES`).
#[inline]
pub(crate) fn lap_begin() {
    if times() {
        LAP_AT.set(Some(Instant::now()));
    }
}

/// The time since this thread's last lap was `step`'s (`LARP_SUBMIT_TIMES`).
#[inline]
pub(crate) fn lap(step: usize) {
    if !times() {
        return;
    }
    let now = Instant::now();
    let Some(at) = LAP_AT.replace(Some(now)) else {
        return;
    };
    let ns = now.saturating_duration_since(at).as_nanos().min(u128::from(u64::MAX)) as u64;
    LAP_LOCAL.with(|local| {
        let (mut values, mut n) = local.get();
        values[step] = values[step].saturating_add(ns);
        n += 1;
        if n >= LAPS_TOGETHER {
            for (total, value) in LAP_TOTAL.iter().zip(values) {
                if value != 0 {
                    total.fetch_add(value, Ordering::Relaxed);
                }
            }
            (values, n) = ([0; LAPS], 0);
        }
        local.set((values, n));
    });
}

/// A chunk's translation ended on this thread: its last stretch is [`L_OTHER`]'s, and the time
/// until the next chunk is no step's.
#[inline]
pub(crate) fn lap_stop() {
    if times() {
        lap(L_OTHER);
        LAP_AT.set(None);
    }
}

fn laps_text(frames: f64) -> String {
    let v: [u64; LAPS] = std::array::from_fn(|i| LAP_TOTAL[i].swap(0, Ordering::Relaxed));
    let mut rows: Vec<(usize, u64)> = v.iter().copied().enumerate().filter(|&(_, ns)| ns != 0).collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1));
    rows.iter().map(|&(i, ns)| format!("{} {:.2} ms", LAP_NAMES[i], ns as f64 / 1e6 / frames)).collect::<Vec<_>>().join(", ")
}

fn translation_report(frames: f64) {
    let v: [u64; TRANSLATION] = std::array::from_fn(|i| TRANSLATION_TOTAL[i].swap(0, Ordering::Relaxed));
    if v[T_CHUNKS] == 0 {
        return;
    }
    let ms = |ns: u64| ns as f64 / 1e6 / frames;
    let per = |n: u64| n as f64 / frames;
    tracing::info!(
        "list translation (LARP_SUBMIT_TIMES), per frame over {frames:.0} frames: the workers translated {:.2} ms \
         (waits inside calls included; {:.0} chunks, {:.0} calls), of it descriptor-table lists {:.2} ms in {:.0} binds \
         ({:.2} us a bind)",
        ms(v[T_NS]),
        per(v[T_CHUNKS]),
        per(v[T_CALLS]),
        ms(v[T_TABLE_NS]),
        per(v[T_TABLE_BINDS]),
        if v[T_TABLE_BINDS] == 0 { 0.0 } else { v[T_TABLE_NS] as f64 / 1e3 / v[T_TABLE_BINDS] as f64 },
    );
    if let Some(text) = crate::list::call_kinds_text(frames) {
        tracing::info!(
            "list translation by kind of call (LARP_SUBMIT_TIMES; a draw's time includes its descriptor-table lists), \
             per frame over {frames:.0} frames: {text}"
        );
    }
    tracing::info!(
        "list translation by step (LARP_SUBMIT_TIMES; the workers' time, per frame over {frames:.0} frames): {}",
        laps_text(frames)
    );
    if !crate::cardzones::draws_by_pipeline() {
        crate::draw::promoted_srv_report(frames);
    }
    crate::draw::readable_report(frames);
    crate::phase::line(frames);
    crate::fedviews::line(frames);
    crate::draw::promoted_memo_line(frames);
}

fn format_report(frames: f64, values: [u64; STAGES]) -> Option<String> {
    if !frames.is_finite() || frames <= 0.0 {
        return None;
    }
    let mut stages: Vec<_> = values.into_iter().enumerate().filter(|(_, micros)| *micros > 0).collect();
    stages.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    stages.truncate(10);
    if stages.is_empty() {
        return None;
    }
    let stages = stages
        .into_iter()
        .map(|(index, micros)| format!("{} {:.2} ms", stage_name(index), micros as f64 / 1000.0 / frames))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!("host submit stages (LARP_SUBMIT_TIMES), per frame over {frames:.0} frames: {stages}"))
}

/// Writes the top submit stages beside the release-build frame line, every report interval.
pub(crate) fn report(frames: f64) {
    if !times() || !frames.is_finite() || frames <= 0.0 {
        return;
    }
    let values = std::array::from_fn(|i| STAGE_US[i].swap(0, Ordering::Relaxed));
    if let Some(line) = format_report(frames, values) {
        tracing::info!("{line}");
    }
    translation_report(frames);
    // And the slowest single submission of the interval, stage by stage: a hitch's is in it.
    let (total, stages) = std::mem::replace(&mut *WORST.lock().unwrap_or_else(|e| e.into_inner()), (0, [0; STAGES]));
    if total > 0 {
        tracing::info!(
            "slowest submission since the last line (LARP_SUBMIT_TIMES): {:.1} ms: {}",
            total as f64 / 1000.0,
            slowest_stages(&stages, 6)
        );
    }
}

#[cfg(test)]
mod submit_times_tests {
    use super::{Place, STAGES, format_report, stage_index};

    #[test]
    fn only_submit_places_are_timed() {
        assert_eq!(stage_index(Place::AskOnce), Some(5));
        assert_eq!(stage_index(Place::Execute), Some(14));
        assert_eq!(stage_index(Place::Sync), Some(16));
        assert_eq!(stage_index(Place::Present), None);
        assert_eq!(stage_index(Place::Queue), None);
        assert_eq!(stage_index(Place::Most), None);
    }

    #[test]
    fn reports_top_stages_as_ms_per_frame() {
        let mut values = [0; STAGES];
        values[5] = 12_000;
        values[6] = 8_000;
        values[14] = 4_000;
        let line = format_report(4.0, values).unwrap();
        assert!(line.contains("ask-once 3.00 ms"), "{line}");
        assert!(line.contains("steps 2.00 ms"), "{line}");
        assert!(line.contains("execute 1.00 ms"), "{line}");
        assert!(format_report(0.0, [0; STAGES]).is_none());
        assert!(format_report(4.0, [0; STAGES]).is_none());
    }
}
