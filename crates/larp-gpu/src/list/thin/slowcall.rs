//! Names the list call that held a translating thread for long. A submission
//! waits for its slowest list, so one such call is a stutter, and the hitch
//! line only says that a list was waited for. Cost: one read of the
//! processor's tick count a call, two clock reads a chunk.

use super::{List, This, recorded_name, trace};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Instant;

/// What counts as long: about 20 ms (the tick count runs at 4.2 GHz on a
/// 7800X3D; on slower clocks the line starts a little later).
const LONG_TICKS: u64 = 84_000_000;
/// Lines one run may write.
const MOST_LINES: u32 = 300;
/// No call yet, or after the last one.
pub(super) const NO_CALL: u64 = u64::MAX;

fn ticks() -> u64 {
    // SAFETY: reads the time stamp counter.
    #[allow(unused_unsafe)]
    unsafe {
        core::arch::x86_64::_rdtsc()
    }
}

/// The calls of one chunk, timed from one to the next.
pub(super) struct Watch {
    began: Instant,
    began_ticks: u64,
    cycles: Option<u64>,
    last: u64,
    op: u64,
    /// `LARP_SUBMIT_TIMES`: each call's ticks are added to its kind ([`kinds`]).
    timed: bool,
}

/// The ticks and calls of each kind of call the workers made, under
/// `LARP_SUBMIT_TIMES` (12-19): what of the translation's time each kind of
/// call took (a draw's includes its descriptor-table lists). Added on each
/// thread and given to these totals every [`KINDS_TOGETHER`] chunks.
pub(super) mod kinds {
    use std::cell::RefCell;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::Instant;

    /// Kinds of call counted: the plain ones and those with data of their own.
    pub(in super::super) const KINDS: usize = 64;
    const KINDS_TOGETHER: u32 = 32;
    static TICKS: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
    static CALLS: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
    /// When the first timed chunk began: the clock and the tick count, which
    /// give the ticks' rate at a report.
    static SINCE: OnceLock<(Instant, u64)> = OnceLock::new();

    struct Local {
        ticks: [u64; KINDS],
        calls: [u64; KINDS],
        chunks: u32,
    }

    thread_local! {
        static LOCAL: RefCell<Local> = const { RefCell::new(Local { ticks: [0; KINDS], calls: [0; KINDS], chunks: 0 }) };
    }

    pub(super) fn begin(now: u64) {
        SINCE.get_or_init(|| (Instant::now(), now));
    }

    #[inline]
    pub(super) fn add(op: u64, ticks: u64) {
        if let Ok(k) = usize::try_from(op)
            && k < KINDS
        {
            LOCAL.with_borrow_mut(|l| {
                l.ticks[k] = l.ticks[k].wrapping_add(ticks);
                l.calls[k] += 1;
            });
        }
    }

    pub(super) fn chunk_done() {
        LOCAL.with_borrow_mut(|l| {
            l.chunks += 1;
            if l.chunks < KINDS_TOGETHER {
                return;
            }
            for k in 0..KINDS {
                if l.calls[k] != 0 {
                    TICKS[k].fetch_add(l.ticks[k], Relaxed);
                    CALLS[k].fetch_add(l.calls[k], Relaxed);
                }
            }
            *l = Local { ticks: [0; KINDS], calls: [0; KINDS], chunks: 0 };
        });
    }

    /// The kinds that took the most, per frame over `frames` frames: the
    /// name, milliseconds and calls of each, at most `most` of them; taken.
    pub(in super::super) fn taken(frames: f64, most: usize, name: impl Fn(u64) -> &'static str) -> Option<String> {
        let (at, t0) = *SINCE.get()?;
        let span = super::ticks().wrapping_sub(t0);
        let ns = at.elapsed().as_nanos() as f64;
        if span == 0 || ns <= 0.0 || !frames.is_finite() || frames <= 0.0 {
            return None;
        }
        let ms_per_tick = ns / 1e6 / span as f64;
        let mut rows: Vec<(u64, u64, u64)> = (0..KINDS)
            .map(|k| (k as u64, TICKS[k].swap(0, Relaxed), CALLS[k].swap(0, Relaxed)))
            .filter(|&(_, _, calls)| calls != 0)
            .collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1));
        let all: f64 = rows.iter().map(|r| r.1 as f64 * ms_per_tick).sum::<f64>() / frames;
        let text: Vec<String> = rows
            .iter()
            .take(most)
            .map(|&(op, ticks, calls)| {
                let ms = ticks as f64 * ms_per_tick;
                format!("{} {:.2} ms ({:.0} calls, {:.2} us a call)", name(op), ms / frames, calls as f64 / frames, ms * 1e3 / calls as f64)
            })
            .collect();
        Some(format!("{all:.2} ms in all: {}", text.join(", ")))
    }
}

/// Milliseconds of `span` ticks, when `ticks` of them took `ms`.
fn as_ms(span: u64, ticks: u64, ms: f64) -> f64 {
    if ticks == 0 { 0.0 } else { span as f64 * ms / ticks as f64 }
}

impl Watch {
    pub(super) fn start() -> Self {
        let cycles = trace::thread_cycles();
        let now = ticks();
        let timed = crate::submitzones::times();
        if timed {
            kinds::begin(now);
        }
        Self { began: Instant::now(), began_ticks: now, cycles, last: now, op: NO_CALL, timed }
    }

    /// Before the call `op` is made on `list`: the one before it has returned.
    /// With [`NO_CALL`] after the last one.
    #[inline]
    pub(super) fn before(&mut self, list: This, op: u64) {
        let now = ticks();
        if self.timed {
            if self.op != NO_CALL {
                kinds::add(self.op, now.wrapping_sub(self.last));
            }
            if op == NO_CALL {
                kinds::chunk_done();
            }
        }
        if now.wrapping_sub(self.last) > LONG_TICKS && self.op != NO_CALL && now > self.last {
            self.report(list, now);
            self.last = ticks();
        } else {
            self.last = now;
        }
        self.op = op;
    }

    #[cold]
    #[inline(never)]
    fn report(&self, list: This, now: u64) {
        static LINES: AtomicU32 = AtomicU32::new(0);
        if LINES.fetch_add(1, Relaxed) >= MOST_LINES {
            return;
        }
        let ms = self.began.elapsed().as_secs_f64() * 1e3;
        let ticks = now.saturating_sub(self.began_ticks);
        let busy = self.cycles.and_then(|before| trace::thread_cycles()?.checked_sub(before));
        let shaders = if list.is_null() {
            None
        } else {
            // SAFETY: a list of ours, which this thread translates; no call
            // on it is running, so its state is free to lock.
            let back = unsafe { &*list.cast::<List>() };
            back.state.lock().unwrap_or_else(|e| e.into_inner()).pipeline_label()
        };
        tracing::info!(
            ms = format_args!("{:.1}", as_ms(now - self.last, ticks, ms)),
            chunk_busy_ms = format_args!("{:.1}", as_ms(busy.unwrap_or(0), ticks, ms)),
            chunk_ms = format_args!("{ms:.1}"),
            call = super::plain_name(self.op).unwrap_or_else(|| recorded_name(self.op)),
            shaders = shaders.as_deref().unwrap_or("none"),
            "list call: one call held its translating thread (busy far below ms: it waited)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_are_scaled_by_the_chunk_they_were_counted_in() {
        assert_eq!(as_ms(50, 100, 20.0), 10.0);
        assert_eq!(as_ms(50, 0, 20.0), 0.0);
    }

    #[test]
    fn every_recorded_name_call_has_a_name() {
        assert_eq!(super::super::plain_name(super::super::Plain::DISPATCH as u64), Some("dispatch"));
        assert_eq!(super::super::plain_name(super::super::RESET), None);
        assert_eq!(recorded_name(super::super::RESET), "reset");
        assert_eq!(recorded_name(super::super::ROOT_VIEW), "root_view");
        assert_eq!(recorded_name(super::super::ROOT_VIEW + 1), "?");
    }

    #[test]
    fn a_short_call_is_not_reported_and_the_next_is_timed_from_it() {
        let mut watch = Watch::start();
        watch.before(std::ptr::null(), super::super::RESET);
        let first = watch.last;
        watch.before(std::ptr::null(), NO_CALL);
        assert!(watch.last >= first);
        assert_eq!(watch.op, NO_CALL);
    }
}
