//! The title's write-combined heap, committed as it is used.
//!
//! The title commits the whole heap at start (`xmem_init_memtype_heaps`,
//! the console's size for it) and its allocator hands out ranges of it;
//! an allocation that finds no room stops the title at a break. The
//! allocator keeps its books beside the heap, not in it, and takes and
//! frees through two entries of its class (`xmem_extheap_alloc_vfn`,
//! `xmem_extheap_free_vfn`).
//! Nothing of the title's needs a byte of the heap
//! outside a live allocation, and none relies on an allocation's memory
//! being cleared.
//!
//! So the heap is only reserved here ([`on_demand`], asked by
//! `XMemVirtualAlloc`), at a size no quality option reaches, and the two
//! entries are detoured: an allocation's pages are committed when the
//! allocator hands it out ([`allocated`]), and when it is freed the pages
//! no neighbour shares are given back ([`freeing`]). The process then
//! holds what the title has allocated, not the console's worst case.
//!
//! The pages are given back before the allocator hears of the free: until
//! then no other allocation can be handed their range, and one handed a
//! neighbouring range meanwhile commits its own pages again before its
//! caller has the address.
//!
//! On the console a freed range stays readable. A read or write of the
//! heap outside a live allocation (the title's after a free, or one of
//! ours of a buffer just released) faults here; the handler commits the
//! page and has the instruction run again, and the count is in the memory
//! line ([`figures`]).
//!
//! A renderer that shows the heap's memory to the card in place says so
//! ([`shown_by`]). The card takes whole granules of 64 KiB, so pages then
//! come and go in those, and one the card sees stays: committed again it
//! would be other memory at the same address, and the card would go on
//! reading and writing what was there before.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, VirtualAlloc, VirtualFree};

/// The host's page.
const PAGE: usize = 4096;
/// What the card's heaps begin and end on.
const GRANULE: usize = 64 << 10;

/// What the heap's memory is committed and given back in.
static GRAIN: AtomicUsize = AtomicUsize::new(PAGE);
/// Whether the card sees the granule at an address ([`shown_by`]).
static SHOWN: OnceLock<fn(usize) -> bool> = OnceLock::new();
/// Bytes that stayed because the card sees them.
static STAYED: AtomicU64 = AtomicU64::new(0);

/// The title's allocator object for the heap, 0 until [`arm`].
static ALLOCATOR: AtomicUsize = AtomicUsize::new(0);
/// The heap's reservation and the protection its pages are committed with,
/// zeros until [`reserved`].
static RANGE: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static PROTECT: AtomicUsize = AtomicUsize::new(0);
/// Live allocations by address: their lengths.
static LIVE: Mutex<BTreeMap<usize, usize>> = Mutex::new(BTreeMap::new());
/// Bytes committed now and at most, pages committed by the handler, and
/// commits the host refused; then, since [`figures`] last took them, the
/// commits of [`allocated`], nanoseconds in them, the decommits of
/// [`freeing`] and nanoseconds in them (each under the live allocations'
/// lock, in every build).
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const COMMITS: usize = 4;
const COMMIT_NS: usize = 5;
const DECOMMITS: usize = 6;
const DECOMMIT_NS: usize = 7;
/// Frames presented when [`figures`] last took the per-frame counts.
static FIGURES_FRAME: AtomicU64 = AtomicU64::new(0);

/// The detours on the allocator's entries are in place for the allocator
/// object at `allocator`: from now on the heap's reservation is not
/// committed. Call before the title runs.
pub fn arm(allocator: usize) {
    ALLOCATOR.store(allocator, Relaxed);
}

/// A renderer shows the heap's memory to the card in place: from now on it comes and goes in whole granules, and what `shown` says the card
/// sees is not given back. Call before the title runs.
pub fn shown_by(shown: fn(usize) -> bool) {
    if SHOWN.set(shown).is_ok() {
        GRAIN.store(GRANULE, Relaxed);
    }
}

/// Runs `f` while none of the heap's memory comes or goes: what it finds committed and shows to the card is not given back meanwhile.
pub fn steady<R>(f: impl FnOnce() -> R) -> R {
    let _live = live();
    f()
}

/// The stretches of `[from, to)`, in pieces of `grain`, that `shown` has nothing against giving back.
fn unseen(from: usize, to: usize, grain: usize, shown: impl Fn(usize) -> bool) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for at in (from..to).step_by(grain).filter(|&at| !shown(at)) {
        match runs.last_mut() {
            Some((_, end)) if *end == at => *end = at + grain,
            _ => runs.push((at, at + grain)),
        }
    }
    runs
}

/// Whether a reservation with these arguments of `XMemVirtualAlloc` is the
/// heap's and is to be made without its commit.
pub fn on_demand(kind: u32, flags: u64, protect: u32) -> bool {
    ALLOCATOR.load(Relaxed) != 0 && crate::regions::is_wc_heap(kind, flags, protect)
}

/// 12-20. Whether the heap is to be reserved as a placeholder, to be committed
/// in chunks of its own the card opens in place (`LARP_NATIVE_WC`,
/// `crate::wcnative`).
pub fn native() -> bool {
    crate::wcnative::on()
}

/// The heap was reserved at `[base, base + len)`, its pages to be
/// committed with the host protection `protect`.
pub fn reserved(base: usize, len: usize, protect: u32) {
    PROTECT.store(protect as usize, Relaxed);
    RANGE[1].store(base + len, Relaxed);
    RANGE[0].store(base, Relaxed);
    install();
}

fn in_range(at: usize) -> bool {
    let base = RANGE[0].load(Relaxed);
    base != 0 && base <= at && at < RANGE[1].load(Relaxed)
}

fn live() -> std::sync::MutexGuard<'static, BTreeMap<usize, usize>> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The allocator object `allocator` handed out `[at, at + len)`: its pages
/// are committed before the caller has the address.
pub fn allocated(allocator: usize, at: usize, len: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    let len = len.max(1);
    let grain = GRAIN.load(Relaxed);
    let (from, to) = (at & !(grain - 1), (at + len).next_multiple_of(grain).min(RANGE[1].load(Relaxed)));
    let mut live = live();
    live.insert(at, len);
    let started = std::time::Instant::now();
    // 12-20 (`LARP_NATIVE_WC`): the chunks the pages lie in are committed as
    // allocations of their own and opened for the card (`crate::wcnative`).
    let native = crate::wcnative::on();
    let done = if native {
        let (base, end) = (RANGE[0].load(Relaxed), RANGE[1].load(Relaxed));
        crate::wcnative::commit(from, to, base, end, PROTECT.load(Relaxed) as u32, false)
    } else {
        // SAFETY: pages of the heap's reservation; committing a committed page
        // leaves it as it is.
        !unsafe { VirtualAlloc(from as *const _, to - from, MEM_COMMIT, PROTECT.load(Relaxed) as u32) }.is_null()
    };
    COUNTS[COMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    COUNTS[COMMITS].fetch_add(1, Relaxed);
    if native {
        // Not under the lock of the live allocations: it opens heaps.
        drop(live);
        crate::wcnative::import_pending();
    }
    if !done {
        let error = std::io::Error::last_os_error();
        COUNTS[3].fetch_add(1, Relaxed);
        tracing::error!(at = format_args!("{at:#x}"), len, %error, "write-combined heap: an allocation's pages could not be committed");
        return;
    }
    let now = COUNTS[0].fetch_add((to - from) as u64, Relaxed) + (to - from) as u64;
    COUNTS[1].fetch_max(now, Relaxed);
}

/// The allocator object `allocator` is about to free the allocation at
/// `at`: the pages no live neighbour shares are given back.
pub fn freeing(allocator: usize, at: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    let mut live = live();
    let Some(len) = live.remove(&at) else {
        return;
    };
    let below = live.range(..at).next_back().map_or(0, |(&a, &n)| a + n);
    let above = live.range(at..).next().map_or(usize::MAX, |(&a, _)| a);
    let grain = GRAIN.load(Relaxed);
    let from = (at & !(grain - 1)).max(below.next_multiple_of(grain));
    let to = (at + len).next_multiple_of(grain).min(above & !(grain - 1)).min(RANGE[1].load(Relaxed));
    // What the commit counted and this does not give back stays counted
    // with the neighbours that share it: the figure is pages, not bytes
    // asked for, and a page two allocations share was counted by each.
    COUNTS[0].fetch_sub(((at + len).next_multiple_of(grain).min(RANGE[1].load(Relaxed)) - (at & !(grain - 1))) as u64, Relaxed);
    // A native chunk is never given back: the card may be reading it.
    if from < to && !crate::wcnative::on() {
        let started = std::time::Instant::now();
        let runs = unseen(from, to, grain, |at| SHOWN.get().is_some_and(|shown| shown(at)));
        let gone: usize = runs.iter().map(|(from, to)| to - from).sum();
        STAYED.fetch_add((to - from - gone) as u64, Relaxed);
        for (from, to) in runs {
            // SAFETY: whole pages of the heap's reservation that no live
            // allocation reaches; the allocator has not freed the range yet,
            // so none is handed it meanwhile.
            unsafe { VirtualFree(from as *mut _, to - from, MEM_DECOMMIT) };
        }
        COUNTS[DECOMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        COUNTS[DECOMMITS].fetch_add(1, Relaxed);
    }
}

/// Bytes of the heap committed for live allocations now and at most (a
/// page two allocations share counted for each), pages the handler
/// committed for an access outside a live allocation, and commits the host
/// refused; then per frame since the last call, commits, milliseconds in
/// them, decommits and milliseconds in them. `None` while the heap is the
/// title's own commit.
pub fn figures() -> Option<([u64; 4], [f64; 4])> {
    if RANGE[0].load(Relaxed) == 0 {
        return None;
    }
    let now = crate::queue::presented();
    let frames = now.saturating_sub(FIGURES_FRAME.swap(now, Relaxed)).max(1) as f64;
    let per_frame = [COMMITS, COMMIT_NS, DECOMMITS, DECOMMIT_NS].map(|i| {
        let n = COUNTS[i].swap(0, Relaxed) as f64 / frames;
        if i == COMMIT_NS || i == DECOMMIT_NS { n / 1e6 } else { n }
    });
    Some((std::array::from_fn(|i| COUNTS[i].load(Relaxed)), per_frame))
}

/// Bytes, so far, that were not given back because the card sees them ([`shown_by`]).
pub fn stayed() -> u64 {
    STAYED.load(Relaxed)
}

/// Installs the handler for an access of the heap outside a live
/// allocation, once.
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn outside(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let (what, at) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        if what > 1 || !in_range(at) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let grain = GRAIN.load(Relaxed);
        let page = at & !(grain - 1);
        if crate::wcnative::on() {
            // Its chunk is committed whole (never opened here: no device call
            // in a handler; the next ask opens it).
            let (base, end) = (RANGE[0].load(Relaxed), RANGE[1].load(Relaxed));
            if !crate::wcnative::commit(page, page + grain, base, end, PROTECT.load(Relaxed) as u32, false) {
                return EXCEPTION_CONTINUE_SEARCH;
            }
        } else {
            // SAFETY: a page (or granule) of the heap's reservation, which is a
            // whole number of them. No lock is taken: a free giving the same
            // page back at this moment leaves it to fault once more.
            if unsafe { VirtualAlloc(page as *const _, grain, MEM_COMMIT, PROTECT.load(Relaxed) as u32) }.is_null() {
                return EXCEPTION_CONTINUE_SEARCH;
            }
        }
        if COUNTS[2].fetch_add(1, Relaxed) < 8 {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                code = format_args!("{:#x}", r.ExceptionAddress as usize),
                write = what == 1,
                "write-combined heap: an access outside a live allocation, its page committed"
            );
        }
        EXCEPTION_CONTINUE_EXECUTION
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: a handler that reads the record it is given and commits
    // memory of ours.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(outside));
    });
}

#[cfg(test)]
mod tests {
    use super::unseen;

    #[test]
    fn what_the_card_sees_is_not_given_back() {
        const G: usize = super::GRANULE;
        let all = |seen: &'static [usize]| unseen(4 * G, 10 * G, G, move |at| seen.contains(&(at / G)));
        assert_eq!(all(&[]), [(4 * G, 10 * G)]);
        assert_eq!(all(&[4, 7, 8]), [(5 * G, 7 * G), (9 * G, 10 * G)]);
        assert_eq!(all(&[9]), [(4 * G, 9 * G)]);
        assert!(all(&[4, 5, 6, 7, 8, 9]).is_empty());
        assert!(unseen(5 * G, 5 * G, G, |_| false).is_empty());
    }
}
