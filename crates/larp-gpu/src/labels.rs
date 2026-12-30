//! 12-20, `LARP_NATIVE_LABELS=1` (milestone N2, step 2; needs
//! `LARP_NATIVE_FENCE=1`): the memory-value labels the title's queues sync
//! through are real `ID3D12Fence`s too.
//!
//! A label is an address the title writes a value into from a list (the
//! bottom-of-pipe writes) and waits on in another list with a compare that
//! only a rising counter can meet (at least, more than, or equal to). The
//! first write at an address makes its fence (registry keyed by address). A
//! write becomes a Signal of that fence on the host queue that carries the
//! part with the write, behind the part (so never before the work the write
//! stands for). A wait becomes a Wait of the host queue, but only once the
//! signal for its value is out (the same rule as `fence::Native::issued`:
//! a wait for a signal still to come would block every title queue that
//! shares the host queue). Otherwise the wait stays held exactly as before.
//!
//! The word in the title's memory is not touched here: the relay still
//! stores the written value when the flight has landed, so the title never
//! reads a label before the memory it stands for is there.
//!
//! What is left alone, and counted: a compare that is not a counter's, a
//! masked 32-bit wait, a 32-bit counter that wrapped, a label that was
//! written with a lower value (not monotonic), one the CPU wrote (the
//! memory reads below what the relay landed), mixed widths, an address no
//! list wrote, and a wait whose signal is not out yet.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_FENCE_FLAG_NONE, ID3D12CommandQueue, ID3D12Fence};

use crate::list::ValueWait;
use crate::queue::Written;

/// `LARP_NATIVE_LABELS=1` and `LARP_NATIVE_FENCE=1`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !std::env::var("LARP_NATIVE_LABELS").is_ok_and(|v| v.trim() == "1") {
            return false;
        }
        if !crate::fence::native_on() {
            tracing::warn!("LARP_NATIVE_LABELS=1 needs LARP_NATIVE_FENCE=1: the labels stay as before");
            return false;
        }
        tracing::info!("title labels are real D3D12 fences (LARP_NATIVE_LABELS=1)");
        true
    })
}

/// How many labels there may be; an address after that is left alone.
const MOST: usize = 4096;
/// A 32-bit counter written below this after being at or above it has wrapped.
const WRAP_FROM: u64 = 1 << 31;

/// Why a label write or wait is left to the emulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Left {
    /// Not a compare a rising counter meets.
    Compare,
    /// A 32-bit wait with a mask that is not all ones.
    Masked,
    /// A 32-bit counter that wrapped (a wait above what 32 bits hold).
    Wrap,
    /// Written with a value below one already signalled.
    NotMonotonic,
    /// The memory reads below what the relay landed: the CPU wrote it.
    Cpu,
    /// Written or waited with another width than the label's.
    Width,
    /// No list ever wrote the address (or there is no room for it).
    Unknown,
    /// A signal or a wait could not be put on the queue.
    Failed,
}

impl Left {
    fn stat(self) -> usize {
        match self {
            Left::Compare => LEFT_COMPARE,
            Left::Masked => LEFT_MASKED,
            Left::Wrap => LEFT_WRAP,
            Left::NotMonotonic => LEFT_NOT_MONOTONIC,
            Left::Cpu => LEFT_CPU,
            Left::Width => LEFT_WIDTH,
            Left::Unknown => LEFT_UNKNOWN,
            Left::Failed => LEFT_FAILED,
        }
    }
}

/// What a wait needs of its label: the value the label has to reach and the
/// width of its word. Equal is taken as at least (the counter only rises).
fn need(comparison: u32, reference: u64, mask: Option<u32>) -> Result<(u64, usize), Left> {
    let bytes = match mask {
        None => 8,
        // All ones masks nothing.
        Some(u32::MAX) => 4,
        Some(_) => return Err(Left::Masked),
    };
    let value = match comparison {
        3 | 7 => reference,
        5 => reference.checked_add(1).ok_or(Left::Compare)?,
        _ => return Err(Left::Compare),
    };
    if bytes == 4 && value > u64::from(u32::MAX) {
        return Err(Left::Wrap);
    }
    Ok((value, bytes))
}

struct Label<F> {
    real: F,
    bytes: usize,
    /// The highest value a Signal was put on a queue for.
    issued: u64,
    /// The highest value the relay stored in the word.
    landed: u64,
    /// Set once: from then on the label is left to the emulation.
    bad: Option<Left>,
}

/// What a label write came to.
#[derive(Debug, PartialEq, Eq)]
enum Wrote {
    Signalled(u64),
    /// The value the label stands at already: nothing to signal.
    Same,
    Left,
}

/// Why a wait was not made native.
#[derive(Debug, PartialEq, Eq)]
enum Refused {
    /// The label's signal for the value is not out yet.
    Held,
    Left(Left),
}

/// The labels, by address of the word. `F` is the fence ([`ID3D12Fence`]);
/// generic so that the rules can be tested without a device.
struct Registry<F> {
    labels: BTreeMap<usize, Label<F>>,
    /// Waits (queue, address, value) refused once for a signal not out:
    /// counted once each, whatever the number of passes that look at them.
    held: BTreeSet<(usize, usize, u64)>,
}

impl<F: Clone> Registry<F> {
    const fn new() -> Self {
        Self { labels: BTreeMap::new(), held: BTreeSet::new() }
    }

    /// A list's write of `value` (`bytes` wide) at `at` is put on a queue:
    /// `signal` puts the Signal there (whether it did).
    fn written(
        &mut self,
        at: usize,
        value: u64,
        bytes: usize,
        make: impl FnOnce() -> Option<F>,
        signal: impl FnOnce(&F, u64) -> bool,
    ) -> Wrote {
        if !self.labels.contains_key(&at) {
            if self.labels.len() >= MOST {
                return Wrote::Left;
            }
            let Some(real) = make() else { return Wrote::Left };
            self.labels.insert(at, Label { real, bytes, issued: 0, landed: 0, bad: None });
        }
        let label = self.labels.get_mut(&at).expect("the label was just made");
        if label.bad.is_none() {
            if label.bytes != bytes {
                label.bad = Some(Left::Width);
            } else if value < label.issued {
                label.bad = Some(if bytes == 4 && label.issued >= WRAP_FROM && value < WRAP_FROM {
                    Left::Wrap
                } else {
                    Left::NotMonotonic
                });
            }
        }
        if label.bad.is_some() {
            return Wrote::Left;
        }
        if value == label.issued {
            return Wrote::Same;
        }
        if !signal(&label.real, value) {
            label.bad = Some(Left::Failed);
            return Wrote::Left;
        }
        label.issued = value;
        Wrote::Signalled(value)
    }

    /// The relay stored `value` in the word at `at`.
    fn landed(&mut self, at: usize, value: u64, bytes: usize) {
        if let Some(label) = self.labels.get_mut(&at).filter(|l| l.bytes == bytes) {
            label.landed = label.landed.max(value);
        }
    }

    /// A queue's wait for `value` at `at`: the fence to wait on if its
    /// signal is out. `now` reads the word (asked only if it is needed): below
    /// what the relay landed, someone else wrote it.
    fn waits(
        &mut self,
        q: usize,
        at: usize,
        value: u64,
        bytes: usize,
        now: impl FnOnce() -> Option<u64>,
    ) -> Result<F, Refused> {
        let Some(label) = self.labels.get_mut(&at) else { return Err(Refused::Left(Left::Unknown)) };
        if label.bad.is_none() && label.bytes == bytes && now().is_some_and(|n| n < label.landed) {
            label.bad = Some(Left::Cpu);
        }
        if let Some(bad) = label.bad {
            return Err(Refused::Left(bad));
        }
        // (Another width is refused, not held against the label.)
        if label.bytes != bytes {
            return Err(Refused::Left(Left::Width));
        }
        if label.issued < value {
            self.held.insert((q, at, value));
            return Err(Refused::Held);
        }
        Ok(label.real.clone())
    }

    /// The wait was made native: whether it had been held before.
    fn made(&mut self, q: usize, at: usize, value: u64) -> bool {
        self.held.remove(&(q, at, value))
    }

    /// A wait that was not made native has been passed: why it was left.
    fn why(&mut self, q: usize, at: usize, value: u64, bytes: usize) -> Result<(), Left> {
        if self.held.remove(&(q, at, value)) {
            return Ok(());
        }
        Err(match self.labels.get(&at) {
            None => Left::Unknown,
            Some(l) if l.bytes != bytes => Left::Width,
            Some(l) => l.bad.unwrap_or(Left::Failed),
        })
    }
}

static REGISTRY: Mutex<Registry<ID3D12Fence>> = Mutex::new(Registry::new());

fn registry() -> MutexGuard<'static, Registry<ID3D12Fence>> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

// Counts since the last line ([`line`]).
const NATIVE: usize = 0;
const NATIVE_AFTER_HOLD: usize = 1;
const HELD: usize = 2;
const LEFT_COMPARE: usize = 3;
const LEFT_MASKED: usize = 4;
const LEFT_WRAP: usize = 5;
const LEFT_NOT_MONOTONIC: usize = 6;
const LEFT_CPU: usize = 7;
const LEFT_WIDTH: usize = 8;
const LEFT_UNKNOWN: usize = 9;
const LEFT_FAILED: usize = 10;
const SIGNALS: usize = 11;
const SAME: usize = 12;
const WRITES_LEFT: usize = 13;
/// The compares asked, by width: 32 bits (mask all ones) then 64 bits, each
/// equal, at least, more than, other; and the masked ones.
const COMPARES: usize = 14;
const COMPARES_MASKED: usize = COMPARES + 8;
static STATS: [AtomicU64; COMPARES_MASKED + 1] = [const { AtomicU64::new(0) }; COMPARES_MASKED + 1];

fn count(stat: usize) {
    STATS[stat].fetch_add(1, Ordering::Relaxed);
}

/// A list recorded `wait`: which compare and width it is (once per wait).
pub(crate) fn note_compare(wait: &ValueWait) {
    if !on() {
        return;
    }
    let (address, comparison, _, mask) = wait.parts();
    if crate::fence::is_word(address as usize) {
        return;
    }
    let width = match mask {
        None => 1,
        Some(u32::MAX) => 0,
        Some(_) => return count(COMPARES_MASKED),
    };
    let kind = match comparison {
        3 => 0,
        7 => 1,
        5 => 2,
        _ => 3,
    };
    count(COMPARES + width * 4 + kind);
}

/// Read-only, for `pc_interop` (`docs/PC_SUBMISSION.md`): the counters of the
/// emulation's label census as they stand now (plain loads, nothing reset;
/// the emulation resets them itself at its per-frame line). All zero unless
/// `LARP_NATIVE_LABELS=1`.
pub(crate) fn peek_census() -> Census {
    let s = |i: usize| STATS[i].load(Ordering::Relaxed);
    Census {
        native: s(NATIVE),
        after_hold: s(NATIVE_AFTER_HOLD),
        held: s(HELD),
        left: [
            s(LEFT_COMPARE),
            s(LEFT_MASKED),
            s(LEFT_WRAP),
            s(LEFT_NOT_MONOTONIC),
            s(LEFT_CPU),
            s(LEFT_WIDTH),
            s(LEFT_UNKNOWN),
            s(LEFT_FAILED),
        ],
        signals: s(SIGNALS),
        same: s(SAME),
        writes_left: s(WRITES_LEFT),
        compares: std::array::from_fn(|i| s(COMPARES + i)),
        masked: s(COMPARES_MASKED),
    }
}

/// [`peek_census`]: the label census counters (see the constants above).
pub(crate) struct Census {
    pub native: u64,
    pub after_hold: u64,
    pub held: u64,
    /// compare not a counter's, masked, 32-bit wrap, not monotonic, written by
    /// the CPU, other width, no list writes it, queue call failed.
    pub left: [u64; 8],
    pub signals: u64,
    pub same: u64,
    pub writes_left: u64,
    /// 32-bit eq/ge/gt/other, then 64-bit eq/ge/gt/other.
    pub compares: [u64; 8],
    pub masked: u64,
}

/// The wait `wait` of title queue `q` at the front of its held list, for a
/// real label: `put(address, fence, value)` puts the host queue's wait on the
/// card (whether it did). Whether the wait was made native; if not it stays
/// as before.
pub(crate) fn wait(q: usize, wait: &ValueWait, put: impl FnOnce(usize, &ID3D12Fence, u64) -> bool) -> bool {
    let (address, comparison, reference, mask) = wait.parts();
    let at = address as usize;
    // A real fence's word is `fence`'s, not a label.
    if crate::fence::is_word(at) {
        return false;
    }
    let Ok((value, bytes)) = need(comparison, reference, mask) else { return false };
    let Ok(fence) = registry().waits(q, at, value, bytes, || wait.now()) else { return false };
    if !put(at, &fence, value) {
        return false;
    }
    count(NATIVE);
    if registry().made(q, at, value) {
        count(NATIVE_AFTER_HOLD);
    }
    true
}

/// The wait `wait` of queue `q` was passed without being made native (met by
/// memory, by a flight's write, or forced at a present): counted by why.
pub(crate) fn passed(q: usize, wait: &ValueWait) {
    let (address, comparison, reference, mask) = wait.parts();
    let at = address as usize;
    if crate::fence::is_word(at) {
        return;
    }
    match need(comparison, reference, mask) {
        Err(left) => count(left.stat()),
        Ok((value, bytes)) => match registry().why(q, at, value, bytes) {
            Ok(()) => count(HELD),
            Err(left) => count(left.stat()),
        },
    }
}

/// The part just put on host queue `queue` carries these bottom-of-pipe
/// writes `(address, what, bytes, ..)`: each plain value written into a label
/// is signalled on the queue, behind the part. Returns the (address, value)
/// pairs signalled. The caller holds the host's order lock.
pub(crate) fn signal_writes(queue: &ID3D12CommandQueue, writes: &[(usize, Written, usize, u64)]) -> Vec<(usize, u64)> {
    let mut signalled = Vec::new();
    let mut registry = registry();
    for &(at, what, bytes, _) in writes {
        let Written::Value(value) = what else { continue };
        if !matches!(bytes, 4 | 8) || crate::fence::is_word(at) {
            continue;
        }
        // A 32-bit write stores the low four bytes.
        let value = if bytes == 4 { value & u64::from(u32::MAX) } else { value };
        let wrote = registry.written(
            at,
            value,
            bytes,
            || {
                // SAFETY: a plain call on the host device.
                crate::host::host()
                    .and_then(|host| unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok())
            },
            |fence, value| {
                // SAFETY: a host queue and a fence made on the same device.
                match unsafe { crate::queue_port::signal(queue, fence, value) } {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::error!("native labels: a queue could not signal a label ({e})");
                        false
                    }
                }
            },
        );
        match wrote {
            Wrote::Signalled(value) => {
                count(SIGNALS);
                signalled.push((at, value));
            }
            Wrote::Same => count(SAME),
            Wrote::Left => count(WRITES_LEFT),
        }
    }
    signalled
}

/// The relay stored a landed write into the title's memory.
pub(crate) fn landed(at: usize, what: Written, bytes: usize) {
    if !on() {
        return;
    }
    let Written::Value(value) = what else { return };
    let value = if bytes == 4 { value & u64::from(u32::MAX) } else { value };
    registry().landed(at, value, bytes);
}

/// The per-frame line of what is native and what is left to the emulation.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    let left: f64 = s[LEFT_COMPARE..=LEFT_FAILED].iter().sum();
    tracing::info!(
        "native labels (LARP_NATIVE_LABELS), per frame over {frames:.0} frames: label waits made host queue waits {:.1} \
         ({:.1} of them after being held for their signal); held, signal not out, then passed by the emulation {:.1}; \
         left {left:.1} (compare not a counter's {:.1}, masked {:.1}, 32-bit wrap {:.1}, not monotonic {:.1}, written by \
         the CPU {:.1}, other width {:.1}, no list writes it {:.1}, queue call failed {:.1}); label writes made signals \
         {:.1} (same value {:.1}, left {:.1}); compares asked: 32-bit eq/ge/gt/other {:.1}/{:.1}/{:.1}/{:.1}, 64-bit \
         eq/ge/gt/other {:.1}/{:.1}/{:.1}/{:.1}, masked {:.1}",
        s[NATIVE],
        s[NATIVE_AFTER_HOLD],
        s[HELD],
        s[LEFT_COMPARE],
        s[LEFT_MASKED],
        s[LEFT_WRAP],
        s[LEFT_NOT_MONOTONIC],
        s[LEFT_CPU],
        s[LEFT_WIDTH],
        s[LEFT_UNKNOWN],
        s[LEFT_FAILED],
        s[SIGNALS],
        s[SAME],
        s[WRITES_LEFT],
        s[COMPARES],
        s[COMPARES + 1],
        s[COMPARES + 2],
        s[COMPARES + 3],
        s[COMPARES + 4],
        s[COMPARES + 5],
        s[COMPARES + 6],
        s[COMPARES + 7],
        s[COMPARES_MASKED],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrote(r: &mut Registry<u32>, at: usize, value: u64, bytes: usize) -> Wrote {
        r.written(at, value, bytes, || Some(7), |_, _| true)
    }

    #[test]
    fn a_compare_a_counter_meets_is_native_and_the_rest_is_not() {
        assert_eq!(need(7, 5, None), Ok((5, 8)));
        assert_eq!(need(3, 5, None), Ok((5, 8)), "equal is taken as at least");
        assert_eq!(need(5, 5, None), Ok((6, 8)), "more than 5 is at least 6");
        assert_eq!(need(7, 5, Some(u32::MAX)), Ok((5, 4)));
        assert_eq!(need(7, 5, Some(0xff)), Err(Left::Masked));
        assert_eq!(need(2, 5, None), Err(Left::Compare));
        assert_eq!(need(6, 5, None), Err(Left::Compare));
        assert_eq!(need(5, u64::MAX, None), Err(Left::Compare));
        assert_eq!(need(5, u64::from(u32::MAX), Some(u32::MAX)), Err(Left::Wrap));
    }

    #[test]
    fn a_write_makes_the_label_and_signals_rising_values_only() {
        let mut r = Registry::<u32>::new();
        let mut made = 0;
        let mut signalled = Vec::new();
        let mut put = |r: &mut Registry<u32>, value: u64| {
            r.written(0x1000, value, 8, || { made += 1; Some(7) }, |f, v| { signalled.push((*f, v)); true })
        };
        assert_eq!(put(&mut r, 3), Wrote::Signalled(3));
        assert_eq!(put(&mut r, 3), Wrote::Same);
        assert_eq!(put(&mut r, 5), Wrote::Signalled(5));
        assert_eq!(made, 1, "one fence per address");
        assert_eq!(signalled, [(7, 3), (7, 5)], "a repeated value is not signalled again");
        assert_eq!(wrote(&mut r, 0x1000, 4, 8), Wrote::Left, "a lower value is not monotonic");
        assert_eq!(wrote(&mut r, 0x1000, 9, 8), Wrote::Left, "and the label stays left");
    }

    #[test]
    fn a_wait_is_native_only_once_its_signal_is_out() {
        let mut r = Registry::<u32>::new();
        assert_eq!(r.waits(1, 0x2000, 2, 8, || None), Err(Refused::Left(Left::Unknown)));
        assert_eq!(wrote(&mut r, 0x2000, 1, 8), Wrote::Signalled(1));
        assert_eq!(r.waits(1, 0x2000, 2, 8, || None), Err(Refused::Held));
        assert!(r.held.contains(&(1, 0x2000, 2)));
        assert_eq!(wrote(&mut r, 0x2000, 2, 8), Wrote::Signalled(2));
        assert_eq!(r.waits(1, 0x2000, 2, 8, || None), Ok(7));
        assert!(r.made(1, 0x2000, 2), "it was held first");
        assert!(!r.made(1, 0x2000, 2));
        // A wait that is passed after being held is the held count, not a left one.
        assert_eq!(r.waits(1, 0x2000, 3, 8, || None), Err(Refused::Held));
        assert_eq!(r.why(1, 0x2000, 3, 8), Ok(()));
        assert_eq!(r.why(1, 0x2000, 3, 8), Err(Left::Failed), "an eligible wait not made native");
    }

    #[test]
    fn a_wrapped_counter_a_cpu_write_and_another_width_are_left() {
        let mut r = Registry::<u32>::new();
        assert_eq!(wrote(&mut r, 0x3000, 0xffff_fff0, 4), Wrote::Signalled(0xffff_fff0));
        assert_eq!(wrote(&mut r, 0x3000, 2, 4), Wrote::Left);
        assert_eq!(r.waits(1, 0x3000, 1, 4, || None), Err(Refused::Left(Left::Wrap)));

        // Landed up to 5, and the memory now reads 2: the CPU wrote it.
        assert_eq!(wrote(&mut r, 0x4000, 5, 8), Wrote::Signalled(5));
        r.landed(0x4000, 5, 8);
        assert_eq!(r.waits(1, 0x4000, 4, 8, || Some(5)), Ok(7));
        assert_eq!(r.waits(1, 0x4000, 4, 8, || Some(2)), Err(Refused::Left(Left::Cpu)));
        assert_eq!(r.waits(1, 0x4000, 4, 8, || Some(9)), Err(Refused::Left(Left::Cpu)), "and it stays left");

        // A wait of another width is refused without spoiling the label.
        assert_eq!(wrote(&mut r, 0x5000, 5, 8), Wrote::Signalled(5));
        assert_eq!(r.waits(1, 0x5000, 4, 4, || None), Err(Refused::Left(Left::Width)));
        assert_eq!(r.waits(1, 0x5000, 4, 8, || None), Ok(7));
        // A write of another width spoils it.
        assert_eq!(wrote(&mut r, 0x5000, 6, 4), Wrote::Left);
        assert_eq!(r.waits(1, 0x5000, 4, 8, || None), Err(Refused::Left(Left::Width)));
    }

    #[test]
    fn a_failed_signal_and_a_full_registry_leave_the_label() {
        let mut r = Registry::<u32>::new();
        assert_eq!(r.written(0x6000, 1, 8, || Some(7), |_, _| false), Wrote::Left);
        assert_eq!(r.waits(1, 0x6000, 1, 8, || None), Err(Refused::Left(Left::Failed)));
        assert_eq!(r.written(0x7000, 1, 8, || None, |_, _| true), Wrote::Left, "no fence could be made");
        for n in 0..MOST {
            r.labels.insert(0x10_0000 + n * 8, Label { real: 7, bytes: 8, issued: 0, landed: 0, bad: None });
        }
        assert_eq!(wrote(&mut r, 0x9000_0000, 1, 8), Wrote::Left, "no room for another");
    }
}
