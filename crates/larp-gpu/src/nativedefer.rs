//! `LARP_NATIVE_DEFER=1` (off by default): native binding and native table fills
//! run in the deferred list stream (`crate::list::thin`) instead of on the
//! title's render threads. See `docs/NATIVE_DEFER.md`.
//!
//! What this file holds is the part with no GPU in it:
//! - the switches ([`Flags`], [`parse_flags`]);
//! - the fill that is held back on the title's thread between the title's own
//!   fill and the bind that follows it ([`Pending`]);
//! - the words of a `FILL` op of the stream, the table's address, its layout
//!   and (with `LARP_NATIVE_DEFER_CHECK=1`) a snapshot of the table's records,
//!   which a worker reads back ([`FillView`]) and compares with the page ([`changed`]);
//! - the counters and their line ([`line`]).

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The most slots of a table whose fill is deferred. A larger table is filled
/// at once, on the title's thread, as without the switch (the title's own
/// tables have a handful of slots, a few dozen at most).
pub(crate) const MAX_SLOTS: u32 = 64;

/// A table slot as the title writes it: 32 bytes, of which the layer reads the
/// first three words (`crate::descriptor::read_record::<3>`).
pub(crate) const SLOT_BYTES: u64 = 32;
const RECORD_BYTES: usize = 12;

/// What the switches ask for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Flags {
    /// `LARP_NATIVE_DEFER=1`: native binds are made by the threads that
    /// translate the stream (the deferred stream stays on with native binding).
    pub binds: bool,
    /// The table fills too (`LARP_NATIVE_DEFER_FILLS=0` leaves them on the
    /// title's thread, to tell the two steps apart in a run).
    pub fills: bool,
    /// `LARP_NATIVE_DEFER_CHECK=1`: each deferred fill carries a snapshot of
    /// its table's records, which the worker compares with the page.
    pub check: bool,
}

/// The switches from the text of the three variables.
pub(crate) fn parse_flags(defer: Option<&str>, fills: Option<&str>, check: Option<&str>) -> Flags {
    let is = |v: Option<&str>, want: &str| v.is_some_and(|v| v.trim() == want);
    let on = is(defer, "1");
    Flags { binds: on, fills: on && !is(fills, "0"), check: on && is(check, "1") }
}

fn flags() -> Flags {
    static FLAGS: OnceLock<Flags> = OnceLock::new();
    *FLAGS.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        let asked = parse_flags(
            var("LARP_NATIVE_DEFER").as_deref(),
            var("LARP_NATIVE_DEFER_FILLS").as_deref(),
            var("LARP_NATIVE_DEFER_CHECK").as_deref(),
        );
        if !asked.binds {
            return Flags::default();
        }
        if !crate::draw::native::enabled() {
            tracing::warn!("LARP_NATIVE_DEFER=1 needs LARP_NATIVE_BIND=1 (and LARP_NATIVE_DESC=1): off for this run");
            return Flags::default();
        }
        tracing::info!(
            fills = asked.fills,
            check = asked.check,
            "native defer: native binds{} are made in the deferred list stream (LARP_NATIVE_DEFER=1)",
            if asked.fills { " and table fills" } else { "" }
        );
        asked
    })
}

/// Whether native binding runs in the deferred stream: `crate::list::thin`
/// stays on with native binding.
pub(crate) fn enabled() -> bool {
    flags().binds
}

/// Whether a fill is held back for the stream (the stream is on, too).
#[inline]
pub(crate) fn fills() -> bool {
    let f = flags();
    f.fills && crate::list::thin_on()
}

/// The count of slots of the layout at `layout` (title data, read as
/// `crate::tablefill` reads it).
fn layout_slots(layout: u64) -> u32 {
    // SAFETY: the layout the title's fill has just read, title data.
    u32::from(unsafe { ((layout + 8) as *const u16).read_unaligned() })
}

// ---------------------------------------------------------------------------
// The fill held back.

/// The fill of this thread the layer has not made yet: the table's address and
/// its layout. The title fills a table and binds it in one call on one thread,
/// so a held fill is taken by the bind that follows it ([`take`]); a fill with
/// no bind (a compute flush with no slots) is displaced by the next one.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Pending {
    held: Option<(u64, u64)>,
}

impl Pending {
    /// Holds a fill; the fill it displaces is returned, to be made now.
    pub(crate) fn hold(&mut self, table: u64, layout: u64) -> Option<(u64, u64)> {
        self.held.replace((table, layout))
    }

    /// The bind of `table`, the fill noted with `layout`: whether the held fill
    /// is that one (it is taken, so it goes into the stream once).
    pub(crate) fn take(&mut self, table: u64, layout: u64) -> bool {
        if self.held == Some((table, layout)) {
            self.held = None;
            true
        } else {
            false
        }
    }
}

thread_local! {
    static PENDING: RefCell<Pending> = const { RefCell::new(Pending { held: None }) };
}

/// The title's fill of the table at `table` has just run on this thread (its
/// records are written). True if the layer's own part of it is held back for
/// the stream; false if the caller makes it now (`crate::tablefill::filled`).
pub(crate) fn hold(table: u64, layout: u64) -> bool {
    if !fills() {
        return false;
    }
    let slots = layout_slots(layout);
    if slots == 0 || slots > MAX_SLOTS {
        count(C_TOO_BIG, 1);
        return false;
    }
    let displaced = PENDING.with_borrow_mut(|p| p.hold(table, layout));
    if let Some((t, l)) = displaced {
        count(C_DISPLACED, 1);
        crate::descriptor::native::filled(t, l);
    }
    count(C_HELD, 1);
    true
}

/// A bind of `table` takes the fill noted with `layout`: true if it was held,
/// so the stream must carry it ahead of the bind ([`words`]).
pub(crate) fn take(table: u64, layout: u64) -> bool {
    PENDING.with_borrow_mut(|p| p.take(table, layout))
}

/// With the check on, each deferred fill carries a snapshot of the records.
pub(crate) fn checking() -> bool {
    flags().check
}

// ---------------------------------------------------------------------------
// The words of a `FILL` op.

/// The snapshot of a table's records, for a `FILL` op: the records of slots
/// `0..slots` of the table at `table`, `read` giving a slot's. Cut at
/// [`MAX_SLOTS`].
pub(crate) fn snapshot(slots: u32, mut read: impl FnMut(u32) -> [u32; 3]) -> Vec<u8> {
    let slots = slots.min(MAX_SLOTS);
    let mut bytes = Vec::with_capacity(slots as usize * RECORD_BYTES);
    for k in 0..slots {
        for word in read(k) {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
    }
    bytes
}

/// The op's words, as the stream holds them after its header: the table, the
/// layout, the slots snapshotted, then the snapshot's bytes in words.
pub(crate) fn words(table: u64, layout: u64, bytes: &[u8]) -> Vec<u64> {
    let slots = (bytes.len() / RECORD_BYTES) as u64;
    let mut out = vec![table, layout, slots];
    out.extend(bytes.chunks(8).map(|c| {
        let mut w = [0u8; 8];
        w[..c.len()].copy_from_slice(c);
        u64::from_le_bytes(w)
    }));
    out
}

/// A `FILL` op's words, read.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FillView<'a> {
    pub(crate) table: u64,
    pub(crate) layout: u64,
    /// Slots snapshotted (0: none).
    pub(crate) slots: u32,
    snapshot: &'a [u64],
}

impl<'a> FillView<'a> {
    /// None for words too short for what they say.
    pub(crate) fn parse(w: &'a [u64]) -> Option<Self> {
        let [table, layout, slots, snapshot @ ..] = w else { return None };
        let slots = u32::try_from(*slots).ok().filter(|&s| s <= MAX_SLOTS)?;
        if snapshot.len() < (slots as usize * RECORD_BYTES).div_ceil(8) {
            return None;
        }
        Some(FillView { table: *table, layout: *layout, slots, snapshot })
    }

    /// The snapshot's record of slot `k`.
    pub(crate) fn record(&self, k: u32) -> [u32; 3] {
        assert!(k < self.slots);
        let at = k as usize * RECORD_BYTES;
        let byte = |i: usize| (self.snapshot[i / 8] >> (8 * (i % 8))) as u8;
        std::array::from_fn(|j| u32::from_le_bytes(std::array::from_fn(|b| byte(at + 4 * j + b))))
    }
}

/// How many of the snapshot's slots differ from the page now (`now` gives a
/// slot's record). The page of a table nothing rewrites until its list has run
/// gives 0; anything else is the title rewriting a table the stream has not met
/// yet.
pub(crate) fn changed(view: &FillView<'_>, mut now: impl FnMut(u32) -> [u32; 3]) -> u32 {
    (0..view.slots).filter(|&k| view.record(k) != now(k)).count() as u32
}

/// A worker makes the `FILL` op `w` of a stream: the layer's part of the
/// title's fill, in the stream's order, ahead of the bind that follows it.
pub(crate) fn run(w: &[u64]) {
    let Some(view) = FillView::parse(w) else {
        count(C_BAD, 1);
        return;
    };
    if view.slots != 0 {
        let different = changed(&view, |k| crate::descriptor::read_record::<3>(view.table + u64::from(k) * SLOT_BYTES));
        count(C_CHECKED, 1);
        if different != 0 {
            count(C_CHANGED, 1);
            count(C_CHANGED_SLOTS, u64::from(different));
            static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if SAID.fetch_add(1, Relaxed) < 4 {
                tracing::warn!(
                    table = format_args!("{:#x}", view.table),
                    layout = format_args!("{:#x}", view.layout),
                    different,
                    slots = view.slots,
                    "native defer: a table's page changed between the title's fill and the worker's (said 4 times; counted)"
                );
            }
        }
    }
    count(C_RAN, 1);
    crate::descriptor::native::filled(view.table, view.layout);
}

// ---------------------------------------------------------------------------
// Counters.

const C_HELD: usize = 0;
const C_DISPLACED: usize = 1;
const C_TOO_BIG: usize = 2;
const C_PUT: usize = 3;
const C_RAN: usize = 4;
const C_BAD: usize = 5;
const C_CHECKED: usize = 6;
const C_CHANGED: usize = 7;
const C_CHANGED_SLOTS: usize = 8;
const C_GUARDS: usize = 9;
const COUNTERS: usize = 10;

/// One counter to a cache line: the render threads and the workers count.
#[repr(align(64))]
struct Counter(AtomicU64);
static COUNTS: [Counter; COUNTERS] = [const { Counter(AtomicU64::new(0)) }; COUNTERS];

#[inline]
fn count(which: usize, by: u64) {
    COUNTS[which].0.fetch_add(by, Relaxed);
}

/// A fill went into a stream (a `FILL` op written).
pub(crate) fn put() {
    count(C_PUT, 1);
}

/// A bind took the read lock of a persistent table.
pub(crate) fn guarded() {
    count(C_GUARDS, 1);
}

/// The counters since the last line, as text.
fn text(c: &[u64; COUNTERS]) -> String {
    format!(
        "fills held back on the title's thread {}, written into a stream {}, made by a worker {}, made at once for \
         a displaced fill {} and for a table past {MAX_SLOTS} slots {}, unreadable ops {}; with \
         LARP_NATIVE_DEFER_CHECK: {} compared, {} of them with a changed page ({} slots); read locks taken for \
         persistent tables at a bind {}",
        c[C_HELD], c[C_PUT], c[C_RAN], c[C_DISPLACED], c[C_TOO_BIG], c[C_BAD], c[C_CHECKED], c[C_CHANGED],
        c[C_CHANGED_SLOTS], c[C_GUARDS]
    )
}

/// The line, every 300 frames (`crate::draw::native::frame`); nothing with the
/// switch off.
pub(crate) fn line(frame: u64) {
    if !enabled() || frame % 300 != 0 {
        return;
    }
    let c = std::array::from_fn(|i| COUNTS[i].0.swap(0, Relaxed));
    tracing::info!("native defer frame {frame}, in 300 frames: {}", text(&c));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switches_are_off_unless_asked_and_the_steps_can_be_told_apart() {
        assert_eq!(parse_flags(None, None, None), Flags::default());
        assert_eq!(parse_flags(Some("0"), Some("1"), Some("1")), Flags::default());
        assert_eq!(parse_flags(Some("true"), None, None), Flags::default());
        assert_eq!(parse_flags(Some(" 1 "), None, None), Flags { binds: true, fills: true, check: false });
        assert_eq!(parse_flags(Some("1"), Some("0"), None), Flags { binds: true, fills: false, check: false });
        assert_eq!(parse_flags(Some("1"), Some("1"), Some("1")), Flags { binds: true, fills: true, check: true });
        // The check alone does nothing.
        assert_eq!(parse_flags(None, None, Some("1")), Flags::default());
    }

    #[test]
    fn a_held_fill_is_taken_once_by_the_bind_of_that_table_and_layout() {
        let mut p = Pending::default();
        assert!(!p.take(0x1000, 0x20));
        assert_eq!(p.hold(0x1000, 0x20), None);
        // Another table, or the same table with another layout, is not it.
        assert!(!p.take(0x2000, 0x20));
        assert!(!p.take(0x1000, 0x30));
        assert!(p.take(0x1000, 0x20));
        assert!(!p.take(0x1000, 0x20), "taken once");
    }

    #[test]
    fn a_fill_with_no_bind_is_given_back_when_the_next_one_is_held() {
        let mut p = Pending::default();
        assert_eq!(p.hold(0x1000, 0x20), None);
        assert_eq!(p.hold(0x2000, 0x40), Some((0x1000, 0x20)));
        assert!(!p.take(0x1000, 0x20), "the displaced fill is the caller's now");
        assert!(p.take(0x2000, 0x40));
    }

    #[test]
    fn the_op_words_round_trip_a_snapshot_of_any_size() {
        for slots in [0u32, 1, 2, 5, 63, 64] {
            let record = |k: u32| [0x4c52_0000 + k, k * 7 + 1, 0xdead_0000 | k];
            let bytes = snapshot(slots, record);
            assert_eq!(bytes.len(), slots as usize * RECORD_BYTES);
            let w = words(0x1234_5678_9abc, 0x77, &bytes);
            let view = FillView::parse(&w).unwrap();
            assert_eq!((view.table, view.layout, view.slots), (0x1234_5678_9abc, 0x77, slots));
            for k in 0..slots {
                assert_eq!(view.record(k), record(k), "slot {k} of {slots}");
            }
            assert_eq!(changed(&view, record), 0);
        }
    }

    #[test]
    fn the_snapshot_is_cut_at_the_most_slots_and_short_words_are_refused() {
        assert_eq!(snapshot(1000, |_| [1, 2, 3]).len(), MAX_SLOTS as usize * RECORD_BYTES);
        assert!(FillView::parse(&[]).is_none());
        assert!(FillView::parse(&[1, 2]).is_none());
        // Says 2 slots (24 bytes, 3 words) and holds 2 words.
        assert!(FillView::parse(&[1, 2, 2, 0, 0]).is_none());
        assert!(FillView::parse(&[1, 2, 2, 0, 0, 0]).is_some());
        // More slots than a fill is deferred for.
        assert!(FillView::parse(&[1, 2, u64::from(MAX_SLOTS) + 1]).is_none());
        // No snapshot at all (the check is off).
        let none = FillView::parse(&[9, 8, 0]).unwrap();
        assert_eq!((none.table, none.layout, none.slots), (9, 8, 0));
        assert_eq!(changed(&none, |_| unreachable!()), 0);
    }

    #[test]
    fn a_rewritten_page_is_counted_slot_by_slot() {
        let was = |k: u32| [0x4c52_0000, k, 1];
        let w = words(0x40, 0x50, &snapshot(6, was));
        let view = FillView::parse(&w).unwrap();
        assert_eq!(changed(&view, was), 0);
        let now = |k: u32| if k == 2 || k == 5 { [0x4c52_0000, k, 2] } else { was(k) };
        assert_eq!(changed(&view, now), 2);
        assert_eq!(changed(&view, |_| [0; 3]), 6);
    }

    #[test]
    fn the_counters_text_names_every_counter_once() {
        let c: [u64; COUNTERS] = std::array::from_fn(|i| 1000 + i as u64);
        let t = text(&c);
        for i in 0..COUNTERS {
            assert_eq!(t.matches(&(1000 + i as u64).to_string()).count(), 1, "counter {i}: {t}");
        }
    }
}
