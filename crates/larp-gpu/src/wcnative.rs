//! `LARP_NATIVE_WC=1` (12-20, with `LARP_NATIVE_MEM_FED=1`; off by default): the
//! title's write-combined heap as native upload memory.
//!
//! The title writes this heap with the processor and the card reads it: on a PC
//! that is an upload heap. So the heap's memory is handed to the card where it
//! lies, not copied:
//! - the heap is reserved as one placeholder (`larp-hle` xmem), and when the
//!   title's allocator hands out memory ([`crate::wcdemand::allocated`]) the
//!   chunks of [`CHUNK`] bytes it touches are each made a committed private
//!   allocation of their own at their addresses ([`commit`]): a run of chunks
//!   no neighbour has yet is one allocation, so it is one heap and one buffer;
//! - each such allocation is opened once as a D3D12 heap
//!   (`OpenExistingHeapFromAddress1`, `Host::imported_wc_chunk`) with one buffer
//!   placed over all of it, and [`resolve`] answers a title address in it with
//!   that buffer (its GPU address by the address's offset in the run);
//! - a chunk is never given back: the card may be reading it, so the old
//!   decommit at a free is skipped (`crate::wcdemand::freeing`).
//!
//! What the import needs, and how it is met: the address is page aligned (a
//! run starts at a multiple of the 2 MiB chunk, or at the reservation's own
//! start, which is 64 KiB aligned); the memory is committed (it is made so in the
//! same call that makes the allocation); and the heap covers a whole
//! allocation (the placeholder is split so the run is exactly one, replaced by
//! committed memory, and asked of the system once more to say its allocation
//! begins there and covers it all, else the run is refused with that reason).
//!
//! The old copy-and-refresh path keeps answering where a registered buffer
//! holds the range (buffers the card owns): [`resolve`] is asked only for what no
//! registered buffer holds.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_PRESERVE_PLACEHOLDER, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE, MEMORY_BASIC_INFORMATION,
    VirtualAlloc2, VirtualFree, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::shadow::Shadow;

/// The size a chunk of the heap is committed and imported in.
pub(crate) const CHUNK: usize = 2 << 20;

/// The host's page-protection bit for write-combined memory.
const WRITE_COMBINE: u32 = 0x400;

/// Why a chunk or an ask stays on the old path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// The system would not make the chunk's committed allocation.
    Commit,
    /// The chunk is not an allocation of its own (the system says so).
    NotAlone,
    /// The runtime refused to open the memory as a heap.
    Heap,
    /// The runtime refused the buffer placed over the heap.
    Buffer,
    /// An ask came before the host device existed, or before the chunk's import ran.
    NotYet,
    /// An ask is in no committed chunk.
    Uncommitted,
    /// An ask is not all inside one chunk's allocation.
    Span,
    /// An ask is in a chunk that was refused.
    Refused,
}

const WHYS: [&str; 8] = [
    "the system refused the chunk's allocation",
    "the chunk is not an allocation of its own",
    "the runtime refused the heap over the chunk",
    "the runtime refused the buffer over the heap",
    "asked before the chunk was imported",
    "asked of memory no chunk commits",
    "an ask spans two allocations",
    "an ask in a refused chunk",
];

/// What a run of chunks is.
enum Import {
    /// Committed, not yet opened (no host device yet).
    Pending,
    /// Opened, with its buffer.
    Ready(&'static Arc<Shadow>),
    /// Not opened, for good.
    Refused,
}

/// A committed allocation of whole chunks.
struct Run {
    len: usize,
    import: Import,
}

/// The runs by start; those whose import is waiting.
static RUNS: RwLock<BTreeMap<usize, Run>> = RwLock::new(BTreeMap::new());
static PENDING: AtomicUsize = AtomicUsize::new(0);
/// Held while chunks are made, so that two asks for one chunk make it once.
static MAKING: Mutex<()> = Mutex::new(());
/// Held while runs are imported, so that one thread does it.
static IMPORTING: Mutex<()> = Mutex::new(());

/// Chunks imported (runs), their bytes; committed without write-combining.
static IMPORTED: AtomicUsize = AtomicUsize::new(0);
static IMPORTED_BYTES: AtomicU64 = AtomicU64::new(0);
static CACHED: AtomicUsize = AtomicUsize::new(0);

/// Asks resolved and their bytes since the last line, and since the start.
static ASKS: AtomicU64 = AtomicU64::new(0);
static ASK_BYTES: AtomicU64 = AtomicU64::new(0);
static ASKS_TOTAL: AtomicU64 = AtomicU64::new(0);
/// Refusals since the last line, and since the start (to say each one's first few).
static REFUSED: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static REFUSED_TOTAL: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Whether `LARP_NATIVE_WC=1` and `LARP_NATIVE_MEM_FED=1`.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let want = std::env::var("LARP_NATIVE_WC").is_ok_and(|v| v.trim() == "1");
        let enabled = want && crate::nativemem::fed_on();
        if enabled {
            tracing::info!("native write-combined heap: committed chunks imported as upload memory (LARP_NATIVE_WC=1)");
        } else if want {
            tracing::warn!("LARP_NATIVE_WC=1 does nothing without LARP_NATIVE_MEM_FED=1");
        }
        enabled
    })
}

/// Counts a refusal, saying the first few of each reason.
fn refuse(why: Why, detail: &dyn std::fmt::Display) {
    REFUSED[why as usize].fetch_add(1, Relaxed);
    if REFUSED_TOTAL[why as usize].fetch_add(1, Relaxed) < 4 {
        tracing::info!("native write-combined heap: {}: {detail}", WHYS[why as usize]);
    }
}

/// The chunk-aligned bounds of `[from, to)`, cut to the reservation `[base,
/// end)`; empty (`lo >= hi`) if nothing is left.
fn bounds(from: usize, to: usize, base: usize, end: usize) -> (usize, usize) {
    ((from & !(CHUNK - 1)).max(base), to.min(end).next_multiple_of(CHUNK).min(end))
}

/// The parts of `[lo, hi)` that no run covers, in order; `runs` are (start,
/// end) by start and do not overlap.
fn missing(lo: usize, hi: usize, runs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = lo;
    for &(start, end) in runs {
        if end <= at {
            continue;
        }
        if start >= hi {
            break;
        }
        if start > at {
            out.push((at, start));
        }
        at = at.max(end);
        if at >= hi {
            break;
        }
    }
    if at < hi {
        out.push((at, hi));
    }
    out
}

/// Makes `[start, end)` of the heap's placeholder a committed private
/// allocation of its own, with host protection `protect`. Whether the
/// write-combined bit had to be left off is said by the second answer.
fn make(start: usize, end: usize, protect: u32) -> Result<(bool, bool), u32> {
    let len = end - start;
    // SAFETY: splits `[start, end)` out of the heap's placeholder; where it is
    // one already (or is no placeholder) it fails and changes nothing, and the
    // replacement below then says whether the range is ours to commit.
    unsafe { VirtualFree(start as *mut _, len, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER) };
    let replace = |protect: u32| {
        // SAFETY: replaces the placeholder that is exactly the range, in our
        // process, with committed memory; fails and changes nothing otherwise.
        unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                start as *const _,
                len,
                MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER,
                protect,
                std::ptr::null_mut(),
                0,
            )
        }
    };
    let mut cached = false;
    let mut done = replace(protect);
    if done.is_null() && protect & WRITE_COMBINE != 0 {
        // The system would not give the allocation write-combined: the title's
        // writes still work, the card reads it snooped.
        done = replace(protect & !WRITE_COMBINE);
        cached = true;
    }
    if done.is_null() {
        return Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32);
    }
    // The heap import covers a whole allocation: ask the system where this one is.
    // SAFETY: a query of an address we just committed.
    let alone = unsafe {
        let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        VirtualQuery(start as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) != 0
            && info.AllocationBase as usize == start
            && info.RegionSize >= len
    };
    Ok((alone, cached))
}

/// Commits the chunks `[from, to)` of the heap reservation `[base, end)` touches
/// that no run has, each maximal stretch of them as one allocation with host
/// protection `protect`; imports them now where `import` (never in a fault
/// handler). Returns whether all are committed.
pub(crate) fn commit(from: usize, to: usize, base: usize, end: usize, protect: u32, import: bool) -> bool {
    let (lo, hi) = bounds(from, to, base, end);
    if lo >= hi {
        return true;
    }
    let all_made = {
        let _making = MAKING.lock().unwrap_or_else(|e| e.into_inner());
        let held: Vec<(usize, usize)> =
            RUNS.read().unwrap_or_else(|e| e.into_inner()).iter().map(|(&s, r)| (s, s + r.len)).filter(|&(_, e)| e > lo).collect();
        let mut all_made = true;
        for (start, stop) in missing(lo, hi, &held) {
            match make(start, stop, protect) {
                Ok((alone, cached)) => {
                    if cached {
                        CACHED.fetch_add(1, Relaxed);
                    }
                    let state = if alone {
                        PENDING.fetch_add(1, Relaxed);
                        Import::Pending
                    } else {
                        refuse(Why::NotAlone, &format_args!("{start:#x}+{:#x}", stop - start));
                        Import::Refused
                    };
                    RUNS.write().unwrap_or_else(|e| e.into_inner()).insert(start, Run { len: stop - start, import: state });
                }
                Err(error) => {
                    all_made = false;
                    refuse(Why::Commit, &format_args!("{start:#x}+{:#x}, error {error}", stop - start));
                }
            }
        }
        all_made
    };
    if import {
        import_pending();
    }
    all_made
}

/// Opens the runs that wait for it as heaps with a buffer each, if the host
/// device exists. Never from a fault handler.
pub(crate) fn import_pending() {
    if PENDING.load(Relaxed) == 0 {
        return;
    }
    let Some(host) = crate::host::host() else {
        return;
    };
    let Ok(_importing) = IMPORTING.try_lock() else {
        return;
    };
    let todo: Vec<(usize, usize)> = RUNS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|(_, r)| matches!(r.import, Import::Pending))
        .map(|(&s, r)| (s, r.len))
        .collect();
    for (start, len) in todo {
        let made = host.imported_wc_chunk(start as u64, len as u64);
        let state = match made {
            Ok(buffer) => {
                crate::host::name(&buffer, || format!("write-combined heap {start:#x}+{len:#x}"));
                let copy: &'static Arc<Shadow> = Box::leak(Box::new(Shadow::section_window(buffer, start as u64, len as u64)));
                IMPORTED.fetch_add(1, Relaxed);
                IMPORTED_BYTES.fetch_add(len as u64, Relaxed);
                Import::Ready(copy)
            }
            Err((heap, why)) => {
                refuse(if heap { Why::Heap } else { Why::Buffer }, &format_args!("{start:#x}+{len:#x}: {why}"));
                Import::Refused
            }
        };
        let ready = matches!(state, Import::Ready(_));
        if let Some(run) = RUNS.write().unwrap_or_else(|e| e.into_inner()).get_mut(&start) {
            run.import = state;
        }
        PENDING.fetch_sub(1, Relaxed);
        if ready {
            // Descriptors made on the old path over this memory are made again.
            crate::descriptor::stage::changed(start as u64, (start + len) as u64);
            // 12-20 (`LARP_NATIVE_RETRY`): native descriptors left for want of
            // this memory are tried again.
            crate::nativemem::grew(start, start + len);
        }
    }
}

/// How an ask of `[address, address + len)` meets the runs: the run's copy, or why not.
fn locate(runs: &BTreeMap<usize, Run>, address: usize, len: usize) -> Result<&'static Arc<Shadow>, Why> {
    let Some((&start, run)) = runs.range(..=address).next_back() else {
        return Err(Why::Uncommitted);
    };
    if address >= start + run.len {
        return Err(Why::Uncommitted);
    }
    if address.saturating_add(len) > start + run.len {
        return Err(Why::Span);
    }
    match run.import {
        Import::Ready(copy) => Ok(copy),
        Import::Pending => Err(Why::NotYet),
        Import::Refused => Err(Why::Refused),
    }
}

/// The card copy over the chunk that holds all of title memory `[address,
/// address + len)` (a `len` of 0 is one byte), counted; or none, with the reason
/// counted. Only for memory in the write-combined heap.
pub(crate) fn resolve(address: u64, len: u64) -> Option<Arc<Shadow>> {
    let (at, bytes) = (address as usize, len.max(1) as usize);
    if !on() || !crate::regions::in_wc_heap(at, bytes) {
        return None;
    }
    import_pending();
    let found = locate(&RUNS.read().unwrap_or_else(|e| e.into_inner()), at, bytes);
    match found {
        Ok(copy) => {
            ASKS.fetch_add(1, Relaxed);
            ASKS_TOTAL.fetch_add(1, Relaxed);
            ASK_BYTES.fetch_add(bytes as u64, Relaxed);
            Some(copy.clone())
        }
        Err(why) => {
            refuse(why, &format_args!("{address:#x}+{len:#x}"));
            None
        }
    }
}

/// The counts for the frame line: chunks imported and their bytes, asks
/// resolved and their bytes this frame, refusals this frame by reason. Takes
/// the per-frame counts. Empty when the switch is off.
pub(crate) fn line() -> String {
    if !on() {
        return String::new();
    }
    let refused: Vec<String> = WHYS.iter().zip(&REFUSED).map(|(why, n)| format!("{why} {}", n.swap(0, Relaxed))).collect();
    format!(
        "; write-combined heap native: chunks imported {} ({} bytes, {} not write-combined), asks resolved {} ({} bytes; {} \
         since the start), refusals: {}",
        IMPORTED.load(Relaxed),
        IMPORTED_BYTES.load(Relaxed),
        CACHED.load(Relaxed),
        ASKS.swap(0, Relaxed),
        ASK_BYTES.swap(0, Relaxed),
        ASKS_TOTAL.load(Relaxed),
        refused.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: usize = 1 << 20;

    #[test]
    fn bounds_are_whole_chunks_cut_to_the_reservation() {
        let base = 0x1_4960_0000usize;
        assert_eq!(bounds(base + 0x1000, base + 0x2000, base, base + 0xf000_0000), (base & !(CHUNK - 1), base + 2 * MIB));
        assert_eq!(bounds(base + 3 * MIB, base + 5 * MIB, base, base + 0x1000_0000), (base + 2 * MIB, base + 6 * MIB));
        // Cut at the reservation's end; nothing left past it.
        assert_eq!(bounds(base + 1, base + 2, base, base + 0x1000), (base, base + 0x1000));
        let (lo, hi) = bounds(base + 0x2000_0000, base + 0x2000_1000, base, base + 0x1000_0000);
        assert!(lo >= hi);
    }

    #[test]
    fn what_no_run_covers_is_made_in_stretches() {
        // Nothing held: all of it.
        assert_eq!(missing(0, 8 * MIB, &[]), vec![(0, 8 * MIB)]);
        // A run in the middle splits the ask in two.
        assert_eq!(missing(0, 8 * MIB, &[(2 * MIB, 4 * MIB)]), vec![(0, 2 * MIB), (4 * MIB, 8 * MIB)]);
        // Runs that cover it all leave nothing.
        assert!(missing(2 * MIB, 4 * MIB, &[(0, 6 * MIB)]).is_empty());
        // Runs at the ends, and runs below or past the ask.
        assert_eq!(missing(2 * MIB, 8 * MIB, &[(0, 4 * MIB), (6 * MIB, 8 * MIB), (10 * MIB, 12 * MIB)]), vec![(4 * MIB, 6 * MIB)]);
    }

    #[test]
    fn an_ask_is_in_one_run_or_refused_with_a_reason() {
        let mut runs = BTreeMap::new();
        runs.insert(0x4000_0000, Run { len: 2 * MIB, import: Import::Pending });
        runs.insert(0x4020_0000, Run { len: 2 * MIB, import: Import::Refused });
        assert_eq!(locate(&runs, 0x3fff_ffff, 1).err(), Some(Why::Uncommitted));
        assert_eq!(locate(&runs, 0x4040_0000, 1).err(), Some(Why::Uncommitted));
        assert_eq!(locate(&runs, 0x4000_1000, 16).err(), Some(Why::NotYet));
        assert_eq!(locate(&runs, 0x4020_1000, 16).err(), Some(Why::Refused));
        // Across the end of a run, though the next begins there.
        assert_eq!(locate(&runs, 0x401f_fff0, 32).err(), Some(Why::Span));
        // The last byte of a run is in it.
        assert_eq!(locate(&runs, 0x401f_ffff, 1).err(), Some(Why::NotYet));
    }

    #[test]
    fn every_reason_has_words_and_a_counter() {
        assert_eq!(WHYS.len(), REFUSED.len());
        assert_eq!(REFUSED.len(), REFUSED_TOTAL.len());
        assert_eq!(Why::Refused as usize, WHYS.len() - 1);
    }

    #[test]
    fn off_without_the_switch_nothing_resolves() {
        assert!(!on());
        assert!(resolve(0x1_4960_0000, 16).is_none());
        assert!(line().is_empty());
    }
}
