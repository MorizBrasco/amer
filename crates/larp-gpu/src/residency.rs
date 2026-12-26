//! WDDM video-memory residency priorities (`ID3D12Device1::SetResidencyPriority`).
//!
//! By default every D3D12 heap and committed resource receives
//! `D3D12_RESIDENCY_PRIORITY_NORMAL`. On 6–12 GiB GPUs under memory pressure,
//! WDDM's video memory manager (`VidMm`) treats render targets, depth-stencil
//! buffers, frame-generation surfaces, and GPU work heaps the same as cold
//! streamed textures or system-memory staging buffers, causing eviction stalls
//! when hot frame resources are paged out across PCIe.
//!
//! This module assigns a four-tier priority hierarchy strictly within D3D12's
//! guaranteed non-privileged range (`LOW`..=`HIGH`; `MAXIMUM` is avoided per
//! Microsoft's D3D12 guidance because it is not guaranteed on all systems):
//!
//! - [`Priority::Critical`] (`D3D12_RESIDENCY_PRIORITY_HIGH`, `0xA001_0000`):
//!   committed render targets, depth-stencil textures and active depth twins,
//!   committed unordered-access textures and shader-writable card buffers,
//!   ray-tracing acceleration/scratch buffers, frame generation and sharpening
//!   surfaces, card-local buffer heaps (`heaps::Kind::Card`), and CPU-visible
//!   VRAM (`GPU_UPLOAD` / NVAPI CVV) allocations.
//! - [`Priority::Elevated`] (`0x9000_0000`, midpoint between `NORMAL` and `HIGH`):
//!   reserved intermediate tier strictly above WDDM `NORMAL` and below `HIGH`.
//! - *(Untouched WDDM default `NORMAL`, `0x7800_0000`)*: read-only streamed and
//!   sampled textures, so WDDM trims cold streamed textures before hot targets.
//! - [`Priority::Low`] (`D3D12_RESIDENCY_PRIORITY_LOW`, `0x5000_0000`):
//!   system-memory upload, read-back, and shared staging heaps/buffers.
//!
//! Note: D3D12 requires `SetResidencyPriority` to be called on committed
//! resources or on the owning `ID3D12Heap` (never on placed resources).
//!
//! Enabled by default; set `LARP_RESIDENCY_PRIORITY=0` (or `off`/`false`/`no`)
//! to disable for A/B testing.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESIDENCY_PRIORITY, D3D12_RESIDENCY_PRIORITY_HIGH, D3D12_RESIDENCY_PRIORITY_LOW,
    ID3D12Device, ID3D12Device1, ID3D12Heap, ID3D12Pageable, ID3D12Resource,
};
use windows::core::Interface;

/// Midpoint between `D3D12_RESIDENCY_PRIORITY_NORMAL` (`0x7800_0000`) and
/// `D3D12_RESIDENCY_PRIORITY_HIGH` (`0xA001_0000`).
const PRIORITY_ELEVATED: D3D12_RESIDENCY_PRIORITY = D3D12_RESIDENCY_PRIORITY(0x9000_0000_u32 as i32);

/// Residency tier for a committed resource or `ID3D12Heap`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Priority {
    /// Render targets, depth-stencil buffers, frame-gen/sharpening surfaces,
    /// and card-local buffer heaps (`D3D12_RESIDENCY_PRIORITY_HIGH`).
    Critical,
    /// Shader-writable UAV textures and buffers on `<= 4 GiB` cards (strictly
    /// above WDDM `NORMAL` streamed textures, below `Critical` RT/DS/RTAS).
    Elevated,
    /// System-memory upload, read-back, and shared staging allocations
    /// (`D3D12_RESIDENCY_PRIORITY_LOW`).
    Low,
}

impl Priority {
    #[inline]
    pub(crate) const fn raw(self) -> D3D12_RESIDENCY_PRIORITY {
        match self {
            Self::Critical => D3D12_RESIDENCY_PRIORITY_HIGH,
            Self::Elevated => PRIORITY_ELEVATED,
            Self::Low => D3D12_RESIDENCY_PRIORITY_LOW,
        }
    }

    #[inline]
    const fn bucket(self) -> usize {
        match self {
            Self::Critical => 0,
            Self::Elevated => 1,
            Self::Low => 2,
        }
    }
}

/// Applied residency priority calls by tier (`[Critical, Elevated, Low]`) plus failures.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Cleared once if the runtime reports `ID3D12Device1` / `SetResidencyPriority` unsupported.
static SUPPORTED: AtomicBool = AtomicBool::new(true);

fn flag_on(value: Option<&std::ffi::OsStr>) -> bool {
    value
        .and_then(|v| v.to_str())
        .map(str::trim)
        .is_none_or(|v| {
            v != "0"
                && !v.eq_ignore_ascii_case("off")
                && !v.eq_ignore_ascii_case("false")
                && !v.eq_ignore_ascii_case("no")
        })
}

/// Whether WDDM residency priority tagging is active (`LARP_RESIDENCY_PRIORITY`, default on).
#[inline]
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = flag_on(std::env::var_os("LARP_RESIDENCY_PRIORITY").as_deref());
        tracing::info!(on, "residency: WDDM tiered residency priorities (LARP_RESIDENCY_PRIORITY)");
        on
    })
}

/// Residency priority for shader-writable UAV surfaces and buffers:
/// `Priority::Elevated` on `<= 4 GiB` cards (`0 < dedicated < CARD_4GB_UNDER`)
/// so WDDM does not pin excessive UAVs at `Critical` ahead of streamed textures,
/// and `Priority::Critical` on `>= 6 GiB` (or unknown `0`) cards.
#[inline]
pub(crate) const fn uav_priority_for(dedicated: u64) -> Priority {
    if dedicated > 0 && dedicated < crate::cardmem::CARD_4GB_UNDER {
        Priority::Elevated
    } else {
        Priority::Critical
    }
}

/// Runtime wrapper around [`uav_priority_for`] using the active adapter's
/// dedicated VRAM size.
#[inline]
pub(crate) fn uav_priority() -> Priority {
    uav_priority_for(crate::cardmem::dedicated_memory_bytes())
}

/// Classifies a committed texture's `D3D12_RESOURCE_FLAGS` bitmask into a
/// residency tier for an adapter with `dedicated` bytes of local VRAM, or
/// `None` to leave read-only/streamed textures at WDDM's default `NORMAL`.
///
/// Bit definitions match `D3D12_RESOURCE_FLAGS`:
/// `0x1` = `ALLOW_RENDER_TARGET`, `0x2` = `ALLOW_DEPTH_STENCIL`,
/// `0x4` = `ALLOW_UNORDERED_ACCESS`.
#[inline]
pub(crate) const fn for_texture_flags_for(flags: u32, dedicated: u64) -> Option<Priority> {
    const ALLOW_RENDER_TARGET: u32 = 1;
    const ALLOW_DEPTH_STENCIL: u32 = 2;
    const ALLOW_UNORDERED_ACCESS: u32 = 4;
    if flags & (ALLOW_RENDER_TARGET | ALLOW_DEPTH_STENCIL) != 0 {
        Some(Priority::Critical)
    } else if flags & ALLOW_UNORDERED_ACCESS != 0 {
        Some(uav_priority_for(dedicated))
    } else {
        None
    }
}

/// Classifies a committed texture's `D3D12_RESOURCE_FLAGS` bitmask for the
/// active adapter.
#[inline]
pub(crate) fn for_texture_flags(flags: u32) -> Option<Priority> {
    for_texture_flags_for(flags, crate::cardmem::dedicated_memory_bytes())
}

/// Whether idle depth/shadow colour twins (`resource::Twin`) should be demoted
/// from `Priority::Critical` to `Priority::Low` after sitting untouched.
///
/// Active twins touched recently stay `Priority::Critical` in local VRAM, while
/// cold twins (e.g. ~300 unused shadow-map twins out of 312) yield WDDM
/// residency priority under memory pressure instead of evicting visible textures.
///
/// `LARP_TWIN_DEMOTE=0|off` disables; `1|on|force` enables on every card;
/// unset (default) enables automatically on `<= 4 GiB` GPUs and on larger GPUs
/// whenever `cardmem::over_target()` is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TwinDemotePolicy {
    Off,
    Auto,
    Force,
}

pub(crate) fn twin_demote_policy_from(raw: Option<&str>) -> TwinDemotePolicy {
    match raw.map(str::trim) {
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("no") =>
        {
            TwinDemotePolicy::Off
        }
        Some(v)
            if v == "1"
                || v.eq_ignore_ascii_case("on")
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("yes")
                || v.eq_ignore_ascii_case("force") =>
        {
            TwinDemotePolicy::Force
        }
        _ => TwinDemotePolicy::Auto,
    }
}

pub(crate) fn should_demote_cold_twins_for(policy: TwinDemotePolicy, dedicated: u64, over_target: bool) -> bool {
    match policy {
        TwinDemotePolicy::Off => false,
        TwinDemotePolicy::Force => true,
        TwinDemotePolicy::Auto => {
            (dedicated > 0 && dedicated < crate::cardmem::CARD_4GB_UNDER) || over_target
        }
    }
}

pub(crate) fn should_demote_cold_twins() -> bool {
    static POLICY: OnceLock<TwinDemotePolicy> = OnceLock::new();
    let policy = *POLICY.get_or_init(|| {
        let p = twin_demote_policy_from(std::env::var("LARP_TWIN_DEMOTE").ok().as_deref());
        tracing::info!(policy = ?p, "residency: active-set cold depth-twin demotion (LARP_TWIN_DEMOTE)");
        p
    });
    should_demote_cold_twins_for(
        policy,
        crate::cardmem::dedicated_memory_bytes(),
        crate::cardmem::near_budget(),
    )
}

/// Whether cold idle depth-colour twins outside `LAYOUT_UNORDERED_ACCESS`
/// (with zero in-flight GPU references) should be explicitly evicted via
/// `ID3D12Device::Evict` to reclaim local VRAM until their next UAV barrier.
///
/// `LARP_TWIN_EVICT=0|off` disables; `1|on|force` enables on every card;
/// unset (default) enables automatically on `< 7 GiB` cards (4–6 GB VRAM) and
/// on larger cards whenever `cardmem::near_budget()` is active.
pub(crate) fn should_evict_cold_twins_for(policy: TwinDemotePolicy, dedicated: u64, near_budget: bool) -> bool {
    match policy {
        TwinDemotePolicy::Off => false,
        TwinDemotePolicy::Force => true,
        TwinDemotePolicy::Auto => {
            (dedicated > 0 && dedicated < crate::cardmem::TINY_CARD_UNDER) || near_budget
        }
    }
}

pub(crate) fn should_evict_cold_twins() -> bool {
    static POLICY: OnceLock<TwinDemotePolicy> = OnceLock::new();
    let policy = *POLICY.get_or_init(|| {
        let p = twin_demote_policy_from(std::env::var("LARP_TWIN_EVICT").ok().as_deref());
        tracing::info!(policy = ?p, "residency: barrier-bracketed cold depth-twin eviction (LARP_TWIN_EVICT)");
        p
    });
    should_evict_cold_twins_for(
        policy,
        crate::cardmem::dedicated_memory_bytes(),
        crate::cardmem::near_budget(),
    )
}

/// Explicitly evicts committed `resources` from local VRAM (`ID3D12Device::Evict`).
///
/// # Safety contract
/// Callers must guarantee every resource is a committed pageable with residency
/// refcount 1, has zero in-flight GPU command list references, and is serialized
/// against concurrent wake paths (e.g. via `Twin::wake_lock`).
pub(crate) fn evict_resources(device: &ID3D12Device, resources: &[ID3D12Resource]) -> bool {
    if resources.is_empty() || !enabled() {
        return false;
    }
    let pageables: Vec<Option<ID3D12Pageable>> = resources.iter().map(|r| r.cast::<ID3D12Pageable>().ok()).collect();
    if pageables.iter().any(Option::is_none) {
        return false;
    }
    // SAFETY: live committed pageables guaranteed idle and serialized by caller.
    match unsafe { device.Evict(&pageables) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::debug!(error = %e, count = pageables.len(), "residency: Evict failed (said once)");
            }
            false
        }
    }
}

/// Restores previously evicted committed `resources` back to `Priority::Critical`
/// and makes them resident again. When `sync` is false, prefers asynchronous
/// `EnqueueMakeResident` (`crate::async_residency::enqueue`, 0 ms CPU stall,
/// GPU queue-gated before submission) and falls back to synchronous `MakeResident`.
pub(crate) fn wake_evicted_resources(device: &ID3D12Device, resources: &[ID3D12Resource], sync: bool) {
    if resources.is_empty() {
        return;
    }
    set_resources_batch(device, resources, Priority::Critical);
    let mut sync_fallback: Vec<Option<ID3D12Pageable>> = Vec::new();
    for res in resources {
        if !sync && crate::async_residency::enqueue(device, res) {
            continue;
        }
        if let Ok(pageable) = res.cast::<ID3D12Pageable>() {
            sync_fallback.push(Some(pageable));
        }
    }
    if !sync_fallback.is_empty() {
        // SAFETY: live committed pageables whose residency refcount was dropped by `evict_resources`.
        if let Err(e) = unsafe { device.MakeResident(&sync_fallback) } {
            tracing::warn!(error = %e, count = sync_fallback.len(), "residency: wake MakeResident failed");
        }
    }
}

/// Sets the WDDM residency priority of a **committed** `ID3D12Resource`.
///
/// Must not be called on placed resources (call [`set_heap`] on their owning
/// `ID3D12Heap` instead).
pub(crate) fn set_resource(device: &ID3D12Device, resource: &ID3D12Resource, priority: Priority) {
    if !enabled() || !SUPPORTED.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(pageable) = resource.cast::<ID3D12Pageable>() {
        set_pageable(device, &pageable, priority);
    }
}

/// Sets the WDDM residency priority of a batch of **committed** `ID3D12Resource`s
/// in a single `ID3D12Device1::SetResidencyPriority` kernel call.
pub(crate) fn set_resources_batch(device: &ID3D12Device, resources: &[ID3D12Resource], priority: Priority) {
    if resources.is_empty() || !enabled() || !SUPPORTED.load(Ordering::Relaxed) {
        return;
    }
    let pageables: Vec<ID3D12Pageable> = resources.iter().filter_map(|r| r.cast::<ID3D12Pageable>().ok()).collect();
    set_pageables_batch(device, &pageables, priority);
}

/// Promotes previously demoted, currently idle committed resources back to
/// `Priority::Critical` and cycles `Evict` -> `MakeResident` so WDDM migrates
/// any paged-out allocations back into local VRAM before they are recorded into
/// a command list.
///
/// # Safety contract
/// Callers must only invoke this on resources guaranteed idle on the GPU (no
/// in-flight command list referencing them) and serialized against concurrent
/// recording threads touching the same resource.
pub(crate) fn repin_resident(device: &ID3D12Device, resources: &[ID3D12Resource]) {
    if resources.is_empty() || !enabled() || !SUPPORTED.load(Ordering::Relaxed) {
        return;
    }
    set_resources_batch(device, resources, Priority::Critical);
    let pageables: Vec<Option<ID3D12Pageable>> = resources.iter().map(|r| r.cast::<ID3D12Pageable>().ok()).collect();
    if pageables.iter().any(Option::is_none) {
        return;
    }
    // SAFETY: live committed pageables guaranteed idle by caller; `MakeResident`
    // immediately balances `Evict` before any command list records these resources.
    unsafe {
        if device.Evict(&pageables).is_ok()
            && let Err(e) = device.MakeResident(&pageables)
        {
            tracing::warn!(error = %e, count = pageables.len(), "residency: repin MakeResident failed");
        }
    }
}

/// Sets the WDDM residency priority of an `ID3D12Heap` (covering all resources
/// placed inside it).
pub(crate) fn set_heap(device: &ID3D12Device, heap: &ID3D12Heap, priority: Priority) {
    if !enabled() || !SUPPORTED.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(pageable) = heap.cast::<ID3D12Pageable>() {
        set_pageable(device, &pageable, priority);
    }
}

/// Sets the WDDM residency priority of a batch of `ID3D12Heap`s in a single
/// `ID3D12Device1::SetResidencyPriority` kernel call.
pub(crate) fn set_heaps_batch(device: &ID3D12Device, heaps: &[ID3D12Heap], priority: Priority) {
    if heaps.is_empty() || !enabled() || !SUPPORTED.load(Ordering::Relaxed) {
        return;
    }
    let pageables: Vec<ID3D12Pageable> = heaps.iter().filter_map(|h| h.cast::<ID3D12Pageable>().ok()).collect();
    set_pageables_batch(device, &pageables, priority);
}

fn set_pageable(device: &ID3D12Device, pageable: &ID3D12Pageable, priority: Priority) {
    set_pageables_batch(device, std::slice::from_ref(pageable), priority);
}

fn set_pageables_batch(device: &ID3D12Device, pageables: &[ID3D12Pageable], priority: Priority) {
    if pageables.is_empty() {
        return;
    }
    let Ok(device1) = device.cast::<ID3D12Device1>() else {
        if SUPPORTED.swap(false, Ordering::Relaxed) {
            tracing::info!("residency: ID3D12Device1 unavailable; leaving default residency priorities");
        }
        return;
    };
    let objects: Vec<Option<ID3D12Pageable>> = pageables.iter().map(|p| Some(p.clone())).collect();
    let priorities = vec![priority.raw(); objects.len()];
    let count = u32::try_from(objects.len()).unwrap_or(u32::MAX);
    // SAFETY: `objects` and `priorities` have identical length `count` backed by live pageables.
    let result = unsafe { device1.SetResidencyPriority(count, objects.as_ptr(), priorities.as_ptr()) };
    match result {
        Ok(()) => {
            COUNTS[priority.bucket()].fetch_add(u64::from(count), Ordering::Relaxed);
        }
        Err(e) if e.code() == E_NOTIMPL || e.code() == E_NOINTERFACE => {
            if SUPPORTED.swap(false, Ordering::Relaxed) {
                tracing::info!(error = %e, "residency: SetResidencyPriority unsupported; leaving default priorities");
            }
        }
        Err(e) => {
            COUNTS[3].fetch_add(1, Ordering::Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::debug!(error = %e, ?priority, count, "residency: SetResidencyPriority failed (said once)");
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn counts() -> [u64; 4] {
    [
        COUNTS[0].load(Ordering::Relaxed),
        COUNTS[1].load(Ordering::Relaxed),
        COUNTS[2].load(Ordering::Relaxed),
        COUNTS[3].load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
        D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESIDENCY_PRIORITY_HIGH,
        D3D12_RESIDENCY_PRIORITY_LOW, D3D12_RESIDENCY_PRIORITY_MAXIMUM, D3D12_RESIDENCY_PRIORITY_MINIMUM,
        D3D12_RESIDENCY_PRIORITY_NORMAL, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, D3D12CreateDevice, ID3D12Device,
        ID3D12Heap, ID3D12Resource,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

    use super::{Priority, counts, flag_on, for_texture_flags_for, set_heap, set_resource, uav_priority_for};

    #[test]
    fn env_flag_defaults_on_and_respects_disable_values() {
        assert!(flag_on(None));
        assert!(flag_on(Some(OsStr::new(""))));
        assert!(flag_on(Some(OsStr::new("1"))));
        assert!(flag_on(Some(OsStr::new("on"))));
        assert!(flag_on(Some(OsStr::new("true"))));
        for off in ["0", "off", "OFF", "false", "FALSE", "no", "NO", " 0 ", "off\r\n", "\tfalse "] {
            assert!(!flag_on(Some(OsStr::new(off))), "{off:?} should disable residency priorities");
        }
    }

    #[test]
    fn priority_ordering_stays_within_d3d12_guaranteed_range() {
        let min = D3D12_RESIDENCY_PRIORITY_MINIMUM.0 as u32;
        let low = Priority::Low.raw().0 as u32;
        let normal = D3D12_RESIDENCY_PRIORITY_NORMAL.0 as u32;
        let elevated = Priority::Elevated.raw().0 as u32;
        let critical = Priority::Critical.raw().0 as u32;
        let max = D3D12_RESIDENCY_PRIORITY_MAXIMUM.0 as u32;

        assert_eq!(low, D3D12_RESIDENCY_PRIORITY_LOW.0 as u32);
        assert_eq!(critical, D3D12_RESIDENCY_PRIORITY_HIGH.0 as u32);
        assert!(min < low);
        assert!(low < normal);
        assert!(normal < elevated);
        assert!(elevated < critical);
        assert!(critical < max);
    }

    #[test]
    fn texture_flags_classify_targets_uavs_and_read_only_textures() {
        // Plain read-only / streamed texture -> untouched WDDM NORMAL on all tiers.
        assert_eq!(for_texture_flags_for(0, 6 << 30), None);
        assert_eq!(for_texture_flags_for(0, 4 << 30), None);
        // Deny-shader-resource (0x8) without RT/DS/UAV -> untouched NORMAL.
        assert_eq!(for_texture_flags_for(0x8, 6 << 30), None);
        assert_eq!(for_texture_flags_for(0x8, 4 << 30), None);
        // On 6 GiB+ (and unknown 0): RT, DS, and compute UAV textures -> Critical.
        for dedicated in [0u64, 6 << 30, 8 << 30] {
            assert_eq!(uav_priority_for(dedicated), Priority::Critical);
            assert_eq!(for_texture_flags_for(0x1, dedicated), Some(Priority::Critical));
            assert_eq!(for_texture_flags_for(0x2, dedicated), Some(Priority::Critical));
            assert_eq!(for_texture_flags_for(0x4, dedicated), Some(Priority::Critical));
            assert_eq!(for_texture_flags_for(0x1 | 0x4, dedicated), Some(Priority::Critical));
            assert_eq!(for_texture_flags_for(0x2 | 0x4, dedicated), Some(Priority::Critical));
        }
        // On 4 GiB (< 5 GiB): RT/DS stay Critical; pure UAV textures & buffers stay Elevated.
        assert_eq!(uav_priority_for(4 << 30), Priority::Elevated);
        assert_eq!(for_texture_flags_for(0x1, 4 << 30), Some(Priority::Critical));
        assert_eq!(for_texture_flags_for(0x2, 4 << 30), Some(Priority::Critical));
        assert_eq!(for_texture_flags_for(0x4, 4 << 30), Some(Priority::Elevated));
        assert_eq!(for_texture_flags_for(0x1 | 0x4, 4 << 30), Some(Priority::Critical));
        assert_eq!(for_texture_flags_for(0x2 | 0x4, 4 << 30), Some(Priority::Critical));
    }

    #[test]
    #[ignore = "requires a D3D12 device"]
    fn set_residency_priority_succeeds_for_all_tiers_on_hardware() {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
            .expect("D3D12CreateDevice failed");
        let device = device.expect("D3D12 device missing");

        let before = counts();

        // 1. Committed DEFAULT UAV buffer -> Elevated.
        let default_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let uav_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 65536,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut uav_buf: Option<ID3D12Resource> = None;
        // SAFETY: plain committed buffer creation.
        unsafe {
            device.CreateCommittedResource(
                &default_heap,
                D3D12_HEAP_FLAG_NONE,
                &uav_desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut uav_buf,
            )
        }
        .expect("CreateCommittedResource (default) failed");
        set_resource(&device, uav_buf.as_ref().unwrap(), Priority::Elevated);

        // 2. Committed UPLOAD buffer -> Low.
        let upload_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let upload_desc = D3D12_RESOURCE_DESC { Flags: Default::default(), ..uav_desc };
        let mut upload_buf: Option<ID3D12Resource> = None;
        // SAFETY: plain committed upload buffer creation.
        unsafe {
            device.CreateCommittedResource(
                &upload_heap,
                D3D12_HEAP_FLAG_NONE,
                &upload_desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut upload_buf,
            )
        }
        .expect("CreateCommittedResource (upload) failed");
        set_resource(&device, upload_buf.as_ref().unwrap(), Priority::Low);

        // 3. Card ID3D12Heap -> Critical.
        let heap_desc = D3D12_HEAP_DESC {
            SizeInBytes: 65536,
            Properties: default_heap,
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        };
        let mut card_heap: Option<ID3D12Heap> = None;
        // SAFETY: plain heap creation.
        unsafe { device.CreateHeap(&heap_desc, &mut card_heap) }.expect("CreateHeap failed");
        set_heap(&device, card_heap.as_ref().unwrap(), Priority::Critical);

        let after = counts();
        assert_eq!(after[0] - before[0], 1, "Critical heap priority should succeed");
        assert_eq!(after[1] - before[1], 1, "Elevated resource priority should succeed");
        assert_eq!(after[2] - before[2], 1, "Low resource priority should succeed");
        assert_eq!(after[3] - before[3], 0, "no SetResidencyPriority errors expected");
    }

    #[test]
    fn active_set_twin_demotion_policy_triggers_on_4gb_and_over_target_6gb() {
        use super::{TwinDemotePolicy, should_demote_cold_twins_for, twin_demote_policy_from};
        assert_eq!(twin_demote_policy_from(None), TwinDemotePolicy::Auto);
        assert_eq!(twin_demote_policy_from(Some("0")), TwinDemotePolicy::Off);
        assert_eq!(twin_demote_policy_from(Some("off")), TwinDemotePolicy::Off);
        assert_eq!(twin_demote_policy_from(Some("1")), TwinDemotePolicy::Force);
        assert_eq!(twin_demote_policy_from(Some("force")), TwinDemotePolicy::Force);

        // Auto: always active on <= 4 GiB; on 6+ GiB active only when over_target.
        assert!(should_demote_cold_twins_for(TwinDemotePolicy::Auto, 4 << 30, false));
        assert!(!should_demote_cold_twins_for(TwinDemotePolicy::Auto, 6 << 30, false));
        assert!(should_demote_cold_twins_for(TwinDemotePolicy::Auto, 6 << 30, true));
        assert!(!should_demote_cold_twins_for(TwinDemotePolicy::Auto, 8 << 30, false));
        assert!(should_demote_cold_twins_for(TwinDemotePolicy::Auto, 8 << 30, true));
        assert!(!should_demote_cold_twins_for(TwinDemotePolicy::Off, 4 << 30, true));
        assert!(should_demote_cold_twins_for(TwinDemotePolicy::Force, 8 << 30, false));
    }

    #[test]
    fn cold_twin_evict_policy_covers_4gb_6gb_and_near_budget_8gb() {
        use super::{TwinDemotePolicy, should_evict_cold_twins_for};
        // Auto: active on 4 GB and 6 GB (< 7 GiB); on 8+ GiB active only when near_budget.
        assert!(should_evict_cold_twins_for(TwinDemotePolicy::Auto, 4 << 30, false));
        assert!(should_evict_cold_twins_for(TwinDemotePolicy::Auto, 6 << 30, false));
        assert!(!should_evict_cold_twins_for(TwinDemotePolicy::Auto, 8 << 30, false));
        assert!(should_evict_cold_twins_for(TwinDemotePolicy::Auto, 8 << 30, true));
        assert!(!should_evict_cold_twins_for(TwinDemotePolicy::Off, 6 << 30, true));
        assert!(should_evict_cold_twins_for(TwinDemotePolicy::Force, 16 << 30, false));
    }
}
