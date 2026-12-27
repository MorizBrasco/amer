// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
// Per GNU GPL v3.0 (Sections 4, 5 & 7b), copies and forks must preserve this notice.
//! Two-way hybrid CPU core policy (`LARP_CORE_POLICY`, default on).
//!
//! 1. **Background driver isolation**: discovers `"D3D Background Thread*"`
//!    threads owned by this process using an exponential-backoff sweep, applies
//!    Win11 EcoQoS (best-effort) + `THREAD_PRIORITY_BELOW_NORMAL` (Win 10 & 11),
//!    and pins them to efficiency cores on hybrid CPUs so driver shader-compile
//!    bursts do not preempt render threads on performance cores.
//! 2. **Hot frame-thread protection**: explicitly clears EcoQoS throttling on
//!    AMER's frame/pacer threads (`hint_frame_thread`) without overriding
//!    `larp-hle`'s existing affinity placement.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, PROCESSOR_RELATIONSHIP, RelationProcessorCore,
    SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThread, OpenThread, SetThreadAffinityMask, SetThreadInformation,
    SetThreadPriority, THREAD_POWER_THROTTLING_CURRENT_VERSION,
    THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
    THREAD_PRIORITY_BELOW_NORMAL, THREAD_SET_INFORMATION, THREAD_SET_LIMITED_INFORMATION,
    ThreadPowerThrottling,
};

const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
const MAX_BACKOFF_SECS: u64 = 30;
const INITIAL_BACKOFF_SECS: u64 = 1;
const REDISCOVERY_BACKOFF_SECS: u64 = 2;
const WORKER_POLL_SECS: u64 = 2;

#[repr(C)]
#[allow(non_snake_case)]
struct THREADENTRY32 {
    dwSize: u32,
    cntUsage: u32,
    th32ThreadID: u32,
    th32OwnerProcessID: u32,
    tpBasePri: i32,
    tpDeltaPri: i32,
    dwFlags: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> HANDLE;
    fn Thread32First(snapshot: HANDLE, entry: *mut THREADENTRY32) -> i32;
    fn Thread32Next(snapshot: HANDLE, entry: *mut THREADENTRY32) -> i32;
}

/// RAII Win32 handle wrapper guaranteeing `CloseHandle` on every exit path.
struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn new(raw: HANDLE) -> Option<Self> {
        if raw.is_null() || raw == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(raw))
        }
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: valid handle owned exclusively by this guard.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// CPU core topology summary for group 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Topology {
    is_hybrid: bool,
    p_mask: usize,
    e_mask: usize,
    all_mask: usize,
}

/// Classifies `(efficiency_class, logical_mask)` pairs into P-core, E-core,
/// and full group-0 masks. Homogeneous CPUs (single efficiency class) yield
/// `is_hybrid = false` with `all_mask` populated so gameplay-only background
/// isolation can still cap `"D3D Background Thread*"` on `>= 6`-thread CPUs.
fn classify_cores(cores: &[(u8, usize)]) -> Topology {
    if cores.is_empty() {
        return Topology {
            is_hybrid: false,
            p_mask: 0,
            e_mask: 0,
            all_mask: 0,
        };
    }
    let all_mask = cores.iter().fold(0usize, |acc, &(_, mask)| acc | mask);
    let min_class = cores.iter().map(|&(c, _)| c).min().unwrap_or(0);
    let max_class = cores.iter().map(|&(c, _)| c).max().unwrap_or(0);
    if min_class == max_class {
        return Topology {
            is_hybrid: false,
            p_mask: 0,
            e_mask: 0,
            all_mask,
        };
    }
    let mut p_mask = 0usize;
    let mut e_mask = 0usize;
    for &(class, mask) in cores {
        if class == max_class {
            p_mask |= mask;
        } else if class == min_class {
            e_mask |= mask;
        }
    }
    Topology {
        is_hybrid: p_mask != 0 && e_mask != 0,
        p_mask,
        e_mask,
        all_mask,
    }
}

/// On homogeneous (non-hybrid) CPUs with `>= 6` logical processors in group 0,
/// picks the highest `max(2, total / 6)` logical processors for isolating
/// `"D3D Background Thread*"` during active gameplay. Returns `0` on `< 6`
/// logical processors so quad-thread CPUs stay unrestricted.
fn non_hybrid_background_mask(all_mask: usize) -> usize {
    let total = all_mask.count_ones() as usize;
    if total < 6 {
        return 0;
    }
    let want = (total / 6).max(2);
    let mut mask = 0usize;
    let mut picked = 0usize;
    for bit in (0..usize::BITS as usize).rev() {
        let b = 1usize << bit;
        if (all_mask & b) != 0 {
            mask |= b;
            picked += 1;
            if picked >= want {
                break;
            }
        }
    }
    mask
}

/// Non-hybrid background affinity isolation engages only during active gameplay
/// (past menu hold and idle pipeline workers), restoring full CPU affinity
/// during loading screens and shader compilation bursts.
fn should_limit_non_hybrid(world_seen: bool, holding_input: bool, making: u64) -> bool {
    world_seen && !holding_input && making == 0
}

/// Parses variable-length `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` records
/// using each record's 8-byte header (`Relationship` + `Size`) rather than the
/// full union size, so trailing 48-byte `RelationProcessorCore` entries are
/// never dropped or read past the buffer end.
fn parse_processor_core_records(buf: &[u8]) -> Vec<(u8, usize)> {
    const HEADER_SIZE: usize = 8;
    let proc_min = HEADER_SIZE + std::mem::size_of::<PROCESSOR_RELATIONSHIP>();
    let mut cores = Vec::new();
    let mut offset = 0usize;
    while offset + HEADER_SIZE <= buf.len() {
        let rel = i32::from_ne_bytes([buf[offset], buf[offset + 1], buf[offset + 2], buf[offset + 3]]);
        let step = u32::from_ne_bytes([
            buf[offset + 4],
            buf[offset + 5],
            buf[offset + 6],
            buf[offset + 7],
        ]) as usize;
        if step < HEADER_SIZE || offset + step > buf.len() {
            break;
        }
        if rel == RelationProcessorCore && step >= proc_min {
            // SAFETY: `offset + HEADER_SIZE + size_of::<PROCESSOR_RELATIONSHIP>() <= offset + step <= buf.len()`.
            let proc = unsafe {
                std::ptr::read_unaligned(
                    buf.as_ptr()
                        .add(offset + HEADER_SIZE)
                        .cast::<PROCESSOR_RELATIONSHIP>(),
                )
            };
            if proc.GroupCount >= 1 && proc.GroupMask[0].Group == 0 {
                cores.push((proc.EfficiencyClass, proc.GroupMask[0].Mask));
            }
        }
        offset += step;
    }
    cores
}

fn query_topology() -> Topology {
    let mut len: u32 = 0;
    // SAFETY: size query with null buffer and valid length pointer.
    unsafe {
        GetLogicalProcessorInformationEx(RelationProcessorCore, std::ptr::null_mut(), &mut len);
    }
    if len == 0 {
        return Topology {
            is_hybrid: false,
            p_mask: 0,
            e_mask: 0,
            all_mask: 0,
        };
    }
    let mut buf = vec![0u8; len as usize];
    // SAFETY: buffer is sized to `len` bytes as requested by the first call.
    let ok = unsafe {
        GetLogicalProcessorInformationEx(
            RelationProcessorCore,
            buf.as_mut_ptr().cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>(),
            &mut len,
        )
    };
    if ok == 0 {
        return Topology {
            is_hybrid: false,
            p_mask: 0,
            e_mask: 0,
            all_mask: 0,
        };
    }
    let total = (len as usize).min(buf.len());
    let cores = parse_processor_core_records(&buf[..total]);
    classify_cores(&cores)
}

fn topology() -> Topology {
    static TOPO: OnceLock<Topology> = OnceLock::new();
    *TOPO.get_or_init(|| {
        let topo = query_topology();
        tracing::info!(
            hybrid = topo.is_hybrid,
            p_mask = format_args!("{:#x}", topo.p_mask),
            e_mask = format_args!("{:#x}", topo.e_mask),
            "corepolicy: detected CPU topology"
        );
        topo
    })
}

fn parse_enabled(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => false,
        _ => true,
    }
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("LARP_CORE_POLICY").ok();
        parse_enabled(val.as_deref())
    })
}

fn is_d3d_background_thread(name: &str) -> bool {
    name.len() >= 21 && name[..21].eq_ignore_ascii_case("D3D Background Thread")
}

fn next_backoff_secs(current: u64, found_new: bool) -> u64 {
    if found_new {
        REDISCOVERY_BACKOFF_SECS
    } else {
        current.saturating_mul(2).clamp(INITIAL_BACKOFF_SECS, MAX_BACKOFF_SECS)
    }
}

/// Applies Win11 EcoQoS (when supported), below-normal priority, and optional
/// affinity pinning to a single background driver thread, returning its owned
/// handle for future affinity updates.
fn demote_background_thread(tid: u32, affinity_mask: usize) -> Option<OwnedHandle> {
    // SAFETY: opens target thread with minimal set-information rights; RAII closes it.
    let handle = OwnedHandle::new(unsafe {
        OpenThread(THREAD_SET_INFORMATION | THREAD_SET_LIMITED_INFORMATION, 0, tid)
    })?;
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    };
    // SAFETY: valid handle and initialized `THREAD_POWER_THROTTLING_STATE`;
    // gracefully ignored on Windows 10 where EcoQoS is unsupported.
    unsafe {
        let _ = SetThreadInformation(
            handle.raw(),
            ThreadPowerThrottling,
            (&raw const state).cast::<c_void>(),
            std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        );
        let _ = SetThreadPriority(handle.raw(), THREAD_PRIORITY_BELOW_NORMAL);
        if affinity_mask != 0 {
            let _ = SetThreadAffinityMask(handle.raw(), affinity_mask);
        }
    }
    Some(handle)
}

/// Disables EcoQoS throttling on the current hot frame/pacer thread so Windows 11
/// Thread Director keeps it on performance cores without altering affinity.
pub(crate) fn hint_frame_thread() {
    if !enabled() {
        return;
    }
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: pseudo-handle for current thread and valid state struct.
    unsafe {
        let _ = SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            (&raw const state).cast::<c_void>(),
            std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

fn snapshot_process_threads(pid: u32) -> Option<Vec<u32>> {
    // SAFETY: toolhelp snapshot guarded by RAII `OwnedHandle`.
    let snap = OwnedHandle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
    let mut live = Vec::new();
    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        cntUsage: 0,
        th32ThreadID: 0,
        th32OwnerProcessID: 0,
        tpBasePri: 0,
        tpDeltaPri: 0,
        dwFlags: 0,
    };
    // SAFETY: `entry.dwSize` is initialized and `snap` is a valid snapshot handle.
    if unsafe { Thread32First(snap.raw(), &mut entry) } != 0 {
        loop {
            if entry.th32OwnerProcessID == pid {
                live.push(entry.th32ThreadID);
            }
            entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
            if unsafe { Thread32Next(snap.raw(), &mut entry) } == 0 {
                break;
            }
        }
    }
    Some(live)
}

/// Non-hybrid CPU affinity pinning (`LARP_COREPOLICY_NONHYBRID=1`, default OFF).
/// Keeping homogeneous CPUs (e.g. AMD Ryzen) unrestricted matches `v6.1.0` and
/// avoids starving driver background threads on non-hybrid architectures.
fn non_hybrid_pin_enabled() -> bool {
    std::env::var("LARP_COREPOLICY_NONHYBRID")
        .ok()
        .map(|v| {
            let s = v.trim();
            s == "1"
                || s.eq_ignore_ascii_case("on")
                || s.eq_ignore_ascii_case("true")
                || s.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(false)
}

fn worker_loop() {
    // SAFETY: pseudo-handle for this background worker thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let topo = topology();
    let non_hybrid_bg = if topo.is_hybrid || !non_hybrid_pin_enabled() {
        0
    } else {
        non_hybrid_background_mask(topo.all_mask)
    };
    let pid = unsafe { GetCurrentProcessId() };
    let mut seen: HashSet<u32> = HashSet::new();
    let mut unnamed_once: HashSet<u32> = HashSet::new();
    let mut tracked: HashMap<u32, (OwnedHandle, usize)> = HashMap::new();
    let mut backoff_secs = INITIAL_BACKOFF_SECS;
    let mut next_snapshot = Instant::now();
    let mut world_seen = false;

    loop {
        let holding = crate::pipeline::holding_input();
        if !world_seen && !holding && crate::frame::current() >= 60 {
            world_seen = true;
        }
        let target_mask = if topo.is_hybrid {
            topo.e_mask
        } else if non_hybrid_bg != 0 {
            if should_limit_non_hybrid(world_seen, holding, crate::pipeline::making()) {
                non_hybrid_bg
            } else {
                topo.all_mask
            }
        } else {
            0
        };

        // Update affinity of already-tracked D3D background threads whenever the
        // phase changes (loading/compile <-> gameplay on non-hybrid CPUs).
        if target_mask != 0 {
            for (handle, cur_mask) in tracked.values_mut() {
                if *cur_mask != target_mask {
                    // SAFETY: valid owned thread handle with THREAD_SET_INFORMATION.
                    let prev = unsafe { SetThreadAffinityMask(handle.raw(), target_mask) };
                    if prev != 0 {
                        *cur_mask = target_mask;
                    }
                }
            }
        }

        let now = Instant::now();
        if now >= next_snapshot {
            if let Some(live) = snapshot_process_threads(pid) {
                let live_set: HashSet<u32> = live.iter().copied().collect();
                seen.retain(|tid| live_set.contains(tid));
                unnamed_once.retain(|tid| live_set.contains(tid));
                tracked.retain(|tid, _| live_set.contains(tid));

                let mut newly_isolated = 0u32;
                for tid in live {
                    if seen.contains(&tid) || tracked.contains_key(&tid) {
                        continue;
                    }
                    let name = crate::stall::name_of(tid);
                    if is_d3d_background_thread(&name) {
                        if let Some(handle) = demote_background_thread(tid, target_mask) {
                            tracked.insert(tid, (handle, target_mask));
                            seen.insert(tid);
                            unnamed_once.remove(&tid);
                            newly_isolated += 1;
                        }
                    } else if !name.is_empty() {
                        seen.insert(tid);
                        unnamed_once.remove(&tid);
                    } else if !unnamed_once.insert(tid) {
                        // Still unnamed on second snapshot: cache to skip future OpenThread calls.
                        seen.insert(tid);
                        unnamed_once.remove(&tid);
                    }
                }
                if newly_isolated > 0 {
                    tracing::info!(
                        newly_isolated,
                        total = tracked.len(),
                        e_core_pin = topo.is_hybrid && topo.e_mask != 0,
                        non_hybrid_pin = !topo.is_hybrid && non_hybrid_bg != 0,
                        "corepolicy: isolated D3D background driver threads"
                    );
                }
                backoff_secs = next_backoff_secs(backoff_secs, newly_isolated > 0);
            } else {
                backoff_secs = MAX_BACKOFF_SECS;
            }
            next_snapshot = Instant::now() + Duration::from_secs(backoff_secs);
        }

        let sleep_for = if !topo.is_hybrid && non_hybrid_bg != 0 {
            Duration::from_secs(WORKER_POLL_SECS).min(next_snapshot.saturating_duration_since(Instant::now()))
        } else {
            next_snapshot.saturating_duration_since(Instant::now())
        };
        std::thread::sleep(sleep_for.max(Duration::from_millis(250)));
    }
}

/// Called once per second from the host's 1-second housekeeping tick.
/// Spawns a single low-priority background thread (`larp-corepolicy`) once so
/// `CreateToolhelp32Snapshot` / `OpenThread` never execute on the Present thread.
pub(crate) fn sweep_second() {
    if !enabled() || crate::host::on_wine() {
        return;
    }
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        if let Err(err) = std::thread::Builder::new().name("larp-corepolicy".into()).spawn(worker_loop) {
            tracing::warn!(error = %err, "corepolicy: failed to start background thread");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_cores_detects_hybrid_and_homogeneous() {
        // 6 P-cores (class 1, HT pairs) + 4 E-cores (class 0) like i7-13620H.
        let hybrid = [
            (1, 0b0000_0000_0000_0011),
            (1, 0b0000_0000_0000_1100),
            (0, 0b0001_0000_0000_0000),
            (0, 0b0010_0000_0000_0000),
        ];
        let t = classify_cores(&hybrid);
        assert!(t.is_hybrid);
        assert_eq!(t.p_mask, 0b0000_0000_0000_1111);
        assert_eq!(t.e_mask, 0b0011_0000_0000_0000);

        // Uniform 4-core CPU (all class 0): must NOT pin affinity.
        let uniform = [(0, 0b0001), (0, 0b0010), (0, 0b0100), (0, 0b1000)];
        let u = classify_cores(&uniform);
        assert!(!u.is_hybrid);
        assert_eq!(u.p_mask, 0);
        assert_eq!(u.e_mask, 0);
        assert_eq!(u.all_mask, 0b1111);
    }

    #[test]
    fn non_hybrid_background_mask_and_phase_gating() {
        // 4 logical CPUs stay unrestricted.
        assert_eq!(non_hybrid_background_mask(0b1111), 0);
        // 6 logical CPUs pick top 2.
        assert_eq!(non_hybrid_background_mask(0b0011_1111), 0b0011_0000);
        // 8 logical CPUs pick top 2.
        assert_eq!(non_hybrid_background_mask(0x00ff), 0x00c0);
        // 12 logical CPUs pick top 2.
        assert_eq!(non_hybrid_background_mask(0x0fff), 0x0c00);
        // 24 logical CPUs pick top 4.
        assert_eq!(non_hybrid_background_mask(0x00ff_ffff), 0x00f0_0000);

        // Non-hybrid affinity cap only applies in active play with idle workers.
        assert!(!should_limit_non_hybrid(false, false, 0));
        assert!(!should_limit_non_hybrid(true, true, 0));
        assert!(!should_limit_non_hybrid(true, false, 1));
        assert!(should_limit_non_hybrid(true, false, 0));
    }

    #[test]
    fn background_thread_matcher_is_precise() {
        assert!(is_d3d_background_thread("D3D Background Thread 0"));
        assert!(is_d3d_background_thread("d3d background thread"));
        assert!(!is_d3d_background_thread("D3D12 Render Thread"));
        assert!(!is_d3d_background_thread(""));
    }

    #[test]
    fn backoff_schedule_grows_and_resets_cleanly() {
        assert_eq!(next_backoff_secs(1, false), 2);
        assert_eq!(next_backoff_secs(2, false), 4);
        assert_eq!(next_backoff_secs(16, false), 30);
        assert_eq!(next_backoff_secs(30, false), 30);
        assert_eq!(next_backoff_secs(30, true), 2);
    }

    #[test]
    fn env_policy_parsing() {
        assert!(parse_enabled(None));
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some("on")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("off")));
        assert!(!parse_enabled(Some("FALSE")));
    }

    #[test]
    fn parse_processor_core_records_keeps_trailing_48_byte_ecore() {
        let rec_size = 8 + std::mem::size_of::<PROCESSOR_RELATIONSHIP>();
        let mut buf = Vec::new();
        // 6 P-cores (bits 0..11 = 0xfff) + 4 E-cores (bits 12..15 = 0xf000)
        let specs: &[(u8, usize)] = &[
            (1, 0b0000_0000_0000_0011),
            (1, 0b0000_0000_0000_1100),
            (1, 0b0000_0000_0011_0000),
            (1, 0b0000_0000_1100_0000),
            (1, 0b0000_0011_0000_0000),
            (1, 0b0000_1100_0000_0000),
            (0, 0x1000),
            (0, 0x2000),
            (0, 0x4000),
            (0, 0x8000),
        ];
        for &(eff, mask) in specs {
            buf.extend_from_slice(&RelationProcessorCore.to_ne_bytes());
            buf.extend_from_slice(&(rec_size as u32).to_ne_bytes());
            let mut proc: PROCESSOR_RELATIONSHIP = unsafe { std::mem::zeroed() };
            proc.EfficiencyClass = eff;
            proc.GroupCount = 1;
            proc.GroupMask[0].Group = 0;
            proc.GroupMask[0].Mask = mask;
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    (&raw const proc).cast::<u8>(),
                    std::mem::size_of::<PROCESSOR_RELATIONSHIP>(),
                )
            };
            buf.extend_from_slice(bytes);
        }
        let cores = parse_processor_core_records(&buf);
        let topo = classify_cores(&cores);
        assert!(topo.is_hybrid);
        assert_eq!(topo.p_mask, 0x0fff);
        assert_eq!(topo.e_mask, 0xf000);
    }

    #[test]
    fn live_host_topology_has_non_zero_cores_when_hybrid() {
        let topo = query_topology();
        if topo.is_hybrid {
            assert_ne!(topo.p_mask, 0);
            assert_ne!(topo.e_mask, 0);
            // On hybrid CPUs with 4+ E-cores, all trailing E-cores must be present.
            assert_eq!(topo.p_mask & topo.e_mask, 0);
        }
    }
}
