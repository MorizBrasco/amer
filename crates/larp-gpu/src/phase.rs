//! `LARP_PHASE_COUNTS=1` (12-19, M5 toward fully native stages): which of
//! the title's render phases (its own numbers, the tracker's "game's own
//! number" of each stage) a command list was recorded in, and per phase how
//! many descriptor-table binds could already be served without the layer's
//! per-draw conversion. The phase is set on the title's recording thread by
//! the hook on its phase call (`hooks::phase_invoke`), taken into each
//! recording when it begins (`list::thin`), and set again on the thread that
//! translates the recording. A bind's class is the worst of its entries'
//! ([`entry`]): L, a slot lookup only; S, a steady view whose readiness the
//! layer does at its first use in each list (once a frame would do); W, work
//! at every use (copies, held views, casts, null or mismatched shapes).
//! Direct-capable: every entry L or S. For a whole draw or dispatch this
//! must hold across all stages, including their promoted views.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// No phase known (recorded outside the title's phase calls).
pub const NONE: u32 = u32::MAX;
/// Phases counted by number; higher numbers share the last row.
const ROWS: usize = 128;

thread_local! {
    static CURRENT: Cell<u32> = const { Cell::new(NONE) };
    /// The worst entry class of the bind under way (0 L, 1 S, 2 W).
    static BIND: Cell<u8> = const { Cell::new(0) };
    /// (12-19) A new stage resets BIND, but must keep the draw's first W.
    static FIRST_WORK: Cell<usize> = const { Cell::new(ELIGIBLE) };
}

/// Whether the counts are on.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_PHASE_COUNTS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("render phases: descriptor-table binds counted by the title's phase (LARP_PHASE_COUNTS=1)");
        }
        on
    })
}

/// Sets this thread's phase; returns the one before.
pub fn set(id: u32) -> u32 {
    CURRENT.replace(id)
}

/// This thread's phase.
pub fn current() -> u32 {
    CURRENT.get()
}

/// Per phase row: table binds of class L-only, with S (no W), or with W.
static COUNTS: [[AtomicU64; 3]; ROWS] = [const { [const { AtomicU64::new(0) }; 3] }; ROWS];
/// Binds recorded outside any phase.
static OUTSIDE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A bind begins.
pub(crate) fn bind_begin() {
    BIND.set(0);
}

/// An entry of the bind under way resolved with this class (0 L, 1 S, 2 W).
pub(crate) fn entry(class: u8) {
    BIND.set(BIND.get().max(class));
}

/// Why an entry needed work at every use (W), by phase row: the reasons of
/// [`REASONS`].
static WHY: [[AtomicU64; 8]; ROWS] = [const { [const { AtomicU64::new(0) }; 8] }; ROWS];
/// What each W reason is.
pub(crate) const REASONS: [&str; 8] = [
    "promoted other",
    "refused (null single slot)",
    "unavailable",
    "constants at a buffer (single slot)",
    "held view (single slot)",
    "staged, not steady",
    "standing reread, not steady",
    "other",
];

// (12-19) One add per State::bind. Count the first table reason or promoted
// path, a bind cut short before any W, or a completed bind with no W.
// The extra row keeps calls outside a phase apart from the last title phase.
const PROMOTED: usize = REASONS.len();
const INCOMPLETE: usize = PROMOTED + 10;
const ELIGIBLE: usize = INCOMPLETE + 1;
const OUTCOMES: usize = ELIGIBLE + 1;
static DRAWS: [[AtomicU64; OUTCOMES]; ROWS + 1] =
    [const { [const { AtomicU64::new(0) }; OUTCOMES] }; ROWS + 1];

/// (12-19, M5 step 7) Draws and dispatches by phase row, for pipelines made under `LARP_DIRECT_TABLES`:
/// column 0 bound as the twin that decodes its own tables (no list built), column `1 + n` bound as the
/// listed pipeline for reason `n` of [`crate::descriptor::direct::FALLBACKS`]. Row `ROWS` is outside any
/// phase, as [`DRAWS`]'s.
const DIRECT_COLUMNS: usize = 1 + crate::descriptor::direct::FALLBACKS.len();
static DIRECT_DRAWS: [[AtomicU64; DIRECT_COLUMNS]; ROWS + 1] =
    [const { [const { AtomicU64::new(0) }; DIRECT_COLUMNS] }; ROWS + 1];

/// A draw or dispatch was bound as the direct twin (`fallback` none) or as the listed pipeline, for the
/// reason given. Counted with the phase counts only.
#[inline]
pub(crate) fn direct_draw(fallback: Option<crate::descriptor::direct::Fallback>) {
    if !enabled() {
        return;
    }
    let id = current();
    let row = if id == NONE { ROWS } else { (id as usize).min(ROWS - 1) };
    let column = fallback.map_or(0, |why| 1 + why.index());
    DIRECT_DRAWS[row][column].fetch_add(1, Relaxed);
}

/// (12-19, M5 ensure pass) Per phase row, what the readiness work of the draws bound as the direct twin
/// did ([`direct_ensured`]): entries walked, entries found ready for the list already, entries whose
/// work was done now. Row `ROWS` is outside any phase, as [`DIRECT_DRAWS`]'s.
static DIRECT_ENSURED: [[AtomicU64; 3]; ROWS + 1] = [const { [const { AtomicU64::new(0) }; 3] }; ROWS + 1];

/// A direct draw's ensure pass walked `ensured` entries, `ready` of them ready for the list already and
/// `worked` of them needing work done now (a view made, memory made readable). Counted with the phase
/// counts only.
#[inline]
pub(crate) fn direct_ensured(ensured: u64, ready: u64, worked: u64) {
    if !enabled() {
        return;
    }
    let id = current();
    let row = if id == NONE { ROWS } else { (id as usize).min(ROWS - 1) };
    DIRECT_ENSURED[row][0].fetch_add(ensured, Relaxed);
    DIRECT_ENSURED[row][1].fetch_add(ready, Relaxed);
    DIRECT_ENSURED[row][2].fetch_add(worked, Relaxed);
}

/// For the frame-rate line: per phase, draws a frame bound as the direct twin and the share of them, with
/// the top three reasons the others were not, and the entries their ensure pass walked, found ready and
/// did work for; zeroed.
fn direct_line(frames: f64) {
    let mut text = Vec::new();
    for (i, row) in DIRECT_DRAWS.iter().enumerate() {
        let counts: [u64; DIRECT_COLUMNS] = std::array::from_fn(|k| row[k].swap(0, Relaxed));
        let ensure: [u64; 3] = std::array::from_fn(|k| DIRECT_ENSURED[i][k].swap(0, Relaxed));
        let calls: u64 = counts.iter().sum();
        if calls == 0 {
            continue;
        }
        let mut reasons: Vec<usize> = (1..DIRECT_COLUMNS).filter(|&k| counts[k] != 0).collect();
        reasons.sort_by_key(|&k| std::cmp::Reverse(counts[k]));
        let top: Vec<String> = reasons
            .into_iter()
            .take(3)
            .map(|k| format!("{}={}", crate::descriptor::direct::FALLBACKS[k - 1], counts[k]))
            .collect();
        let phase = if i == ROWS { "outside".to_owned() } else { i.to_string() };
        text.push(format!(
            "{phase}: {:.1}/frame direct, {:.1}/frame listed ({:.1}% direct) [{}], ensure pass {:.1} entries/frame, \
             {:.1} ready already, {:.1} worked",
            counts[0] as f64 / frames,
            (calls - counts[0]) as f64 / frames,
            counts[0] as f64 * 100.0 / calls as f64,
            top.join(", "),
            ensure[0] as f64 / frames,
            ensure[1] as f64 / frames,
            ensure[2] as f64 / frames
        ));
    }
    if !text.is_empty() {
        tracing::info!(
            "render phases (LARP_PHASE_COUNTS), draws bound as the twin that decodes its tables (LARP_DIRECT_TABLES) and the top 3 \
             reasons for the others: {}",
            text.join("; ")
        );
    }
}

/// (12-19) Count even a bind with no lists, or one that returns early.
#[inline]
pub(crate) fn count_draw(bind: impl FnOnce() -> bool) -> bool {
    if !enabled() {
        return bind();
    }
    let id = current();
    let row = if id == NONE { ROWS } else { (id as usize).min(ROWS - 1) };
    let before = FIRST_WORK.replace(ELIGIBLE);
    let bound = bind();
    let first = FIRST_WORK.replace(before);
    let outcome = if !bound && first == ELIGIBLE { INCOMPLETE } else { first };
    DRAWS[row][outcome].fetch_add(1, Relaxed);
    bound
}

/// (12-19) Keep the first reason across all stages without another counter
/// update at each entry.
pub(crate) fn draw_work(reason: usize) {
    if FIRST_WORK.get() == ELIGIBLE {
        FIRST_WORK.set(reason);
    }
}

/// (12-19) Keep the promoted path for the draw. The entry report groups
/// all these paths under "promoted other".
pub(crate) fn promoted_work(index: usize) {
    draw_work(PROMOTED + index);
    count_work(0);
}

/// An entry needed work at every use, for reason `why` ([`REASONS`]).
pub(crate) fn work(why: usize) {
    let why = why.min(REASONS.len() - 1);
    draw_work(why);
    count_work(why);
}

fn count_work(why: usize) {
    entry(2);
    let id = CURRENT.get();
    if id != NONE {
        WHY[(id as usize).min(ROWS - 1)][why].fetch_add(1, Relaxed);
        // A view `readable` answered "ask at every use": why it did.
        if why == 5 || why == 6 {
            let n = NOT_STEADY_LAST.replace(0);
            NOT_STEADY[(id as usize).min(ROWS - 1)][usize::from(n).min(11)].fetch_add(1, Relaxed);
        }
    }
}

thread_local! {
    /// Why the last `readable` on this thread was not steady
    /// ([`NOT_STEADY_REASONS`]).
    static NOT_STEADY_LAST: Cell<u8> = const { Cell::new(0) };
}

/// Why views were not steady, by phase row ([`NOT_STEADY_REASONS`]).
static NOT_STEADY: [[AtomicU64; 12]; ROWS] = [const { [const { AtomicU64::new(0) }; 12] }; ROWS];
/// The places in `draw::readable_inner` that leave a view not steady.
pub(crate) const NOT_STEADY_REASONS: [&str; 12] = [
    "unknown",
    "buffer written by shaders, copied back",
    "texture without a host copy",
    "texture read through an alias",
    "depth texture read",
    "texture the title placed",
    "texture written by shaders (UAV)",
    "view read as another kind",
    "placed memory written by shaders, copied back",
    "placed memory without a copy",
    "placed memory, other",
    "constant view",
];

/// The reason set so far in this `readable` (0: none yet).
pub(crate) fn not_steady_reason() -> u8 {
    NOT_STEADY_LAST.get()
}

/// `draw::readable_inner` leaves a view not steady, for reason `n`.
pub(crate) fn not_steady(n: u8) {
    if enabled() {
        NOT_STEADY_LAST.set(n);
    }
}

/// Table entries by the form of their record, by phase row ([`RECORD_FORMS`]):
/// which records a direct table read could take a stamped slot from.
static RECORDS: [[AtomicU64; RECORD_FORMS.len()]; ROWS] =
    [const { [const { AtomicU64::new(0) }; RECORD_FORMS.len()] }; ROWS];
/// The record forms counted ([`record`]).
pub(crate) const RECORD_FORMS: [&str; 11] = [
    "plain (carried words free)",
    "plain (carried words set)",
    "placed, carries an entry",
    "placed, carries fed-heap bytes",
    "placed, nothing carried",
    "staged constants",
    "mip",
    "inline constants",
    "no record",
    "placed, carries a per-frame slot",
    "other",
];

/// A table entry's record has form `n` ([`RECORD_FORMS`]).
pub(crate) fn record(n: usize) {
    let id = CURRENT.get();
    if id != NONE {
        RECORDS[(id as usize).min(ROWS - 1)][n.min(RECORD_FORMS.len() - 1)].fetch_add(1, Relaxed);
    }
}

/// For the frame-rate line: per phase, the record forms a frame; zeroed.
fn records_line(frames: f64) {
    let mut text = Vec::new();
    for (i, row) in RECORDS.iter().enumerate() {
        let w: [u64; RECORD_FORMS.len()] = std::array::from_fn(|k| row[k].swap(0, Relaxed));
        if w.iter().sum::<u64>() == 0 {
            continue;
        }
        let parts: Vec<String> = w
            .iter()
            .enumerate()
            .filter(|(_, n)| **n > 0)
            .map(|(k, n)| format!("{} {:.0}", RECORD_FORMS[k], *n as f64 / frames))
            .collect();
        text.push(format!("{i}: [{}]", parts.join(", ")));
    }
    if !text.is_empty() {
        tracing::info!("render phases (LARP_PHASE_COUNTS), table entries by record form, a frame: {}", text.join("; "));
    }
}

/// For the frame-rate line: per phase, why views were not steady; zeroed.
fn not_steady_line(frames: f64) {
    let mut text = Vec::new();
    for (i, row) in NOT_STEADY.iter().enumerate() {
        let w: [u64; 12] = std::array::from_fn(|k| row[k].swap(0, Relaxed));
        if w.iter().sum::<u64>() == 0 {
            continue;
        }
        let parts: Vec<String> = w
            .iter()
            .enumerate()
            .filter(|(_, n)| **n > 0)
            .map(|(k, n)| format!("{} {:.0}", NOT_STEADY_REASONS[k], *n as f64 / frames))
            .collect();
        text.push(format!("{i}: [{}]", parts.join(", ")));
    }
    if !text.is_empty() {
        tracing::info!("render phases (LARP_PHASE_COUNTS), why views were not steady, a frame: {}", text.join("; "));
    }
}

/// For the frame-rate line: per phase, the W reasons a frame; zeroed.
fn why_line(frames: f64) {
    let mut text = Vec::new();
    for (i, row) in WHY.iter().enumerate() {
        let w: [u64; 8] = std::array::from_fn(|k| row[k].swap(0, Relaxed));
        let total: u64 = w.iter().sum();
        if total == 0 {
            continue;
        }
        let parts: Vec<String> = w
            .iter()
            .enumerate()
            .filter(|(_, n)| **n > 0)
            .map(|(k, n)| format!("{} {:.0}", REASONS[k], *n as f64 / frames))
            .collect();
        text.push(format!("{i}: [{}]", parts.join(", ")));
    }
    if !text.is_empty() {
        tracing::info!("render phases (LARP_PHASE_COUNTS), entries needing work at every use, a frame: {}", text.join("; "));
    }
}

/// The bind under way ended: counted under this thread's phase.
pub(crate) fn bind_end() {
    let class = usize::from(BIND.get().min(2));
    let id = CURRENT.get();
    if id == NONE {
        OUTSIDE[class].fetch_add(1, Relaxed);
    } else {
        COUNTS[(id as usize).min(ROWS - 1)][class].fetch_add(1, Relaxed);
    }
}

/// (12-19) Sum the same buckets we rank so each call counts once, even
/// when translation continues while the report drains the counters.
fn draws_line(frames: f64) {
    let mut text = Vec::new();
    for (i, row) in DRAWS.iter().enumerate() {
        let counts: [u64; OUTCOMES] = std::array::from_fn(|k| row[k].swap(0, Relaxed));
        let calls: u64 = counts.iter().sum();
        if calls == 0 {
            continue;
        }
        let mut reasons: Vec<_> = (0..ELIGIBLE).filter(|&k| counts[k] != 0).collect();
        reasons.sort_by_key(|&k| std::cmp::Reverse(counts[k]));
        let top: Vec<_> = reasons
            .into_iter()
            .take(3)
            .map(|k| {
                let why = match k {
                    INCOMPLETE => "incomplete bind".to_owned(),
                    PROMOTED.. => format!("promoted[{}]", k - PROMOTED),
                    _ => REASONS[k].to_owned(),
                };
                format!("{why}={}", counts[k])
            })
            .collect();
        let phase = if i == ROWS { "outside".to_owned() } else { i.to_string() };
        let eligible = counts[ELIGIBLE] as f64 * 100.0 / calls as f64;
        text.push(format!(
            "{phase}: {calls} calls ({:.1}/frame, {eligible:.1}% eligible) [{}]",
            calls as f64 / frames,
            top.join(", ")
        ));
    }
    if !text.is_empty() {
        tracing::info!(
            "render phases (LARP_PHASE_COUNTS), whole-draw eligibility and top 3 first reasons: {}",
            text.join("; ")
        );
    }
}

/// For the frame-rate line: per phase with binds, binds a frame and the
/// shares that are L-only and direct-capable (L or S); zeroed.
pub(crate) fn line(frames: f64) {
    // (12-19) LARP_DIRECT_VERIFY reports with this one, whether or not the
    // phase counts are on.
    crate::descriptor::direct::line(frames);
    crate::descriptor::verify::line(frames);
    if !enabled() || frames <= 0.0 {
        return;
    }
    draws_line(frames);
    direct_line(frames);
    why_line(frames);
    not_steady_line(frames);
    records_line(frames);
    let mut rows: Vec<(usize, [u64; 3])> = (0..ROWS)
        .map(|i| (i, std::array::from_fn(|c| COUNTS[i][c].swap(0, Relaxed))))
        .filter(|(_, c): &(usize, [u64; 3])| c.iter().sum::<u64>() > 0)
        .collect();
    let out: [u64; 3] = std::array::from_fn(|c| OUTSIDE[c].swap(0, Relaxed));
    rows.sort_by_key(|(_, c)| std::cmp::Reverse(c.iter().sum::<u64>()));
    let all: u64 = rows.iter().map(|(_, c)| c.iter().sum::<u64>()).sum::<u64>() + out.iter().sum::<u64>();
    if all == 0 {
        return;
    }
    let share = |c: &[u64; 3]| {
        let n = c.iter().sum::<u64>().max(1) as f64;
        (c[0] as f64 * 100.0 / n, (c[0] + c[1]) as f64 * 100.0 / n)
    };
    let text: Vec<String> = rows
        .iter()
        .map(|(i, c)| {
            let (l, ls) = share(c);
            format!("{i}: {:.0} ({l:.0}% L, {ls:.0}% direct)", c.iter().sum::<u64>() as f64 / frames)
        })
        .collect();
    let (l, ls) = share(&out);
    tracing::info!(
        "render phases (LARP_PHASE_COUNTS), table binds a frame by the title's phase: {}; outside a phase: {:.0} ({l:.0}% L, \
         {ls:.0}% direct)",
        text.join(", "),
        out.iter().sum::<u64>() as f64 / frames
    );
}
