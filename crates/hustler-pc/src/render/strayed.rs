// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What Windows has moved out of the card's memory.
//!
//! When programs briefly want more of the card than it has, Windows puts some of it into ordinary memory, where the card reads it over the bus,
//! and may leave it there once there is room again. DXGI's usage figure counts that as if it still lay on the card; Task Manager's GPU Process
//! Memory counters (`Dedicated Usage` and `Shared Usage`) know better.
//!
//! Adapted from Darner / Tequila (trustno1-coder & PR #352, GPL-3.0-or-later).
use std::sync::{Mutex, Once, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::LUID;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows_sys::Win32::System::Performance::*;

use super::card;

/// How often the counters are read.
const EVERY: Duration = Duration::from_secs(3);
/// A missed reading must not count toward the time spent waiting for steady headroom.
const FRESH_FOR: Duration = EVERY.saturating_mul(2);

/// Less than this is not spoken of: the two answers it is the difference of are not from the same moment.
pub(crate) const WORTH_A_WORD: u64 = 64 << 20;

#[derive(Clone, Copy)]
pub(super) struct Sample {
    pub(super) bytes: u64,
    pub(super) at: Instant,
    pub(super) valid_since: Instant,
}

impl Sample {
    pub(super) fn fresh(self, now: Instant) -> bool {
        now.checked_duration_since(self.at).is_some_and(|age| age <= FRESH_FOR)
    }
}

static LAST: Mutex<Option<Sample>> = Mutex::new(None);
/// What the last reading that came to anything said, however long ago that was.
static KNOWN: AtomicU64 = AtomicU64::new(0);

/// A fresh estimate, or no estimate yet (or any more).
pub(super) fn sample() -> Option<Sample> {
    let last = *LAST.lock().unwrap_or_else(|e| e.into_inner());
    last.filter(|s| s.fresh(Instant::now()))
}

/// Whether this process runs under Wine (where Windows PDH GPU counters are absent).
pub(super) fn on_wine() -> bool {
    static WINE: OnceLock<bool> = OnceLock::new();
    *WINE.get_or_init(|| {
        // SAFETY: querying ntdll.dll for the well-known Wine export.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            !ntdll.is_null() && GetProcAddress(ntdll, c"wine_get_version".as_ptr().cast()).is_some()
        }
    })
}

/// Bytes of ours that count as the card's and lie outside, when a fresh estimate is available.
pub(crate) fn bytes() -> u64 {
    sample().map_or(0, |s| s.bytes)
}

/// Takes a reading (`None`: it failed) for all who ask.
fn publish(last: &Mutex<Option<Sample>>, known: &AtomicU64, at: Instant, bytes: Option<u64>) {
    let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
    *last = updated(*last, at, bytes);
    if let Some(bytes) = bytes {
        known.store(bytes, Relaxed);
    }
}

fn updated(last: Option<Sample>, at: Instant, bytes: Option<u64>) -> Option<Sample> {
    Some(Sample {
        bytes: bytes?,
        at,
        valid_since: last.filter(|s| s.fresh(at)).map_or(at, |s| s.valid_since),
    })
}

/// Looks at it from now on, on a thread of its own: Windows takes its time with its counters. (Wine and unified-memory cards have none to move back.)
pub(super) fn begin(card: LUID) {
    static BEGUN: Once = Once::new();
    BEGUN.call_once(|| {
        if !on_wine() && !card::is_uma() {
            let _ = std::thread::Builder::new().name("pc-strayed".into()).spawn(move || watch(card));
        }
    });
}

fn watch(luid: LUID) {
    let (mut counter, mut state) = (None, State::default());
    loop {
        std::thread::sleep(EVERY);
        if counter.is_none() {
            counter = Counter::of(luid);
        }
        let at = Instant::now();
        // Sample DXGI first so monotonic growth during loading leaves `dedicated >= used` instead of inflating `used - dedicated`.
        let groups = card::groups();
        let read = counter.as_ref().and_then(Counter::read);
        if read.is_none() {
            // A failed query can no longer make progress: try opening a fresh one next time.
            counter = None;
        }
        let bytes = groups.zip(read).map(|([[used, room], [beside, non_local_room]], (shared, dedicated))| {
            let short = card::was_short() || card::short() || room == 0 || used > room;
            evaluate(Reading { used, dedicated, shared, beside, non_local_room, uma: false, short }, &mut state)
        });
        publish(&LAST, &KNOWN, at, bytes);
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct State {
    was_short: bool,
    usual_shared: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
struct Reading {
    used: u64,
    dedicated: Option<u64>,
    shared: u64,
    beside: u64,
    non_local_room: u64,
    uma: bool,
    short: bool,
}

/// A real local-to-system demotion appears simultaneously as a deficit of `Dedicated Usage` below DXGI's `LOCAL` usage and as an excess of
/// `Shared Usage` above DXGI's `NON_LOCAL` usage plus the process's non-DXGI shared baseline. While no local deficit of [`WORTH_A_WORD`] exists,
/// any change in `shared - beside` (startup upscaler/driver/XeFG buffers or later mode switches) updates that baseline.
fn evaluate(s: Reading, state: &mut State) -> u64 {
    if card::shares_memory(s.uma, Some([[s.used, 0], [s.beside, s.non_local_room]])) {
        return 0;
    }
    let Some(dedicated) = s.dedicated else {
        let mut fallback = (state.was_short, state.usual_shared);
        let bytes = outside(s.shared, s.beside, s.short, &mut fallback);
        (state.was_short, state.usual_shared) = fallback;
        return bytes;
    };
    let more = s.shared.saturating_sub(s.beside);
    state.was_short |= s.short;
    let local_deficit = s.used.saturating_sub(dedicated);
    if local_deficit < WORTH_A_WORD {
        state.usual_shared = Some(more);
        return 0;
    }
    let least = match state.usual_shared {
        Some(u) => u.min(more),
        None => more.saturating_sub(local_deficit),
    };
    state.usual_shared = Some(least);
    local_deficit.min(more - least)
}

/// Fallback when only `Shared Usage` is available: before the card's memory was ever short, nothing of ours was put away for want of room, so what
/// grows in `shared` while the game, DLSS/XeFG and the driver start is what is usually there. Once memory has been short, only a lower figure
/// updates that baseline, and anything above it counts as moved out by Windows.
fn outside(shared: u64, beside: u64, short: bool, state: &mut (bool, Option<u64>)) -> u64 {
    let more = shared.saturating_sub(beside);
    state.0 |= short;
    if !state.0 {
        state.1 = Some(more);
        return 0;
    }
    let least = state.1.map_or(more, |u| u.min(more));
    state.1 = Some(least);
    more - least
}

/// `\GPU Process Memory(..)\Shared Usage` and `Dedicated Usage` of this process, sampled in one query. Its query is closed with it.
struct Counter {
    query: PDH_HQUERY,
    shared: PDH_HCOUNTER,
    dedicated: Option<PDH_HCOUNTER>,
}

impl Counter {
    fn of(card: LUID) -> Option<Counter> {
        let prefix = format!(
            "\\GPU Process Memory(pid_{}_luid_0x{:08X}_0x{:08X}_phys_0)\\",
            std::process::id(),
            card.HighPart,
            card.LowPart
        );
        let wide = |name: &str| format!("{prefix}{name}\0").encode_utf16().collect::<Vec<u16>>();
        let shared_path = wide("Shared Usage");
        let dedicated_path = wide("Dedicated Usage");
        let mut it = Counter { query: std::ptr::null_mut(), shared: std::ptr::null_mut(), dedicated: None };
        // SAFETY: room for the handles, and null-terminated UTF-16 counter paths.
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut it.query) != 0 {
                return None;
            }
            (PdhAddEnglishCounterW(it.query, shared_path.as_ptr(), 0, &mut it.shared) == 0).then_some(())?;
            let mut dedicated = std::ptr::null_mut();
            if PdhAddEnglishCounterW(it.query, dedicated_path.as_ptr(), 0, &mut dedicated) == 0 {
                it.dedicated = Some(dedicated);
            }
        }
        it.read().map(|_| it)
    }

    fn read(&self) -> Option<(u64, Option<u64>)> {
        let value_of = |counter: PDH_HCOUNTER| -> Option<u64> {
            let mut value = PDH_FMT_COUNTERVALUE::default();
            // SAFETY: a counter of `self.query` after `PdhCollectQueryData`, asked for as a 64-bit integer.
            unsafe {
                let good = PdhGetFormattedCounterValue(counter, PDH_FMT_LARGE, std::ptr::null_mut(), &mut value) == 0
                    && value.CStatus <= 1;
                good.then(|| counter_bytes(value.Anonymous.largeValue)).flatten()
            }
        };
        // SAFETY: `self.query` is open and read exclusively by its owner.
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return None;
        }
        let shared = value_of(self.shared)?;
        let dedicated = self.dedicated.and_then(value_of);
        Some((shared, dedicated))
    }
}

fn counter_bytes(value: i64) -> Option<u64> {
    u64::try_from(value).ok()
}

impl Drop for Counter {
    fn drop(&mut self) {
        if !self.query.is_null() {
            // SAFETY: opened above, and nobody has it any more.
            unsafe { PdhCloseQuery(self.query) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testgpu::Gpu;
    use super::*;

    const MIB: u64 = 1 << 20;

    #[test]
    fn what_is_always_there_does_not_count() {
        let mut state = (false, None);
        let seen = [(1748, 1720), (1717, 1689), (2607, 1745), (1773, 1745)].map(|(shared, beside)| outside(shared, beside, true, &mut state));
        assert_eq!(seen, [0, 0, 834, 0]);
    }

    #[test]
    fn what_grows_before_memory_was_ever_short_is_part_of_what_is_usually_there() {
        let mut state = (false, None);
        // Frame 2 before world load, then +800 MiB of driver/upscaler/XeFG shared memory while VRAM is still free.
        assert_eq!(outside(1538, 1510, false, &mut state), 0);
        assert_eq!(outside(2414, 1583, false, &mut state), 0);
        // Entering Tight with that shared baseline held triggers no false eviction; a real +300 MiB eviction afterwards is reported in full.
        assert_eq!(outside(2617, 1786, true, &mut state), 0);
        assert_eq!(outside(2917, 1786, true, &mut state), 300);
        assert_eq!(outside(2617, 1786, false, &mut state), 0);
        // If temporary startup buffers release later, the baseline ratchets down normally without going negative.
        assert_eq!(outside(1814, 1786, false, &mut state), 0);
        assert_eq!(outside(2014, 1786, true, &mut state), 200);
    }

    #[test]
    fn dedicated_usage_catches_never_short_eviction_and_ignores_post_short_shared_growth() {
        let mut state = State::default();
        let discrete = |used_mb, ded_mb: Option<u64>, shared_mb, beside_mb, short| Reading {
            used: used_mb * MIB,
            dedicated: ded_mb.map(|d| d * MIB),
            shared: shared_mb * MIB,
            beside: beside_mb * MIB,
            non_local_room: 16_384 * MIB,
            uma: false,
            short,
        };
        // Startup: +831 MiB of non-DXGI driver/upscaler/XeFG shared memory while local VRAM is resident (`dedicated >= used`).
        assert_eq!(evaluate(discrete(1423, Some(1440), 2122, 1562, false), &mut state), 0);
        assert_eq!(evaluate(discrete(2450, Some(2450), 2414, 1583, false), &mut state), 0);

        // 12+ GB card that is NEVER `short`: WDDM silently demotes 384 MiB due to heap fragmentation / background apps.
        assert_eq!(evaluate(discrete(8000, Some(7616), 2798, 1583, false), &mut state), 384 * MIB);
        // Once brought back to local VRAM, strayed drops back to 0.
        assert_eq!(evaluate(discrete(8000, Some(8000), 2414, 1583, false), &mut state), 0);

        // 6-8 GB card enters `short`, then XeSS FG / DLSS adds +250 MiB internal shared memory with 0 MiB local deficit.
        assert_eq!(evaluate(discrete(4950, Some(4950), 2414, 1583, true), &mut state), 0);
        assert_eq!(evaluate(discrete(5020, Some(5020), 2664, 1583, false), &mut state), 0);
        // A real 200 MiB eviction afterwards is still measured accurately against the refreshed baseline.
        assert_eq!(evaluate(discrete(5150, Some(4950), 2864, 1583, true), &mut state), 200 * MIB);

        // A transient `used > dedicated` skew without matching growth in `Shared Usage` is rejected.
        assert_eq!(evaluate(discrete(5150, Some(5150), 2664, 1583, false), &mut state), 0);
        assert_eq!(evaluate(discrete(5278, Some(5150), 2664, 1583, false), &mut state), 0);

        // Missing `Dedicated Usage` counter falls back cleanly to `was_short`-gated `outside`.
        let mut fallback = State::default();
        assert_eq!(evaluate(discrete(2000, None, 2414, 1583, false), &mut fallback), 0);
        assert_eq!(evaluate(discrete(5150, None, 2714, 1583, true), &mut fallback), 300 * MIB);
    }

    #[test]
    fn bios_carveout_uma_adapters_never_report_shared_overflow_as_evicted() {
        let mut state = State::default();
        let carveout_no_nonlocal = Reading {
            used: 5120 * MIB,
            dedicated: Some(2048 * MIB),
            shared: 3072 * MIB,
            beside: 0,
            non_local_room: 0,
            uma: false,
            short: true,
        };
        assert_eq!(evaluate(carveout_no_nonlocal, &mut state), 0);
        let explicit_uma = Reading { non_local_room: 8192 * MIB, uma: true, ..carveout_no_nonlocal };
        assert_eq!(evaluate(explicit_uma, &mut state), 0);
    }

    #[test]
    fn a_reading_expires_after_two_periods_and_failure_breaks_continuity() {
        let start = Instant::now();
        let first = updated(None, start, Some(100)).unwrap();
        assert!(first.fresh(start + FRESH_FOR));
        assert!(!first.fresh(start + FRESH_FOR + Duration::from_millis(1)));
        let later = start + EVERY;
        let next = updated(Some(first), later, Some(120)).unwrap();
        assert_eq!(next.valid_since, start);
        assert_eq!(next.bytes, 120);
        assert!(updated(Some(next), later + EVERY, None).is_none());
        let retry = updated(None, later + EVERY * 2, Some(130)).unwrap();
        assert_eq!(retry.valid_since, later + EVERY * 2);
        let expired = later + FRESH_FOR + Duration::from_millis(1);
        let after_gap = updated(Some(next), expired, Some(140)).unwrap();
        assert_eq!(after_gap.valid_since, expired);
    }

    #[test]
    fn a_failed_reading_leaves_what_was_known() {
        let (last, known, start) = (Mutex::new(None), AtomicU64::new(0), Instant::now());
        let away = 2 * WORTH_A_WORD;
        publish(&last, &known, start, Some(away));
        assert_eq!(known.load(Relaxed), away);
        // No sample any more, but nobody said that it is back on the card.
        publish(&last, &known, start + EVERY, None);
        assert!(last.lock().unwrap().is_none());
        assert_eq!(known.load(Relaxed), away);
        // An overdue one likewise.
        publish(&last, &known, start + EVERY * 2, Some(away));
        assert!(!last.lock().unwrap().unwrap().fresh(start + EVERY * 9));
        assert_eq!(known.load(Relaxed), away);
        // Only a reading that says so ends it.
        publish(&last, &known, start + EVERY * 10, Some(0));
        assert_eq!(known.load(Relaxed), 0);
    }

    #[test]
    fn a_negative_counter_is_not_a_zero_reading() {
        assert_eq!(counter_bytes(-1), None);
        assert_eq!(counter_bytes(0), Some(0));
        assert_eq!(counter_bytes(123), Some(123));
    }

    #[test]
    fn windows_knows_what_this_process_has() {
        let Some(gpu) = Gpu::get() else { return };
        // SAFETY: a plain question.
        let luid = unsafe { gpu.device.GetAdapterLuid() };
        let counter = Counter::of(luid).expect("the counter of this process");
        let (shared, dedicated) = counter.read().expect("its value");
        println!(
            "{} MiB of the PC's memory for the card, {:?} MiB on the card itself",
            shared >> 20,
            dedicated.map(|d| d >> 20)
        );
    }
}
