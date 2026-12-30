//! 12-20, hang dump: what the card is waiting on. Every GPU-side wait and
//! signal put on a host queue (and the copy queue) is noted in a ring
//! buffer (relaxed atomics, no lock) with the number of the submission being
//! prepared when it was put. At a card wait that outlives
//! `LARP_CARD_WAIT_BOUND_S` ([`super::cardwait`]), and with `LARP_HANG_DUMP=1`
//! at every 600th frame ([`at_frame`]), [`dump`] says the last 256
//! submissions' waits and signals, the fences' values now, what the title's
//! queues hold, the promise registry, and any wait-for cycle it can see (a
//! wait whose value is signalled only behind a wait of another queue that
//! cannot end before it).
//!
//! Noting is on in diagnostics builds and with `LARP_HANG_DUMP=1`; off, a
//! note is one load of a flag. The dump takes no lock it would have to wait
//! for (`try_lock` everywhere): a lock held by the hung thread leaves its
//! section out, and the dump says so.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::core::Interface;

use super::Host;

/// Notes kept (a power of two is not needed). Each is 48 bytes.
const RING_LEN: usize = 8192;
/// Submissions back from the latest started that the dump covers.
const WINDOW: u64 = 256;

/// Whether waits and signals are noted.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| cfg!(feature = "diagnostics") || demand())
}

/// `LARP_HANG_DUMP=1`: noting on, and a dump every 600th frame.
fn demand() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_HANG_DUMP").is_ok_and(|v| v.trim() == "1"))
}

/// Which fence a note is about. Packed as (code, aux) in the ring.
#[derive(Clone, Copy)]
pub(crate) enum Fence {
    /// Host queue `n`'s own fence ([`Host::fences`]).
    Host(usize),
    Copy,
    Tiles,
    Scatter,
    /// The relay's fetch fence (address).
    Relay(usize),
    /// A promise pool fence (place in the pool).
    Promise(usize),
    /// A texture residency fence (address).
    Residency(usize),
    /// A title fence that is a real one (`LARP_NATIVE_FENCE`; address).
    Title(usize),
}

impl Fence {
    fn pack(self) -> (u8, u64) {
        match self {
            Fence::Host(q) => (0, q as u64),
            Fence::Copy => (1, 0),
            Fence::Tiles => (2, 0),
            Fence::Scatter => (3, 0),
            Fence::Relay(a) => (4, a as u64),
            Fence::Promise(i) => (5, i as u64),
            Fence::Residency(a) => (6, a as u64),
            Fence::Title(a) => (7, a as u64),
        }
    }
}

/// The address of a fence, for the notes that name a fence by it.
pub(crate) fn addr(fence: &windows::Win32::Graphics::Direct3D12::ID3D12Fence) -> usize {
    fence.as_raw() as usize
}

/// Where a wait or signal was put.
#[derive(Clone, Copy)]
pub(crate) enum Site {
    /// [`Host::order`] for a `crate::queues::WHY_` reason.
    Order(usize),
    /// `FENCE_ON_CARD`'s after-wait of a graphics submission (the title's
    /// compute fence value it is behind, [`Host::execute_late`]).
    OnCardAfter,
    /// A present's wait ([`Host::order_for_present`]).
    Present,
    BehindCopies,
    CopiesBehindTiles,
    BeforeHeapCopy,
    WaitPromise,
    BehindFetch,
    /// The residency gate ([`crate::residency::execute`]).
    Residency,
    /// A title queue's wait of a real fence (`LARP_NATIVE_FENCE`).
    TitleWait,
    // Signals:
    Submit,
    ScatterSignal,
    CopySignal,
    TilesSignal,
    RelaySignal,
    PromiseWrite,
    PromiseCpu,
    /// A title queue's signal of a real fence (`LARP_NATIVE_FENCE`).
    TitleSignal,
}

impl Site {
    fn code(self) -> u8 {
        match self {
            Site::Order(why) => why.min(9) as u8,
            Site::OnCardAfter => 9,
            Site::Present => 10,
            Site::BehindCopies => 11,
            Site::CopiesBehindTiles => 12,
            Site::BeforeHeapCopy => 13,
            Site::WaitPromise => 14,
            Site::BehindFetch => 15,
            Site::Residency => 16,
            Site::TitleWait => 17,
            Site::Submit => 20,
            Site::ScatterSignal => 21,
            Site::CopySignal => 22,
            Site::TilesSignal => 23,
            Site::RelaySignal => 24,
            Site::PromiseWrite => 25,
            Site::PromiseCpu => 26,
            Site::TitleSignal => 27,
        }
    }
}

fn site_name(code: u8) -> &'static str {
    match code {
        0 => "order: title value wait (WHY_TITLE)",
        1 => "order: shared with a flight (WHY_SHARED)",
        2 => "order: layer's send (WHY_SEND)",
        3 => "order: untold texture (WHY_UNTOLD)",
        4 => "order: setup list (WHY_SETUP)",
        5 => "order: fetch (WHY_FETCH)",
        9 => "FENCE_ON_CARD after-wait (title_ordered)",
        10 => "present wait",
        11 => "behind_copies",
        12 => "copies_behind_tiles",
        13 => "before_heap_copy",
        14 => "wait_promise",
        15 => "behind_fetch",
        16 => "residency gate",
        17 => "title queue wait of a real fence",
        20 => "submission signal (Host::signal)",
        21 => "heap scatter signal",
        22 => "copy queue signal (signal_copies)",
        23 => "tile mappings signal",
        24 => "relay fetch signal",
        25 => "promise signal behind a flight",
        26 => "promise signal from the CPU",
        27 => "title queue signal of a real fence",
        _ => "?",
    }
}

fn queue_name(code: u8) -> &'static str {
    match code {
        0 | 1 => crate::queues::name(code as usize),
        2 => "copy",
        _ => "CPU",
    }
}

/// The note's queue code for a host queue index.
pub(crate) const COPY_QUEUE: u8 = 2;
/// The note's queue code for a signal put by the CPU.
pub(crate) const CPU: u8 = 3;

fn fence_name(code: u8, aux: u64) -> String {
    match code {
        0 => format!("{} queue fence", crate::queues::name(aux as usize)),
        1 => "copy fence".to_string(),
        2 => "tiles fence".to_string(),
        3 => "scatter fence".to_string(),
        4 => format!("relay fetch fence {aux:#x}"),
        5 => format!("promise fence #{aux}"),
        6 => format!("residency fence {aux:#x}"),
        7 => format!("title fence {aux:#x}"),
        _ => "?".to_string(),
    }
}

struct Slot {
    /// 0 while being written; else the note's number + 1.
    seq: AtomicU64,
    /// kind (0 wait, 1 signal) | queue << 8 | fence code << 16 | site << 24.
    meta: AtomicU64,
    aux: AtomicU64,
    value: AtomicU64,
    /// A wait: the fence's completed value when it was put.
    done: AtomicU64,
    /// The submission being prepared ([`super::started`]).
    started: AtomicU64,
}

static RING: [Slot; RING_LEN] = [const {
    Slot {
        seq: AtomicU64::new(0),
        meta: AtomicU64::new(0),
        aux: AtomicU64::new(0),
        value: AtomicU64::new(0),
        done: AtomicU64::new(0),
        started: AtomicU64::new(0),
    }
}; RING_LEN];
static NEXT: AtomicU64 = AtomicU64::new(0);

fn put(kind: u64, queue: u8, fence: Fence, value: u64, done: u64, site: Site) {
    let (code, aux) = fence.pack();
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let slot = &RING[(n % RING_LEN as u64) as usize];
    slot.seq.store(0, Ordering::Relaxed);
    slot.meta
        .store(kind | u64::from(queue) << 8 | u64::from(code) << 16 | u64::from(site.code()) << 24, Ordering::Relaxed);
    slot.aux.store(aux, Ordering::Relaxed);
    slot.value.store(value, Ordering::Relaxed);
    slot.done.store(done, Ordering::Relaxed);
    slot.started.store(super::started(), Ordering::Relaxed);
    slot.seq.store(n + 1, Ordering::Release);
}

/// A wait put on `queue` (a host queue index, or [`COPY_QUEUE`]) for `fence`
/// to reach `value`. `completed` reads the fence's completed value (only
/// called when noting is on). Note it just before the `Wait` call.
pub(crate) fn wait(queue: u8, fence: Fence, value: u64, site: Site, completed: impl FnOnce() -> u64) {
    if on() {
        put(0, queue, fence, value, completed(), site);
    }
}

/// A signal of `fence` at `value` put on `queue` (or [`CPU`]).
pub(crate) fn signal(queue: u8, fence: Fence, value: u64, site: Site) {
    if on() {
        put(1, queue, fence, value, 0, site);
    }
}

/// The host queue code of a raw queue the residency gate was given.
pub(crate) fn queue_of(host: &Host, queue: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue) -> u8 {
    let raw = queue.as_raw();
    if raw == host.queues[0].as_raw() {
        0
    } else if raw == host.queues[1].as_raw() {
        1
    } else if raw == host.copy_queue.as_raw() {
        COPY_QUEUE
    } else {
        CPU
    }
}

struct Note {
    seq: u64,
    wait: bool,
    queue: u8,
    code: u8,
    site: u8,
    aux: u64,
    value: u64,
    done: u64,
    started: u64,
}

/// The notes of the window, oldest first (a note being rewritten while it is
/// read is left out).
fn notes(from_started: u64) -> Vec<Note> {
    let mut out = Vec::new();
    for slot in RING.iter() {
        let seq = slot.seq.load(Ordering::Acquire);
        if seq == 0 {
            continue;
        }
        let meta = slot.meta.load(Ordering::Relaxed);
        let note = Note {
            seq,
            wait: meta & 0xff == 0,
            queue: (meta >> 8) as u8,
            code: (meta >> 16) as u8,
            site: (meta >> 24) as u8,
            aux: slot.aux.load(Ordering::Relaxed),
            value: slot.value.load(Ordering::Relaxed),
            done: slot.done.load(Ordering::Relaxed),
            started: slot.started.load(Ordering::Relaxed),
        };
        if slot.seq.load(Ordering::Acquire) == seq && note.started >= from_started {
            out.push(note);
        }
    }
    out.sort_by_key(|n| n.seq);
    out
}

/// The fence's completed value now, for the fences that can be read here.
fn now(host: &Host, code: u8, aux: u64) -> Option<u64> {
    // SAFETY: plain queries of live fences.
    unsafe {
        match code {
            0 => host.fences.get(aux as usize).map(|f| f.GetCompletedValue()),
            1 => Some(host.copy_fence.GetCompletedValue()),
            2 => Some(host.tiles_fence.GetCompletedValue()),
            _ => None,
        }
    }
}

/// The frame of the last [`at_frame`] dump (one dump per frame).
static LAST_FRAME: AtomicU64 = AtomicU64::new(0);

/// `LARP_HANG_DUMP=1`: the dump at every 600th frame (called at a present).
pub(super) fn at_frame(host: &Host, frame: u64) {
    if demand() && frame != 0 && frame % 600 == 0 && LAST_FRAME.swap(frame, Ordering::Relaxed) != frame {
        dump(host, &format!("LARP_HANG_DUMP, frame {frame}"));
    }
}

fn say(line: String) {
    tracing::warn!("hang dump: {line}");
}

/// Says everything the module docs list as warnings, headed by `why`.
pub(crate) fn dump(host: &Host, why: &str) {
    say(format!("=== {why} ==="));
    let started = super::started();
    let from = started.saturating_sub(WINDOW);
    say(format!(
        "submissions started {started}, finished {}; notes made {} (noting {}); window: submissions {from}..={started}",
        super::finished(),
        NEXT.load(Ordering::Relaxed),
        if on() { "on" } else { "OFF: set LARP_HANG_DUMP=1" }
    ));

    // Per queue: last submitted and finished (fence values), what each was told to wait for.
    // SAFETY: plain queries of live fences.
    unsafe {
        for q in 0..2 {
            say(format!(
                "{} queue: last signalled {}, fence completed {}, title order floor {}",
                crate::queues::name(q),
                host.signalled[q].load(Ordering::Acquire),
                host.fences[q].GetCompletedValue(),
                host.ordered[q].load(Ordering::Relaxed),
            ));
        }
        say(format!(
            "copy queue: last signalled {}, fence completed {}; tiles fence: signalled {}, completed {}, copy queue waited {}",
            host.copy_sent.load(Ordering::Acquire),
            host.copy_fence.GetCompletedValue(),
            host.tiles_sent.load(Ordering::Relaxed),
            host.tiles_fence.GetCompletedValue(),
            host.tiles_waited.load(Ordering::Relaxed),
        ));
    }
    match host.waited.try_lock() {
        Ok(w) => say(format!("waited (other queue's fence value each queue was told to wait for): graphics {}, compute {}", w[0], w[1])),
        Err(_) => say("waited: locked".to_string()),
    }
    match host.copy_waited.try_lock() {
        Ok(w) => say(format!("copy fence value each host queue was told to wait for: graphics {}, compute {}", w[0], w[1])),
        Err(_) => say("copy_waited: locked".to_string()),
    }
    match super::LINE.try_lock() {
        Ok(line) => {
            let flights = super::flights_of(&line);
            for q in 0..2 {
                let mine: Vec<u64> = flights.iter().filter(|f| f.queue == q).map(|f| f.number).collect();
                say(format!(
                    "{} queue: {} flights unfinished in the line, submissions {:?}..{:?}",
                    crate::queues::name(q),
                    mine.len(),
                    mine.first(),
                    mine.last()
                ));
            }
        }
        Err(_) => say("the line of flights is locked".to_string()),
    }

    // What the title's queues hold.
    for line in crate::queue::dump_held() {
        say(line);
    }
    // The promise registry.
    for line in crate::promise::dump_lines() {
        say(line);
    }

    // The notes.
    let notes = notes(from);
    say(format!("{} waits and signals noted in the window, oldest first:", notes.len()));
    for n in &notes {
        let name = fence_name(n.code, n.aux);
        if n.wait {
            let nowv = now(host, n.code, n.aux);
            let state = match nowv {
                Some(c) if c >= n.value => "met now".to_string(),
                Some(c) => format!("NOT MET (completed now {c})"),
                None => "now unknown".to_string(),
            };
            say(format!(
                "#{} sub {} WAIT on {} queue: {name} >= {} (completed when put {}; {state}) at {}",
                n.seq,
                n.started,
                queue_name(n.queue),
                n.value,
                n.done,
                site_name(n.site)
            ));
        } else {
            say(format!(
                "#{} sub {} SIGNAL on {} queue: {name} = {} at {}",
                n.seq,
                n.started,
                queue_name(n.queue),
                n.value,
                site_name(n.site)
            ));
        }
    }
    cycles(host, &notes);
    say("=== end of dump ===".to_string());
}

/// The waits not met now whose fence can be read, each with the queue that
/// signals it (the first signal noted at or above the value) and the waits
/// still unmet that were put on that queue before that signal. A wait that
/// reaches itself through these is a cycle; a wait whose value no queue
/// signalled in the window (or never: above what was signalled at all) is
/// named too.
fn cycles(host: &Host, notes: &[Note]) {
    let pending: Vec<usize> = (0..notes.len())
        .filter(|&i| {
            let n = &notes[i];
            n.wait && now(host, n.code, n.aux).is_some_and(|c| c < n.value)
        })
        .collect();
    say(format!("{} waits not met now (fences that can be read here):", pending.len()));
    // For each pending wait: the signal that would end it.
    let mut edges: Vec<Vec<usize>> = vec![Vec::new(); notes.len()];
    for &i in &pending {
        let w = &notes[i];
        let signal = notes
            .iter()
            .filter(|s| !s.wait && s.code == w.code && s.aux == w.aux && s.value >= w.value)
            .min_by_key(|s| (s.value, s.seq));
        let last = match w.code {
            0 => Some(host.signalled[w.aux as usize % 2].load(Ordering::Acquire)),
            1 => Some(host.copy_sent.load(Ordering::Acquire)),
            2 => Some(host.tiles_sent.load(Ordering::Relaxed)),
            _ => None,
        };
        let head = format!(
            "{} queue waits {} >= {} (put #{}, sub {}, {})",
            queue_name(w.queue),
            fence_name(w.code, w.aux),
            w.value,
            w.seq,
            w.started,
            site_name(w.site)
        );
        match signal {
            None => {
                let never = last.is_some_and(|l| w.value > l);
                say(format!(
                    "{head}: NO SIGNAL noted at or above {} in the window{}",
                    w.value,
                    if never { "; the value is above everything ever signalled on it" } else { " (signalled before the window, or not yet put)" }
                ));
            }
            Some(s) => {
                // Unmet waits on the signalling queue put before that signal.
                let behind: Vec<usize> = pending
                    .iter()
                    .copied()
                    .filter(|&j| notes[j].queue == s.queue && notes[j].seq < s.seq)
                    .collect();
                say(format!(
                    "{head}: signal {} = {} is #{} on the {} queue (sub {}, {}); {} unmet waits on that queue come before it{}",
                    fence_name(s.code, s.aux),
                    s.value,
                    s.seq,
                    queue_name(s.queue),
                    s.started,
                    site_name(s.site),
                    behind.len(),
                    behind.iter().take(4).map(|&j| format!(" [#{}]", notes[j].seq)).collect::<String>()
                ));
                edges[i] = behind;
            }
        }
    }
    // A cycle: depth-first over the waits, 0 new, 1 on the path, 2 done.
    let mut color = vec![0u8; notes.len()];
    let mut found = 0;
    for &start in &pending {
        if color[start] != 0 || found >= 5 {
            continue;
        }
        let mut path: Vec<usize> = Vec::new();
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        color[start] = 1;
        path.push(start);
        while let Some(&(node, next)) = stack.last() {
            if let Some(&to) = edges[node].get(next) {
                if let Some(top) = stack.last_mut() {
                    top.1 += 1;
                }
                match color[to] {
                    0 => {
                        color[to] = 1;
                        path.push(to);
                        stack.push((to, 0));
                    }
                    1 if found < 5 => {
                        found += 1;
                        let at = path.iter().position(|&p| p == to).unwrap_or(0);
                        let ring: Vec<String> = path[at..]
                            .iter()
                            .map(|&p| format!("#{} ({} queue waits {} >= {})", notes[p].seq, queue_name(notes[p].queue), fence_name(notes[p].code, notes[p].aux), notes[p].value))
                            .collect();
                        say(format!("WAIT-FOR CYCLE: {} -> back to #{}", ring.join(" -> "), notes[to].seq));
                    }
                    _ => {}
                }
            } else {
                color[node] = 2;
                path.pop();
                stack.pop();
            }
        }
    }
    if found == 0 {
        say("no wait-for cycle among the noted waits (a wait with no signal noted, or one behind a title fence/CPU, is not a cycle: see above)".to_string());
    }
}
