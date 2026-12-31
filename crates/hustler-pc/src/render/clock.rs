// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The card's time of our lists, by what they do (`LARP_PC_RENDER_TIMES`: 1 by programs of dispatches and by targets of draws, 2 by programs of
//! draws too; without it there is no clock, and nothing of it is done). `1/10`: in every tenth stretch between two reports only, so that somebody can
//! play meanwhile: the timestamps cost some of what they measure. `LARP_PC_RENDER_TIMES_NAMED=<n>`: so many kinds are named. 3: no time is taken; the
//! names go into the lists, for a tool that shows what the card does with their work.
//!
//! A list takes a timestamp of the card's wherever the kind of its work changes, and one at its end. When the card is through with it
//! ([`super::submit`] knows), the time between two of them is added to what the work was. Nothing waits for a timestamp. Work of two kinds that
//! overlaps on the card counts for the later one, and a queue's time holds whatever the other queue's work took from it.
//!
//! No kind has the time in which a queue does nothing: between the end of a list and the beginning of the next. That is told of by the work on either side
//! of it. (Lists without a clock lie in such gaps too: the picture's way to the window, and what is beyond [`LISTS`].)
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use super::recorder::Open;
use crate::d3d::err;

/// Timestamps of a list at most: what comes behind the last but one counts for the kind before.
const MARKS: usize = 64;
/// Lists that have some, by their number.
const LISTS: usize = 2048;
/// Kinds a report names, on the graphics queue and on the compute queue.
const NAMED: [usize; 2] = [36, 14];
/// Gaps between lists it names, by the work before and behind them.
const GAPS: usize = 8;

/// The end of a list: what goes back to its layout between lists.
pub(crate) const HOME: u64 = 1;
pub(crate) const COPIES: u64 = 2;
/// (6 is the upscaler's, on another branch)
pub(crate) const ROWS: u64 = 7;
pub(crate) const CLEARS: u64 = 3;
pub(crate) const ASIDE: u64 = 4;
pub(crate) const STRUCTURES: u64 = 5;
pub(crate) const UPSCALER: u64 = 6;

pub(crate) struct Clock {
    heap: ID3D12QueryHeap,
    answers: ID3D12Resource,
    /// The answers, for the processor.
    seen: usize,
    /// Ticks of a millisecond.
    rate: f64,
    /// Names in place of timestamps.
    names_only: bool,
    sums: Mutex<Sums>,
    names: Mutex<HashMap<u64, String>>,
}

/// Since the last report.
#[derive(Default)]
struct Sums {
    frames: u64,
    queues: [Queue; 2],
    /// Ticks and stretches of a kind, by queue.
    kinds: HashMap<(usize, u64), (u64, u64)>,
    /// Ticks and gaps between two lists, by queue and the kinds of work before and behind.
    gaps: HashMap<(usize, u64, u64), (u64, u64)>,
    /// Lists beyond [`LISTS`].
    without: u64,
}

#[derive(Default, Clone, Copy)]
struct Queue {
    first: u64,
    last: u64,
    busy: u64,
    lists: u64,
    /// The work at the end of the last list.
    ended: u64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Sums {
    /// A list that ran on `queue`: when each of its kinds of work began, and the end.
    fn count(&mut self, queue: usize, at: &[u64], marks: &[u64]) {
        for (i, &kind) in marks.iter().enumerate() {
            let k = self.kinds.entry((queue, kind)).or_default();
            k.0 += at[i + 1].saturating_sub(at[i]);
            k.1 += 1;
        }
        let q = &mut self.queues[queue];
        let (from, to) = (at[0], at[marks.len()]);
        if q.lists == 0 {
            (q.first, q.last) = (from, from);
        }
        if from > q.last {
            let gap = self.gaps.entry((queue, q.ended, marks[0])).or_default();
            gap.0 += from - q.last;
            gap.1 += 1;
        }
        q.lists += 1;
        q.busy += to.saturating_sub(from.max(q.last));
        q.last = q.last.max(to);
        q.ended = marks[marks.len() - 1];
    }
}

impl Clock {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Clock, String> {
        let count = (MARKS * LISTS) as u32;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = super::space::buffer_desc(u64::from(count) * 8, D3D12_RESOURCE_FLAG_NONE);
        // SAFETY: plain creations; the descriptions live for the calls. The buffer stays mapped as long as it lives.
        unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).map_err(err("a queue to ask"))?;
            let rate = queue.GetTimestampFrequency().map_err(err("the card's clock"))? as f64 / 1000.0;
            let mut marks: Option<ID3D12QueryHeap> = None;
            let of = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: count, NodeMask: 0 };
            device.CreateQueryHeap(&of, &mut marks).map_err(err("timestamps"))?;
            let mut answers: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut answers)
                .map_err(err("room for timestamps"))?;
            let (heap, answers) = (marks.ok_or("no timestamps")?, answers.ok_or("no room for timestamps")?);
            let mut seen = std::ptr::null_mut();
            answers.Map(0, None, Some(&mut seen)).map_err(err("timestamps for the processor"))?;
            Ok(Clock { heap, answers, seen: seen as usize, rate, names_only: wanted() == 3, sums: Mutex::default(), names: Mutex::default() })
        }
    }

    /// What is recorded from here on is work of this kind; `name` says what that is, the first time. What goes beside the drawing is told apart by the engine's
    /// job as well.
    pub(crate) fn mark(&self, open: &mut Open, kind: u64, name: impl FnOnce() -> String) {
        if self.names_only {
            return self.write_name(open, kind, name);
        }
        let job = if open.beside { crate::engine::order::job() } else { 0 };
        let kind = kind ^ (job as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let name = || if job == 0 { name() } else { format!("{} in +{job:x}", name()) };
        if open.number >= LISTS || open.marks.len() >= MARKS - 1 || open.marks.last() == Some(&kind) {
            return;
        }
        // SAFETY: a list that is open; a place of its own in the heap.
        unsafe { open.list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, (open.number * MARKS + open.marks.len()) as u32) };
        open.marks.push(kind);
        lock(&self.names).entry(kind).or_insert_with(name);
    }

    /// The name goes into the list, in place of the one before, and all names of a list stand within that of the engine's job.
    fn write_name(&self, open: &mut Open, kind: u64, name: impl FnOnce() -> String) {
        /// The words are bytes with a nought behind them.
        const BYTES: u32 = 1;
        if open.marks.last() == Some(&kind) {
            return;
        }
        let begin = |text: &str| {
            let text: Vec<u8> = text.bytes().chain([0]).collect();
            // SAFETY: a list that is open; the text lives for the call, which copies it.
            unsafe { open.list.BeginEvent(BYTES, Some(text.as_ptr().cast()), text.len() as u32) };
        };
        if open.marks.is_empty() {
            begin(&format!("job +{:x}", crate::engine::order::job()));
        } else {
            // SAFETY: as above; one has begun.
            unsafe { open.list.EndEvent() };
        }
        begin(lock(&self.names).entry(kind).or_insert_with(name));
        open.marks = vec![kind];
    }

    /// The list is closed next.
    pub(crate) fn close(&self, open: &mut Open) {
        if open.marks.is_empty() {
            return;
        }
        if self.names_only {
            // SAFETY: a list that is open, in which two have begun.
            (0..2).for_each(|_| unsafe { open.list.EndEvent() });
            open.marks.clear();
            return;
        }
        let first = (open.number * MARKS) as u32;
        let count = open.marks.len() as u32;
        // SAFETY: as above; the answers have a place for each.
        unsafe {
            open.list.EndQuery(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, first + count);
            open.list.ResolveQueryData(&self.heap, D3D12_QUERY_TYPE_TIMESTAMP, first, count + 1, &self.answers, u64::from(first) * 8);
        }
    }

    /// The card is through with list `number`, which ran on `queue` behind those that were told of before.
    pub(crate) fn landed(&self, queue: usize, number: usize, marks: &[u64]) {
        let mut s = lock(&self.sums);
        if number >= LISTS || marks.is_empty() {
            s.without += u64::from(!RESTS.load(Relaxed));
            return;
        }
        // SAFETY: the answers of this list, which the card has written: its list is through, and is not used again before this call is.
        let at = unsafe { std::slice::from_raw_parts((self.seen as *const u64).add(number * MARKS), marks.len() + 1) };
        s.count(queue, at, marks);
    }

    pub(crate) fn frame(&self) {
        lock(&self.sums).frames += 1;
    }

    /// The time since the last report, per frame.
    pub(crate) fn line(&self) -> String {
        let s = std::mem::take(&mut *lock(&self.sums));
        let names = lock(&self.names);
        let frames = s.frames.max(1) as f64;
        let ms = |ticks: u64| ticks as f64 / self.rate / frames;
        let name = |kind: &u64| names.get(kind).map_or("?", |n| n.as_str());
        let mut text = format!("the card's time per frame over {} frames ({} lists had no clock):", s.frames, s.without);
        for (n, q) in s.queues.iter().enumerate() {
            let mut kinds: Vec<(u64, u64, u64)> = s.kinds.iter().filter(|((of, _), _)| *of == n).map(|((_, k), (t, c))| (*t, *c, *k)).collect();
            kinds.sort_by_key(|k| std::cmp::Reverse(k.0));
            let shown = kinds.len().min(named(n));
            text.push_str(&format!(
                " the {} queue worked {:.2} ms of {:.2} in {:.0} lists, {:.2} ms of it in {} kinds more than these:",
                ["graphics", "compute"][n],
                ms(q.busy),
                ms(q.last - q.first),
                q.lists as f64 / frames,
                ms(kinds[shown..].iter().map(|k| k.0).sum()),
                kinds.len() - shown,
            ));
            for (ticks, count, kind) in &kinds[..shown] {
                text.push_str(&format!(" | {:.3} ms ({:.1}x) {}", ms(*ticks), *count as f64 / frames, name(kind)));
            }
            let mut gaps: Vec<_> = s.gaps.iter().filter(|((of, ..), _)| *of == n).map(|((_, a, b), (t, c))| (*t, *c, *a, *b)).collect();
            gaps.sort_by_key(|g| std::cmp::Reverse(g.0));
            let all = gaps.iter().fold((0, 0), |(t, c), g| (t + g.0, c + g.1));
            text.push_str(&format!(" || nothing of these lists for {:.3} ms ({:.1}x) between two of them:", ms(all.0), all.1 as f64 / frames));
            for (ticks, count, a, b) in gaps.iter().take(GAPS) {
                text.push_str(&format!(" | {:.3} ms ({:.1}x) from {} to {}", ms(*ticks), *count as f64 / frames, name(a), name(b)));
            }
            text.push(';');
        }
        text
    }
}

// SAFETY: D3D12 objects are free-threaded; a list's place among the answers is its own.
unsafe impl Send for Clock {}
// SAFETY: as above.
unsafe impl Sync for Clock {}

static CLOCK: OnceLock<Option<Clock>> = OnceLock::new();
/// How many reports there were, and whether nothing is measured until the next one.
static REPORTS: AtomicU32 = AtomicU32::new(0);
static RESTS: AtomicBool = AtomicBool::new(false);

/// What `LARP_PC_RENDER_TIMES` asks for: how much is told apart, and that in one of so many stretches.
fn asked(said: &str) -> (u32, u32) {
    let (what, of) = said.split_once('/').unwrap_or((said, "1"));
    (what.trim().parse().unwrap_or(0), of.trim().parse().unwrap_or(1).max(1))
}

fn setting() -> (u32, u32) {
    static SETTING: OnceLock<(u32, u32)> = OnceLock::new();
    *SETTING.get_or_init(|| std::env::var("LARP_PC_RENDER_TIMES").map_or((0, 1), |said| asked(&said)))
}

/// 0: no clock is wanted.
pub(crate) fn wanted() -> u32 {
    setting().0
}

/// The time per frame since the last report, if it was taken. It is time for one.
pub(crate) fn report() -> Option<String> {
    let clock = there().filter(|clock| !clock.names_only)?;
    let line = running().map(Clock::line);
    let rests = (REPORTS.fetch_add(1, Relaxed) + 1) % setting().1 != 0;
    if RESTS.swap(rests, Relaxed) && !rests {
        // (What came in late from the stretch before the rest.)
        clock.line();
    }
    line
}

/// Kinds a report names of a queue.
fn named(queue: usize) -> usize {
    static ALL: OnceLock<Option<usize>> = OnceLock::new();
    ALL.get_or_init(|| std::env::var("LARP_PC_RENDER_TIMES_NAMED").ok()?.trim().parse().ok()).unwrap_or(NAMED[queue])
}

/// Starts the clock, if one is wanted.
pub(crate) fn start(device: &ID3D12Device) {
    CLOCK.get_or_init(|| {
        if wanted() == 0 {
            return None;
        }
        Clock::new(device).inspect_err(|why| tracing::warn!(why, "PC renderer: no clock of the card's")).ok()
    });
}

/// The clock, if there is one: for a list that has marks already.
#[inline]
pub(crate) fn there() -> Option<&'static Clock> {
    CLOCK.get()?.as_ref()
}

/// The clock, if it runs now.
#[inline]
pub(crate) fn running() -> Option<&'static Clock> {
    there().filter(|_| !RESTS.load(Relaxed))
}

#[cfg(test)]
mod tests {
    use super::super::testgpu::Gpu;
    use super::*;
    use windows::core::Interface;

    #[test]
    fn names_go_into_a_list_in_place_of_timestamps() {
        let Some(gpu) = Gpu::get() else { return };
        let clock = Clock { names_only: true, ..Clock::new(&gpu.device).expect("a clock") };
        gpu.run(|list| {
            let mut open = Open { list: list.cast().unwrap(), number: 5, name: 0, beside: false, marks: Vec::new(), crumbs: Vec::new(), holds: Vec::new(), lives: Vec::new(), kept_buffers: Vec::new() };
            clock.close(&mut open);
            clock.mark(&mut open, 11, || "a kind".into());
            clock.mark(&mut open, 11, || unreachable!("it is the same kind"));
            clock.mark(&mut open, 12, || "another".into());
            clock.mark(&mut open, 11, || unreachable!("its name is known"));
            assert_eq!(open.marks, [11]);
            clock.close(&mut open);
            assert!(open.marks.is_empty(), "nobody asks for its time");
        });
        assert_eq!(lock(&clock.names).len(), 2);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// Two kinds with a name of their own each keep it, whichever comes first.
    #[test]
    fn copies_and_rows_are_told_apart() {
        let all = [HOME, COPIES, CLEARS, ASIDE, STRUCTURES, ROWS];
        assert_eq!(all.iter().collect::<std::collections::HashSet<_>>().len(), all.len());
    }

    /// What lies between the end of a list and the beginning of the next on the same queue is a gap, by the work on either side. Lists that overlap have none,
    /// and neither has what comes before the first.
    #[test]
    fn the_time_between_two_lists_is_told_by_the_work_around_it() {
        let mut s = Sums::default();
        s.count(0, &[100, 110, 130], &[11, 12]);
        s.count(1, &[90, 300], &[21]);
        s.count(0, &[135, 140], &[11]);
        s.count(0, &[138, 160], &[13]);
        s.count(0, &[167, 170, 175], &[11, 12]);
        s.count(0, &[180, 181], &[11]);
        let mut gaps: Vec<_> = s.gaps.iter().map(|(k, v)| (*k, *v)).collect();
        gaps.sort_unstable();
        assert_eq!(gaps, [((0, 12, 11), (5 + 5, 2)), ((0, 13, 11), (7, 1))]);
        let q = s.queues[0];
        assert_eq!(q.busy + 17, q.last - q.first, "a queue works or stands still");
        assert_eq!((s.kinds[&(0, 11)], s.kinds[&(0, 12)], s.kinds[&(0, 13)]), ((10 + 5 + 3 + 1, 4), (20 + 5, 2), (22, 1)));
    }

    #[test]
    fn what_can_be_asked_for() {
        assert_eq!(["1", " 2 ", "1/10", "2 / 5", "1/0", "1/x", "no", ""].map(asked), [(1, 1), (2, 1), (1, 10), (2, 5), (1, 1), (1, 1), (0, 1), (0, 1)]);
    }

    /// Lists with work of two kinds: each has its time, the queue's is no more than from the first list's beginning to the last one's end, and a report
    /// begins anew.
    #[test]
    fn a_list_says_how_long_the_card_took_for_each_kind_of_work() {
        let Some(gpu) = Gpu::get() else { return };
        let clock = Clock::new(&gpu.device).expect("a clock");
        let bytes = 32 << 20;
        let made = |n: u8| super::super::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes, [D3D12_RESOURCE_FLAG_NONE; 2][usize::from(n)]);
        let (from, to) = (made(0), made(1));
        for number in [3usize, 7] {
            let mut marks = Vec::new();
            gpu.run(|list| {
                let mut open = Open { list: list.cast().unwrap(), number, name: 0, beside: false, marks: Vec::new(), crumbs: Vec::new(), holds: Vec::new(), lives: Vec::new(), kept_buffers: Vec::new() };
                clock.mark(&mut open, 11, || "a large copy".into());
                // SAFETY: buffers of this size; nobody else uses them.
                unsafe { open.list.CopyBufferRegion(&to, 0, &from, 0, bytes) };
                clock.mark(&mut open, 11, || unreachable!("it is the same kind"));
                clock.mark(&mut open, 12, || "a small one".into());
                // SAFETY: as above.
                unsafe { open.list.CopyBufferRegion(&to, 0, &from, 0, 256) };
                clock.close(&mut open);
                marks = open.marks;
            });
            assert_eq!(marks, [11, 12]);
            clock.landed(0, number, &marks);
        }
        clock.landed(1, LISTS, &[11]);
        (0..2).for_each(|_| clock.frame());
        {
            let s = lock(&clock.sums);
            let (large, small, q) = (s.kinds[&(0, 11)], s.kinds[&(0, 12)], s.queues[0]);
            assert_eq!((large.1, small.1, q.lists, s.without), (2, 2, 2, 1));
            assert!(large.0 > small.0, "{large:?} {small:?}");
            assert!(q.busy >= large.0 && q.busy <= q.last - q.first, "{} of {}", q.busy, q.last - q.first);
        }
        let line = clock.line();
        assert!(line.contains("over 2 frames") && line.contains("a large copy") && line.contains("a small one"), "{line}");
        assert!(line.contains("(0.5x) from a small one to a large copy"), "{line}");
        assert!(clock.line().contains("over 0 frames") && lock(&clock.sums).kinds.is_empty());
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}
