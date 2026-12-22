// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Opt-in trimming of NVIDIA DXCache .nvph mappings (GPL-3.0-or-later,
//! adapted from RicerBoy/DropItLikeItsHot 1.3 RC4).
//!
//! Five attempts at 60-second intervals, starting only 120 seconds after
//! the title finishes constructing its render phases. Missing phase hooks
//! leave trimming disabled. Ten seconds below 1,000 draws/sec with fresh
//! samples are required before each chunk. Each identified view is attempted once.
//!
//! VirtualUnlock can evict unlocked pages. Subsequent accesses may require
//! soft or hard faults depending on memory pressure. Runtime A/B must track
//! pipeline creation latency as well as available RAM and working set.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::System::Memory::WIN32_MEMORY_REGION_INFORMATION;

const SCAN_EVERY_SECS: u64 = 120;
const LOOKS: u32 = 5;
const PIECE: usize = 64 << 20;
const PAGE: usize = 4096;
const QUIET_AFTER_WORLD: Duration = Duration::from_secs(120);
const IDLE_DWELL: Duration = Duration::from_secs(10);
const SAMPLE_MAX_AGE: Duration = Duration::from_secs(3);
const IDLE_DRAWS_PER_SEC: u128 = 1000;
/// Minimum elapsed time since the last pipeline compile/load before trimming `.nvph`.
const COMPILE_IDLE_MS: u64 = 30_000;
/// Physical RAM utilization must exceed 75% (`dwMemoryLoad > 75`) before trimming `.nvph`.
const RAM_PRESSURE_PCT: u32 = 75;
/// Minimum cooldown between completed `.nvph` trim sweeps.
const TRIM_COOLDOWN: Duration = Duration::from_secs(120);
static ACTIVITY: Mutex<Activity> = Mutex::new(Activity {
    sample: None,
    low_since: None,
});
static WORLD_READY: OnceLock<Instant> = OnceLock::new();
static LAST_COMPILE_MS: AtomicU64 = AtomicU64::new(0);
static LAST_TRIM_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Records pipeline creation/load activity so `.nvph` trimming waits for
/// at least 30 seconds of compile-idle before calling `VirtualUnlock`.
pub(crate) fn note_pipeline_activity() {
    LAST_COMPILE_MS.store(crate::host::now_ms(), Ordering::Relaxed);
}

fn compile_idle_at(now_ms: u64, last_compile_ms: u64) -> bool {
    now_ms.saturating_sub(last_compile_ms) >= COMPILE_IDLE_MS
}

fn cooldown_elapsed_at(now: Instant, last_trim: Option<Instant>) -> bool {
    last_trim.is_none_or(|prev| now.saturating_duration_since(prev) >= TRIM_COOLDOWN)
}

#[derive(Default)]
struct Activity {
    sample: Option<(Instant, u64)>,
    low_since: Option<Instant>,
}

impl Activity {
    fn observe(&mut self, now: Instant, drawn: u64) {
        if let Some((before, count)) = self.sample {
            let elapsed = now.saturating_duration_since(before);
            if elapsed < Duration::from_secs(1) {
                return;
            }
            let low = elapsed <= SAMPLE_MAX_AGE
                && drawn >= count
                && u128::from(drawn - count) * 1000 < IDLE_DRAWS_PER_SEC * elapsed.as_millis();
            if low {
                self.low_since.get_or_insert(before);
            } else {
                self.low_since = None;
            }
        }
        self.sample = Some((now, drawn));
    }

    fn idle(&self, now: Instant) -> bool {
        self.sample
            .is_some_and(|(at, _)| now.saturating_duration_since(at) <= SAMPLE_MAX_AGE)
            && self
                .low_since
                .is_some_and(|at| now.saturating_duration_since(at) >= IDLE_DWELL)
    }
}

fn quiet_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::on("LARP_DRIVER_CACHE_QUIET"))
}

/// Called at the end of the title's render-phase construction, independently
/// of the scan thread, so a short warm-cache load is remembered.
pub(crate) fn world_ready() {
    if quiet_on() {
        let _ = WORLD_READY.set(Instant::now());
    }
}

fn quiet(
    holding: bool,
    world: Option<Duration>,
    idle: bool,
    compile_idle: bool,
    ram_used_pct: Option<u32>,
    cooldown_elapsed: bool,
) -> bool {
    !holding
        && idle
        && compile_idle
        && cooldown_elapsed
        && world.is_some_and(|elapsed| elapsed >= QUIET_AFTER_WORLD)
        && ram_used_pct.is_some_and(|pct| pct > RAM_PRESSURE_PCT)
}

fn quiet_now() -> bool {
    let now = Instant::now();
    let cooldown_ok = cooldown_elapsed_at(
        now,
        *LAST_TRIM_AT.lock().unwrap_or_else(|e| e.into_inner()),
    );
    quiet(
        crate::pipeline::holding_input(),
        WORLD_READY.get().map(Instant::elapsed),
        ACTIVITY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .idle(now),
        compile_idle_at(
            crate::host::now_ms(),
            LAST_COMPILE_MS.load(Ordering::Relaxed),
        ),
        crate::host::memory_load_pct(),
        cooldown_ok,
    )
}

fn is_driver_cache(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let Some((_, file)) = path.rsplit_once("\\nvidia\\dxcache\\") else {
        return false;
    };
    !file.contains('\\') && file.ends_with(".nvph")
}

/// Samples activity once per second, starting five scans when the gate opens.
pub(crate) fn second() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if !quiet_on()
        || crate::host::on_wine()
        || !crate::host::host().is_some_and(|host| host.is_discrete_nvidia())
    {
        return;
    }
    ACTIVITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .observe(Instant::now(), crate::draw::drawn());
    if !quiet_now() {
        return;
    }
    STARTED.call_once(|| {
        if let Err(error) = std::thread::Builder::new()
            .name("larp driver cache trim".into())
            .spawn(run)
        {
            tracing::warn!(%error, "driver shader cache: could not start trim worker");
        }
    });
}

fn run() {
    let mut done = Vec::new();
    for scan in 0..LOOKS {
        if scan != 0 {
            std::thread::sleep(Duration::from_secs(SCAN_EVERY_SECS));
        }
        if !quiet_now() {
            continue;
        }
        let views = fresh(find(), &done);
        if views.is_empty() {
            continue;
        }
        let before = working_set();
        let available_before = crate::host::available_physical_ram();
        let mut attempted = 0usize;
        for view in views {
            if !quiet_now() {
                break;
            }
            if take_out_view(&view) {
                attempted = attempted.saturating_add(view.len);
                done.push(view);
            }
        }
        if attempted > 0 {
            *LAST_TRIM_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        }
        tracing::info!(
            attempted_view_mb = attempted >> 20,
            working_set_before_mb = before >> 20,
            working_set_after_mb = working_set() >> 20,
            available_before_mb = available_before.map(|n| n >> 20),
            available_after_mb = crate::host::available_physical_ram().map(|n| n >> 20),
            "driver shader cache: completed trim attempts; working-set change includes concurrent process activity"
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct View {
    base: usize,
    len: usize,
    path: String,
}

fn fresh(found: Vec<View>, done: &[View]) -> Vec<View> {
    found
        .into_iter()
        .filter(|view| view.len != 0 && !done.contains(view))
        .collect()
}

fn mapped_name(base: usize) -> Option<String> {
    use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut name = [0u16; 32768];
    // SAFETY: own process and a writable buffer with the advertised capacity.
    let n = unsafe {
        K32GetMappedFileNameW(
            GetCurrentProcess(),
            base as *const _,
            name.as_mut_ptr(),
            name.len() as u32,
        )
    } as usize;
    (n > 0 && n < name.len()).then(|| String::from_utf16_lossy(&name[..n.min(name.len())]))
}

fn region_end(base: usize, len: usize, at: usize) -> Option<usize> {
    base.checked_add(len).filter(|&next| next > at)
}

fn query(at: usize) -> Option<windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION> {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    // SAFETY: plain data filled in by the query.
    let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    (unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } != 0).then_some(m)
}

/// Query the whole allocation containing `at`, even across protection changes.
/// Cache only the API address; the mapping can change between pieces.
fn allocation_info(at: usize) -> Option<WIN32_MEMORY_REGION_INFORMATION> {
    use std::ffi::c_void;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows_sys::Win32::System::Memory::MemoryRegionInfo;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    type Query = unsafe extern "system" fn(*mut c_void, *const c_void, i32, *mut c_void, usize, *mut usize) -> i32;
    static API: OnceLock<Option<Query>> = OnceLock::new();
    let query = API.get_or_init(|| {
        if crate::host::on_wine() {
            return None;
        }
        // SAFETY: the memory API set resolves to an already loaded system
        // module and the signature matches QueryVirtualMemoryInformation.
        unsafe {
            let module = GetModuleHandleA(c"api-ms-win-core-memory-l1-1-4.dll".as_ptr().cast());
            if module.is_null() {
                return None;
            }
            let proc = GetProcAddress(module, c"QueryVirtualMemoryInformation".as_ptr().cast())?;
            Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, Query>(proc))
        }
    });
    let query = query.as_ref()?;

    let mut info = WIN32_MEMORY_REGION_INFORMATION::default();
    // SAFETY: inspects our own address space and fills the supplied structure.
    let ok = unsafe {
        query(
            GetCurrentProcess(),
            at as *const _,
            MemoryRegionInfo,
            std::ptr::from_mut(&mut info).cast(),
            size_of_val(&info),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(info)
}

fn allocation_end(base: usize, from: usize) -> Option<usize> {
    let info = allocation_info(base)?;
    let end = base.checked_add(info.RegionSize)?;
    (info.AllocationBase as usize == base && end >= from && end.is_multiple_of(PAGE)).then_some(end)
}

/// Skip the allocation in one query where possible, falling back to
/// galloping and binary search with `VirtualQuery` from `from`.
fn skip_allocation(alloc_base: usize, from: usize) -> usize {
    allocation_end(alloc_base, from).unwrap_or_else(|| walk_allocation(alloc_base, from))
}

fn walk_allocation(alloc_base: usize, from: usize) -> usize {
    let mut lo = from;
    let mut step = 64usize << 10;
    let mut hi: Option<usize> = None;
    while let Some(probe) = lo.checked_add(step) {
        if let Some(m) = query(probe)
            && m.AllocationBase as usize == alloc_base
        {
            lo = (m.BaseAddress as usize).saturating_add(m.RegionSize);
            step = step.saturating_mul(2).min(1usize << 30);
        } else {
            hi = Some(probe);
            break;
        }
    }
    let Some(mut hi) = hi else {
        return lo;
    };
    while lo < hi {
        let mid = lo + ((hi - lo) / 2);
        let aligned = mid & !(PAGE - 1);
        if aligned <= lo {
            if let Some(m) = query(lo)
                && m.AllocationBase as usize == alloc_base
            {
                lo = (m.BaseAddress as usize).saturating_add(m.RegionSize);
            }
            break;
        }
        if let Some(m) = query(aligned)
            && m.AllocationBase as usize == alloc_base
        {
            lo = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        } else {
            hi = aligned;
        }
    }
    lo
}

// memoryapi.h: MappedDataFile is bit 1, independent of other attributes.
const MAPPED_DATA_FILE: u32 = 1 << 1;

fn allocation_span(at: usize, info: &WIN32_MEMORY_REGION_INFORMATION) -> Option<(usize, bool)> {
    let end = at.checked_add(info.RegionSize)?;
    if at == 0 || info.AllocationBase as usize != at || end <= at || !end.is_multiple_of(PAGE) {
        return None;
    }
    // SAFETY: the query initializes this union; all bit patterns are valid u32s.
    let flags = unsafe { info.Anonymous.Flags };
    Some((end, flags & MAPPED_DATA_FILE != 0))
}

fn scan_region(at: usize) -> Option<(usize, bool)> {
    use windows_sys::Win32::System::Memory::MEM_MAPPED;
    if let Some(span) = allocation_info(at).and_then(|info| allocation_span(at, &info)) {
        return Some(span);
    }
    let m = query(at)?;
    let base = m.BaseAddress as usize;
    let alloc = m.AllocationBase as usize;
    let next = region_end(base, m.RegionSize, at)?;
    if alloc == 0 {
        return Some((next, false));
    }
    if m.Type == MEM_MAPPED && alloc == base && base == at {
        let len = view_len(base);
        return if len == 0 { Some((next, false)) } else { Some((base.checked_add(len)?, true)) };
    }
    Some((skip_allocation(alloc, next), false))
}

/// The views of the driver's shader cache in the process: base and length.
fn find() -> Vec<View> {
    const MIN_CACHE_REGION: usize = 4 << 20;
    let mut views = Vec::new();
    let mut at = 0usize;
    let mut steps = 0u32;
    while let Some((end, file)) = scan_region(at) {
        if end <= at {
            break;
        }
        let len = end - at;
        if file
            && len >= MIN_CACHE_REGION
            && let Some(path) = mapped_name(at).filter(|path| is_driver_cache(path))
        {
            views.push(View { base: at, len, path });
        }
        at = end;
        steps = steps.wrapping_add(1);
        if steps.is_multiple_of(128) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    views
}

/// The length of the view at `base`: its regions while they share it as
/// their allocation base (`O(log N)` or 1 syscall via [`skip_allocation`]).
fn view_len(base: usize) -> usize {
    let Some(m) = query(base) else {
        return 0;
    };
    if m.AllocationBase as usize != base {
        return 0;
    }
    let end = skip_allocation(base, (m.BaseAddress as usize).saturating_add(m.RegionSize));
    end.saturating_sub(base)
}

/// A single allocation snapshot must cover both endpoints of `[at, last]`.
fn covers_piece(
    view: &View,
    at: usize,
    last: usize,
    info: &WIN32_MEMORY_REGION_INFORMATION,
) -> bool {
    // SAFETY: the query initialized the union; all bit patterns are valid u32s.
    let flags = unsafe { info.Anonymous.Flags };
    flags & MAPPED_DATA_FILE != 0
        && info.AllocationBase as usize == view.base
        && info.RegionSize == view.len
        && view.base <= at
        && at <= last
        && view
            .base
            .checked_add(info.RegionSize)
            .is_some_and(|end| last < end)
}

fn still_view(view: &View, at: usize, last: usize) -> bool {
    // VirtualQuery can scan the whole remaining run of identical pages
    // at each endpoint, repeatedly walking the tail of a multi-GiB view.
    if let Some(info) = allocation_info(at) {
        return covers_piece(view, at, last, &info);
    }
    // Wine, older Windows, or a failed query. Never retry a known mismatch.
    [at, last].into_iter().all(|addr| {
        query(addr).is_some_and(|m| {
            m.Type == windows_sys::Win32::System::Memory::MEM_MAPPED
                && m.AllocationBase as usize == view.base
        })
    })
}

/// Revalidates the mapped file and each piece before unlocking.
/// The driver owns these mappings. A concurrent unmap after the last query
/// remains possible, and VirtualUnlock may fail for that chunk.
fn take_out_view(view: &View) -> bool {
    trim_view(view, quiet_now)
}

fn trim_view(view: &View, quiet_now: impl Fn() -> bool) -> bool {
    use windows_sys::Win32::System::Memory::VirtualUnlock;
    let Some(end) = view.base.checked_add(view.len) else {
        return false;
    };
    let mut at = view.base;
    while at < end {
        let len = PIECE.min(end - at);
        if !quiet_now()
            || !still_view(view, at, at + len - 1)
            || mapped_name(at).as_deref() != Some(view.path.as_str())
        {
            return false;
        }
        // SAFETY: the range was just queried in our process. No bytes are read
        // or written. ERROR_NOT_LOCKED is expected when trimming unlocked pages.
        unsafe { VirtualUnlock(at as *const _, len) };
        at += len;
        if at < end {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    true
}

/// The process's working set in bytes.
fn working_set() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.WorkingSetSize as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuously_busy_world_never_becomes_idle() {
        let mut activity = Activity::default();
        let now = Instant::now();
        for second in 0..=400u64 {
            let at = now + Duration::from_secs(second);
            activity.observe(at, second * 250_000);
            assert!(!activity.idle(at));
        }
    }

    #[test]
    fn idle_dwell_resets_on_busy_stale_or_reset_samples() {
        let mut activity = Activity::default();
        let now = Instant::now();
        for second in 0..=10u64 {
            let at = now + Duration::from_secs(second);
            activity.observe(at, second * 100);
            assert_eq!(activity.idle(at), second == 10);
        }
        assert!(!activity.idle(now + Duration::from_secs(14)));
        activity.observe(now + Duration::from_secs(11), 251_000);
        assert!(!activity.idle(now + Duration::from_secs(11)));
        activity.observe(now + Duration::from_secs(12), 0);
        assert!(!activity.idle(now + Duration::from_secs(12)));
        activity.observe(now + Duration::from_secs(30), 100);
        assert!(!activity.idle(now + Duration::from_secs(30)));
    }

    #[test]
    fn views_wait_for_render_phases_and_the_full_delay() {
        assert!(!quiet(false, None, true, true, Some(80), true));
        assert!(!quiet(true, Some(Duration::from_secs(600)), true, true, Some(80), true));
        assert!(!quiet(false, Some(Duration::from_secs(119)), true, true, Some(80), true));
        assert!(quiet(false, Some(QUIET_AFTER_WORLD), true, true, Some(80), true));
        assert!(!quiet(false, Some(Duration::from_secs(600)), false, true, Some(80), true));
        // A long menu session has no phase completion event.
        assert!(!quiet(false, None, true, true, Some(80), true));
        assert!(!quiet(false, Some(Duration::ZERO), true, true, Some(80), true));
        // Gate 2.3c: compile-idle >= 30 s, RAM > 75%, and 120 s cooldown.
        assert!(!quiet(false, Some(QUIET_AFTER_WORLD), true, false, Some(85), true));
        assert!(!quiet(false, Some(QUIET_AFTER_WORLD), true, true, Some(75), true));
        assert!(!quiet(false, Some(QUIET_AFTER_WORLD), true, true, None, true));
        assert!(!quiet(false, Some(QUIET_AFTER_WORLD), true, true, Some(85), false));
        assert!(quiet(false, Some(QUIET_AFTER_WORLD), true, true, Some(76), true));
        assert!(!compile_idle_at(29_999, 0));
        assert!(compile_idle_at(30_000, 0));
        let now = Instant::now();
        assert!(cooldown_elapsed_at(now, None));
        assert!(!cooldown_elapsed_at(now + Duration::from_secs(119), Some(now)));
        assert!(cooldown_elapsed_at(now + Duration::from_secs(120), Some(now)));
    }

    #[test]
    fn view_identity_includes_length_and_path_and_excludes_empty_views() {
        let view = View {
            base: 0x1000,
            len: 0x2000,
            path: "cache.nvph".into(),
        };
        assert!(fresh(vec![view.clone()], &[view.clone()]).is_empty());
        let resized = View {
            len: 0x3000,
            ..view.clone()
        };
        let renamed = View {
            path: "other.nvph".into(),
            ..view.clone()
        };
        assert_eq!(
            fresh(vec![resized.clone(), renamed.clone()], &[view.clone()]),
            vec![resized, renamed]
        );
        assert!(fresh(vec![View { len: 0, ..view }], &[]).is_empty());
    }

    #[test]
    fn region_walk_rejects_overflow_and_no_progress() {
        assert_eq!(region_end(usize::MAX, 1, 0), None);
        assert_eq!(region_end(4096, 0, 4096), None);
        assert_eq!(region_end(4096, 4096, 8192), None);
        assert_eq!(region_end(4096, 4096, 4096), Some(8192));
    }

    #[test]
    fn only_nvph_files_are_eligible() {
        assert!(!is_driver_cache(r"\Device\Volume\NVIDIA\DXCache\other.bin"));
        assert!(!is_driver_cache(
            r"\Device\Volume\NVIDIA\DXCache\nested\cache.nvph"
        ));
    }

    #[test]
    fn names_the_driver_cache() {
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DXCache\408da91c99a368bd.nvph"
        ));
        assert!(is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\NVIDIA\DxCache\0002a91c.nvph"
        ));
        assert!(!is_driver_cache(
            r"\Device\HarddiskVolume3\Users\x\AppData\Local\D3DSCache\31ef\a.dxcache-shm"
        ));
        assert!(!is_driver_cache(
            r"\Device\HarddiskVolume3\Windows\System32\locale.nls"
        ));
    }

    /// A touched view of a section is in the working set, and out of it
    /// after `take_out`; its bytes stay readable.
    #[test]
    fn takes_a_view_out_of_the_working_set() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            PAGE_READWRITE, UnmapViewOfFile,
        };
        use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const LEN: usize = 8 << 20;
        let resident = |base: usize| {
            let mut q: Vec<[usize; 2]> = (0..LEN / 4096).map(|i| [base + i * 4096, 0]).collect();
            // SAFETY: our own process; `q` holds that many entries of two words.
            assert!(
                unsafe {
                    K32QueryWorkingSetEx(
                        GetCurrentProcess(),
                        q.as_mut_ptr().cast(),
                        (q.len() * 16) as u32,
                    )
                } != 0
            );
            q.iter().filter(|e| e[1] & 1 != 0).count()
        };
        let path =
            std::env::temp_dir().join(format!("larp-drivercache-test-{}.bin", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        file.set_len(LEN as u64).unwrap();
        // SAFETY: a section of ours, mapped, written, read and unmapped here.
        unsafe {
            let section = CreateFileMappingW(
                file.as_raw_handle(),
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                LEN as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, LEN).Value as *mut u8;
            assert!(!view.is_null());
            for i in (0..LEN).step_by(4096) {
                view.add(i).write(i as u8 | 1);
            }
            let base = view as usize;
            assert_eq!(resident(base), LEN / 4096);
            assert_eq!(view_len(base), LEN);
            let identity = View {
                base,
                len: LEN,
                path: mapped_name(base).unwrap(),
            };
            assert!(!trim_view(&identity, || false));
            assert!(!trim_view(
                &View {
                    path: "a different mapping".into(),
                    ..identity.clone()
                },
                || true
            ));
            assert!(trim_view(&identity, || true));
            assert!(
                resident(base) < LEN / 4096 / 8,
                "{} pages still in the working set",
                resident(base)
            );
            assert!(
                (0..LEN)
                    .step_by(4096)
                    .all(|i| view.add(i).read() == i as u8 | 1)
            );
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view.cast() });
            CloseHandle(section);
        }
        drop(file);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn skips_a_partly_committed_reservation_without_crossing_its_end() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };

        let size = 32 * PAGE;
        // SAFETY: reserve private pages and commit only the first one.
        let ptr = unsafe { VirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, PAGE_READWRITE) };
        assert!(!ptr.is_null());
        let base = ptr as usize;
        // SAFETY: the first page lies in our reservation.
        let committed = unsafe { VirtualAlloc(ptr, PAGE, MEM_COMMIT, PAGE_READWRITE) };
        let from = base + PAGE;
        let direct = allocation_end(base, from);
        let walked = walk_allocation(base, from);
        let skipped = skip_allocation(base, from);
        let scanned = scan_region(base);
        let interior = allocation_end(from, from + PAGE);
        let too_short = allocation_end(base, base + size + PAGE);
        let private = View {
            base,
            len: size,
            path: String::new(),
        };
        let mistaken_for_file = still_view(&private, from, base + size - 1);
        // SAFETY: release the whole reservation by its original base.
        unsafe { VirtualFree(ptr, 0, MEM_RELEASE) };
        assert_eq!(committed, ptr);
        assert_eq!(walked, base + size);
        assert_eq!(skipped, walked);
        assert_eq!(scanned, Some((walked, false)));
        assert!(direct.is_none_or(|end| end == walked));
        assert_eq!(interior, None);
        assert_eq!(too_short, None);
        assert!(!mistaken_for_file);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn checks_both_endpoints_and_identity_of_large_file_views() {
        let base = 1usize << 36;
        let len = 16usize << 30;
        let end = base + len;
        let view = View {
            base,
            len,
            path: String::new(),
        };
        let mut info = WIN32_MEMORY_REGION_INFORMATION {
            AllocationBase: base as *mut _,
            RegionSize: len,
            ..Default::default()
        };
        info.Anonymous.Flags = 0b10; // MappedDataFile
        assert!(covers_piece(&view, base, end - 1, &info));
        info.Anonymous.Flags = 0b10000010;
        assert_eq!(allocation_span(base, &info), Some((end, true)));
        assert_eq!(allocation_span(base + PAGE, &info), None);
        let at = base + PIECE;
        let last = at + PIECE - 1;
        assert!(covers_piece(&view, at, last, &info));
        assert!(!covers_piece(&view, end - PAGE, end, &info));
        info.AllocationBase = (base + PAGE) as *mut _;
        assert!(!covers_piece(&view, at, last, &info));
    }
}

