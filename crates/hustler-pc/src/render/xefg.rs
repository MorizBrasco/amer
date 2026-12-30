// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Intel XeSS frame generation (`LARP_XESS_FG=<2..6>`, or `LARP_FRAME_GENERATOR=xess`
//! with `LARP_FRAME_GENERATION=<2x..6x>`) from Intel's `libxess_fg.dll` and `libxell.dll`
//! in `LARP_XESS_PATH` (or `xess\` beside `AmerHustler.exe`).
//!
//! XeSS FG is a proxy swap chain: Intel's swap chain is made in place of DXGI's
//! ([`swap_chain`]) and generates/paces interpolated frames on each `Present()`.
//! It requires Intel's latency library (XeLL) beside it, whose markers carry each
//! frame's present ID.
//!
//! While XeSS FG is requested, NVIDIA Streamline (`streamline.rs`) stays completely
//! off so only one frame generator owns the swap chain. Tagged depth/motion/hudless
//! copies are retired against a dedicated `ID3D12Fence` signalled on the graphics
//! queue AFTER `Present()` — strictly isolated from `Screen`'s `Air` fence.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_void};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_FENCE_FLAG_NONE, D3D12_RESOURCE_STATES, ID3D12CommandQueue, ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7,
    ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::{DXGI_SWAP_CHAIN_DESC1, IDXGIFactory2, IDXGISwapChain3, IDXGISwapChain4};
use windows::core::{GUID, Interface};

use super::framegen::{self, BareSlot, Copies};

type Handle = *mut c_void;
type LogFn = unsafe extern "C" fn(*const c_char, u32, *mut c_void);

const SUCCESS: i32 = 0;
// xefg_swapchain.h, xefg_swapchain_d3d12.h, xell.h (XeSS SDK 3.0).
const INIT_INVERTED_DEPTH: u32 = 1 << 0;
const INIT_HIGH_RES_MV: u32 = 1 << 2;
const INIT_JITTERED_MV: u32 = 1 << 4;
const RES_HUDLESS_COLOR: u32 = 0;
const RES_DEPTH: u32 = 1;
const RES_MOTION_VECTOR: u32 = 2;
const RV_ONLY_NOW: u32 = 1;
const UI_MODE_AUTO: u32 = 0;
const UI_MODE_NONE: u32 = 1;
const UI_MODE_BACKBUFFER_HUDLESS: u32 = 4;
const LOG_DEBUG: u32 = 0;
const LOG_WARNING: u32 = 2;
const DEBUG_TAG_INTERPOLATED: u32 = 1;
const XELL_SIMULATION_START: u32 = 0;
const XELL_SIMULATION_END: u32 = 1;
const XELL_RENDERSUBMIT_START: u32 = 2;
const XELL_RENDERSUBMIT_END: u32 = 3;
const XELL_PRESENT_START: u32 = 4;
const XELL_PRESENT_END: u32 = 5;

#[repr(C)]
struct InitParams {
    application_swap_chain: *mut c_void,
    init_flags: u32,
    max_interpolated_frames: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
    ui_mode: u32,
}

#[repr(C)]
struct ResourceData {
    kind: u32,
    validity: u32,
    base: [u32; 2],
    size: [u32; 2],
    resource: *mut c_void,
    incoming_state: i32,
}

#[repr(C)]
struct FrameConstants {
    view: [f32; 16],
    projection: [f32; 16],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    reset_history: u32,
    frame_render_time: f32,
}

#[repr(C)]
#[derive(Default)]
struct PresentStatus {
    frames_presented: u32,
    frame_gen_result: i32,
    is_frame_gen_enabled: u32,
}

#[repr(C)]
#[derive(Default)]
struct Properties {
    required_descriptor_count: u32,
    temp_buffer_heap_size: u64,
    temp_texture_heap_size: u64,
    constant_buffer_size: u64,
    max_supported_interpolations: u32,
}

#[repr(C)]
#[derive(Default)]
struct Version {
    major: u16,
    minor: u16,
    patch: u16,
    reserved: u16,
}

#[repr(C)]
struct SleepParams {
    minimum_interval_us: u32,
    bits: u32,
}

const _: () = {
    assert!(size_of::<InitParams>() == 72);
    assert!(size_of::<ResourceData>() == 40);
    assert!(size_of::<FrameConstants>() == 152);
    assert!(size_of::<Properties>() == 40);
};

struct Api {
    create: unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32,
    set_logging: unsafe extern "C" fn(Handle, u32, LogFn, *mut c_void) -> i32,
    set_latency: unsafe extern "C" fn(Handle, Handle) -> i32,
    init_from_desc: unsafe extern "C" fn(Handle, HWND, *const DXGI_SWAP_CHAIN_DESC1, *const c_void, *mut c_void, *mut c_void, *const InitParams) -> i32,
    swap_chain_ptr: unsafe extern "C" fn(Handle, *const GUID, *mut *mut c_void) -> i32,
    properties: unsafe extern "C" fn(Handle, *mut Properties) -> i32,
    set_interpolated: unsafe extern "C" fn(Handle, u32) -> i32,
    set_enabled: unsafe extern "C" fn(Handle, u32) -> i32,
    destroy: unsafe extern "C" fn(Handle) -> i32,
    tag_resource: unsafe extern "C" fn(Handle, *mut c_void, u32, *const ResourceData) -> i32,
    tag_constants: unsafe extern "C" fn(Handle, u32, *const FrameConstants) -> i32,
    set_present_id: unsafe extern "C" fn(Handle, u32) -> i32,
    last_status: unsafe extern "C" fn(Handle, *mut PresentStatus) -> i32,
    enable_debug_feature: Option<unsafe extern "C" fn(Handle, u32, u32, *mut c_void) -> i32>,
    xell_create: unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32,
    xell_destroy: unsafe extern "C" fn(Handle) -> i32,
    xell_sleep_mode: unsafe extern "C" fn(Handle, *const SleepParams) -> i32,
    xell_sleep: unsafe extern "C" fn(Handle, u32) -> i32,
    xell_marker: unsafe extern "C" fn(Handle, u32, u32) -> i32,
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();
static VERSION: OnceLock<String> = OnceLock::new();

fn parse_env_multiplier(raw: Option<&str>, fg_gen_raw: Option<&str>) -> u32 {
    if let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        return match v.trim_end_matches(['x', 'X']).parse::<u32>() {
            Ok(1) => 2,
            Ok(n @ 2..=6) => n,
            _ => 0,
        };
    }
    if let Some(gen_str) = fg_gen_raw.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = gen_str.to_ascii_lowercase();
        if lower == "off" || lower == "0" {
            return 0;
        }
        return match lower.trim_end_matches(['x', 'X']).parse::<u32>() {
            Ok(1) => 2,
            Ok(n @ 2..=6) => n,
            _ => 0,
        };
    }
    0
}

fn asked() -> u32 {
    static ASKED: OnceLock<u32> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let fg_env = std::env::var("LARP_XESS_FG").ok();
        let explicit = parse_env_multiplier(fg_env.as_deref(), None);
        if explicit > 0 {
            return explicit;
        }
        let generator = std::env::var("LARP_FRAME_GENERATOR").ok();
        if generator.as_deref().is_some_and(|v| {
            let t = v.trim();
            t.eq_ignore_ascii_case("xess") || t == "5" || t == "3"
        }) {
            let fg_mult = std::env::var("LARP_FRAME_GENERATION").ok();
            let parsed = parse_env_multiplier(None, fg_mult.as_deref());
            if parsed > 0 {
                return parsed;
            }
        }
        if let Some((gen_id, extra)) = crate::settings::initial_fg()
            && gen_id == 3
            && extra > 0
        {
            return (extra + 1).clamp(2, 6);
        }
        0
    })
}

/// XeSS frame generation is requested in this run.
pub(crate) fn on() -> bool {
    asked() > 0 && !FAILED.load(Acquire)
}

/// XeSS frame generation is actively presenting through Intel's proxy swap chain.
pub(crate) fn presents() -> bool {
    PRESENTS.load(Acquire)
}

fn parse_ui_mode(raw: Option<&str>) -> u32 {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("auto" | "0") => UI_MODE_AUTO,
        Some("none" | "1") => UI_MODE_NONE,
        _ => UI_MODE_BACKBUFFER_HUDLESS,
    }
}

fn configured_ui_mode() -> u32 {
    static MODE: OnceLock<u32> = OnceLock::new();
    *MODE.get_or_init(|| parse_ui_mode(std::env::var("LARP_XEFG_UI_MODE").ok().as_deref()))
}

fn parse_bool_flag(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"))
}

fn debug_enabled() -> bool {
    static DEBUG: OnceLock<bool> = OnceLock::new();
    *DEBUG.get_or_init(|| parse_bool_flag(std::env::var("LARP_XEFG_DEBUG").ok().as_deref()))
}

/// Post-`Present()` GPU fence synchronization policy for Intel XeSS FG proxy swap chain.
///
/// RAGE9 writes dynamic skinned vertices, bone matrices, clothing, and shadow instances into a
/// 2-slot frame heap (`0x284700000`). Because `xefgSwapChain::Present()` buffers extra frames
/// asynchronously, returning immediately lets the engine overwrite the in-use frame heap slot
/// before the GPU finishes rendering the previous frame (causing 1-frame shadow/clothing flicker).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncPresent {
    /// No post-`Present()` GPU fence wait (`LARP_XEFG_SYNC_PRESENT=0|off`).
    Off,
    /// Wait for the previous frame (`retire_val - 1`) to finish on the graphics queue, allowing
    /// 1-frame GPU overlap while keeping RAGE9's 2-slot frame heap safe (`LARP_XEFG_SYNC_PRESENT=prev`).
    Prev,
    /// Wait for the current frame (`retire_val`) to finish on the graphics queue after `Present()`
    /// (default, `LARP_XEFG_SYNC_PRESENT=1|full`).
    Full,
}

impl SyncPresent {
    fn label(self) -> &'static str {
        match self {
            SyncPresent::Off => "off",
            SyncPresent::Prev => "prev",
            SyncPresent::Full => "full",
        }
    }
}

fn parse_sync_present(raw: Option<&str>) -> SyncPresent {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("0" | "off" | "false" | "no") => SyncPresent::Off,
        Some("prev" | "previous" | "1frame" | "overlap") => SyncPresent::Prev,
        _ => SyncPresent::Full,
    }
}

fn sync_present_mode() -> SyncPresent {
    static MODE: OnceLock<SyncPresent> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_sync_present(std::env::var("LARP_XEFG_SYNC_PRESENT").ok().as_deref());
        match mode {
            SyncPresent::Full => tracing::info!(
                "XeSS frame generation: post-Present GPU sync active (mode=full; override via LARP_XEFG_SYNC_PRESENT=prev|0)"
            ),
            SyncPresent::Prev => tracing::info!(
                "XeSS frame generation: post-Present GPU sync active (mode=prev, 1-frame overlap on retire fence)"
            ),
            SyncPresent::Off => tracing::info!(
                "XeSS frame generation: post-Present GPU sync disabled (LARP_XEFG_SYNC_PRESENT=0)"
            ),
        }
        mode
    })
}

static PRESENTS: AtomicBool = AtomicBool::new(false);
static FAILED: AtomicBool = AtomicBool::new(false);
static SHOWN_EACH: AtomicU32 = AtomicU32::new(0);
static GENERATED: AtomicU64 = AtomicU64::new(0);
static PRESENTS_ON: AtomicU64 = AtomicU64::new(0);
static SHOWN_ALL: AtomicU64 = AtomicU64::new(0);
static FENCE_CAP_WAITS: AtomicU64 = AtomicU64::new(0);
static FENCE_CAP_US: AtomicU64 = AtomicU64::new(0);

/// Free-threaded GPU fence checkpoint `(fence, value)` for the pre-tick `V_K` GPU-fence cap.
struct FenceCheckpoint {
    fence: ID3D12Fence,
    value: u64,
}

// SAFETY: `ID3D12Fence` is free-threaded COM (`GetCompletedValue`, `SetEventOnCompletion`).
unsafe impl Send for FenceCheckpoint {}

/// Kept strictly separate from `RUNNING` so the update thread never contends with `Present()`.
static FRAME_FENCE: Mutex<Option<FenceCheckpoint>> = Mutex::new(None);

fn parse_fence_cap(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Whether the pre-tick `V_K` GPU-fence cap is enabled while XeSS FG generates (`LARP_FG_FENCE_CAP`, default on).
fn fg_fence_cap_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_fence_cap(std::env::var("LARP_FG_FENCE_CAP").ok().as_deref());
        if on {
            tracing::info!("XeSS frame generation: pre-tick V_K GPU-fence cap active (LARP_FG_FENCE_CAP=1)");
        } else {
            tracing::info!("XeSS frame generation: pre-tick V_K GPU-fence cap disabled (LARP_FG_FENCE_CAP=0)");
        }
        on
    })
}

fn note_frame_fence(fence: &ID3D12Fence, value: u64) {
    if value == 0 {
        return;
    }
    *FRAME_FENCE.lock().unwrap_or_else(|e| e.into_inner()) = Some(FenceCheckpoint { fence: fence.clone(), value });
}

fn clear_frame_fence() {
    *FRAME_FENCE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Pre-tick `V_K` GPU-fence cap called from `reflex::tick()` before the engine's update tick.
/// Bounds in-flight GPU work to 1 real frame in RAGE9's 3-stage pipeline (Update K+2, Render K+1, GPU K),
/// preventing `Present()` blocking pileups and keeping texture streaming responsive without starving the GPU.
pub(crate) fn wait_previous_frame() {
    if SHOWN_EACH.load(Relaxed) <= 1 || !fg_fence_cap_enabled() {
        return;
    }
    let curr = FRAME_FENCE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|c| (c.fence.clone(), c.value));
    let Some((fence, target)) = curr else { return };
    // SAFETY: live `ID3D12Fence`.
    let completed = unsafe { fence.GetCompletedValue() };
    if completed >= target || completed == u64::MAX {
        return;
    }
    let before = Instant::now();
    thread_local! {
        static EVENT: windows::Win32::Foundation::HANDLE = {
            // SAFETY: private auto-reset Win32 event for this update thread.
            let raw = unsafe { windows_sys::Win32::System::Threading::CreateEventW(null(), 0, 0, null()) };
            windows::Win32::Foundation::HANDLE(raw)
        };
    }
    EVENT.with(|ev| {
        if ev.0.is_null() {
            return;
        }
        // SAFETY: live fence and valid auto-reset event handle; bounded 200 ms wait for TDR safety.
        unsafe {
            if fence.SetEventOnCompletion(target, *ev).is_ok() {
                let _ = windows_sys::Win32::System::Threading::WaitForSingleObject(ev.0, 200);
            }
        }
    });
    FENCE_CAP_WAITS.fetch_add(1, Relaxed);
    FENCE_CAP_US.fetch_add(before.elapsed().as_micros() as u64, Relaxed);
}

/// Average frames shown per title frame over the last second while XeSS FG is generating.
pub(crate) fn shown_for_one() -> Option<f32> {
    static SEEN: Mutex<VecDeque<(Instant, u64, u64)>> = Mutex::new(VecDeque::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if SHOWN_EACH.load(Relaxed) <= 1 {
        seen.clear();
        return None;
    }
    let now = (Instant::now(), PRESENTS_ON.load(Relaxed), SHOWN_ALL.load(Relaxed));
    seen.push_back(now);
    while seen.len() > 2 && now.0.saturating_duration_since(seen[1].0) >= Duration::from_secs(1) {
        seen.pop_front();
    }
    let first = *seen.front()?;
    let dp = now.1.saturating_sub(first.1);
    let ds = now.2.saturating_sub(first.2);
    if dp == 0 { Some(SHOWN_EACH.load(Relaxed) as f32) } else { Some(ds as f32 / dp as f32) }
}

/// Periodic summary for `framegen::line()`.
pub(crate) fn line() -> Option<String> {
    if !presents() {
        return None;
    }
    let version = VERSION.get().map_or("?", String::as_str);
    let each = SHOWN_EACH.load(Relaxed);
    let p = PRESENTS_ON.load(Relaxed);
    let s = SHOWN_ALL.load(Relaxed);
    let gen_frames = GENERATED.load(Relaxed);
    let ratio = if p > 0 { s as f64 / p as f64 } else { 1.0 };
    let cap_waits = FENCE_CAP_WAITS.load(Relaxed);
    let cap_us = FENCE_CAP_US.load(Relaxed);
    let cap = if cap_waits > 0 {
        format!(", V_K cap {cap_waits} waits avg {:.2} ms", cap_us as f64 / 1000.0 / cap_waits as f64)
    } else {
        String::new()
    };
    let sync = sync_present_mode().label();
    Some(format!(
        "XeSS frame generation ({version}): {}x active ({ratio:.2}x avg over {p} presents, {gen_frames} generated frames, sync={sync}{cap})",
        each.max(1)
    ))
}

fn resolve_xess_dir() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("LARP_XESS_PATH") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        for candidate in [parent.join("xess"), parent.to_path_buf()] {
            if candidate.join("libxess_fg.dll").is_file() && candidate.join("libxell.dll").is_file() {
                return Ok(candidate);
            }
        }
    }
    Err("LARP_XESS_PATH unset (and libxess_fg.dll/libxell.dll not found beside executable or in xess\\)".to_owned())
}

fn load() -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    let dir = resolve_xess_dir()?;
    let dir = dir.to_string_lossy();
    let open = |name: &str| -> Result<_, String> {
        let path = format!(r"{}\{name}", dir.trim_end_matches(['\\', '/']));
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        // SAFETY: null-terminated UTF-16 path.
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if module.is_null() { Err(format!("no {path}")) } else { Ok(module) }
    };
    let xell = open("libxell.dll")?;
    let fg = open("libxess_fg.dll")?;
    if asked() > 2 || super::mfg::enabled() {
        try_unlock_xefg(fg);
    }
    let find = |m, name: &CStr| -> Result<usize, String> {
        // SAFETY: loaded module and null-terminated export name.
        unsafe { GetProcAddress(m, name.as_ptr().cast()) }
            .map(|f| f as usize)
            .ok_or_else(|| format!("no {}", name.to_string_lossy()))
    };
    macro_rules! f {
        ($m:expr, $n:literal) => {
            // SAFETY: XeSS SDK 3.0 export with matching C ABI signature.
            unsafe { std::mem::transmute::<usize, _>(find($m, $n)?) }
        };
    }
    let mut v = Version::default();
    let get_version: unsafe extern "C" fn(*mut Version) -> i32 = f!(fg, c"xefgSwapChainGetVersion");
    // SAFETY: valid out-pointer.
    if unsafe { get_version(&mut v) } == SUCCESS {
        let _ = VERSION.set(format!("{}.{}.{}", v.major, v.minor, v.patch));
    }
    Ok(Api {
        create: f!(fg, c"xefgSwapChainD3D12CreateContext"),
        set_logging: f!(fg, c"xefgSwapChainSetLoggingCallback"),
        set_latency: f!(fg, c"xefgSwapChainSetLatencyReduction"),
        init_from_desc: f!(fg, c"xefgSwapChainD3D12InitFromSwapChainDesc"),
        swap_chain_ptr: f!(fg, c"xefgSwapChainD3D12GetSwapChainPtr"),
        properties: f!(fg, c"xefgSwapChainGetProperties"),
        set_interpolated: f!(fg, c"xefgSwapChainSetNumInterpolatedFrames"),
        set_enabled: f!(fg, c"xefgSwapChainSetEnabled"),
        destroy: f!(fg, c"xefgSwapChainDestroy"),
        tag_resource: f!(fg, c"xefgSwapChainD3D12TagFrameResource"),
        tag_constants: f!(fg, c"xefgSwapChainTagFrameConstants"),
        set_present_id: f!(fg, c"xefgSwapChainSetPresentId"),
        last_status: f!(fg, c"xefgSwapChainGetLastPresentStatus"),
        enable_debug_feature: find(fg, c"xefgSwapChainEnableDebugFeature").ok().map(|p| {
            // SAFETY: XeSS SDK export `xefgSwapChainEnableDebugFeature`.
            unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(Handle, u32, u32, *mut c_void) -> i32>(p) }
        }),
        xell_create: f!(xell, c"xellD3D12CreateContext"),
        xell_destroy: f!(xell, c"xellDestroyContext"),
        xell_sleep_mode: f!(xell, c"xellSetSleepMode"),
        xell_sleep: f!(xell, c"xellSleep"),
        xell_marker: f!(xell, c"xellAddMarkerData"),
    })
}

fn api() -> Option<&'static Api> {
    match API.get_or_init(load) {
        Ok(api) => Some(api),
        Err(why) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(why, "XeSS frame generation: not loaded; presenting natively");
            }
            None
        }
    }
}

unsafe extern "C" fn log(message: *const c_char, level: u32, _: *mut c_void) {
    if message.is_null() {
        return;
    }
    // SAFETY: SDK passes a valid null-terminated C string for this callback.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    if level >= 3 {
        tracing::warn!(%text, "XeSS frame generation");
    } else {
        tracing::info!(%text, "XeSS frame generation");
    }
}

/// Milliseconds a frame takes, smoothed for XeSS FG pacing on non-Intel GPUs (matches Tequila v0.8.2 `Took`).
#[derive(Default)]
struct Took {
    last: Option<Instant>,
    ms: f32,
}

impl Took {
    fn one(&mut self, now: Instant) -> f32 {
        const STOP: Duration = Duration::from_millis(250);
        const SPREAD: f32 = 1.25;
        self.ms = match self.last.replace(now).map(|last| now.saturating_duration_since(last)) {
            Some(took) if took < STOP => {
                let took = (took.as_secs_f32() * 1000.0).max(1.0);
                if self.ms == 0.0 {
                    took
                } else {
                    self.ms + (took.clamp(self.ms / SPREAD, self.ms * SPREAD) - self.ms) / 8.0
                }
            }
            _ => 0.0,
        };
        self.ms
    }
}

type RetainedFrame = (u64, Option<Arc<Copies>>, Option<Arc<BareSlot>>);

struct Running {
    fg: Handle,
    xell: Handle,
    id: u32,
    flags: u32,
    ui_mode: u32,
    enabled: bool,
    tagged: bool,
    slept: Option<u32>,
    /// Dedicated fence signalled on the graphics queue AFTER XeSS FG's proxy `Present()`.
    /// Strictly isolated from `Screen::air.fence`.
    retire_fence: Option<ID3D12Fence>,
    retire_val: u64,
    retire_items: Vec<RetainedFrame>,
    last_tag_diag: Option<String>,
    took: Took,
    meter: Meter,
}

struct Meter {
    start: Instant,
    last: Option<Instant>,
    presents: u32,
    shown: u64,
    longest_ms: f32,
    over_50: u32,
    over_100: u32,
    untagged: u32,
    pauses: u32,
    sleep_ms: f64,
    sleep_longest_ms: f32,
}

impl Meter {
    fn new() -> Meter {
        Meter {
            start: Instant::now(),
            last: None,
            presents: 0,
            shown: 0,
            longest_ms: 0.0,
            over_50: 0,
            over_100: 0,
            untagged: 0,
            pauses: 0,
            sleep_ms: 0.0,
            sleep_longest_ms: 0.0,
        }
    }

    fn presented(&mut self, shown: u32) {
        let now = Instant::now();
        if let Some(last) = self.last {
            let ms = now.duration_since(last).as_secs_f32() * 1000.0;
            self.longest_ms = self.longest_ms.max(ms);
            self.over_50 += u32::from(ms > 50.0);
            self.over_100 += u32::from(ms > 100.0);
        }
        self.last = Some(now);
        self.presents += 1;
        self.shown += u64::from(shown.max(1));
        let secs = now.duration_since(self.start).as_secs_f64();
        if secs >= 5.0 {
            tracing::info!(
                "XeSS frame generation: {:.1} presents a second, {:.1} pictures shown; between presents longest {:.1} ms, {} over 50 ms, {} over 100 ms; {} without inputs, {} paused; XeLL waited {:.1} ms a present, longest {:.1}",
                f64::from(self.presents) / secs,
                self.shown as f64 / secs,
                self.longest_ms,
                self.over_50,
                self.over_100,
                self.untagged,
                self.pauses,
                self.sleep_ms / f64::from(self.presents.max(1)),
                self.sleep_longest_ms,
            );
            let last = self.last;
            *self = Meter::new();
            self.last = last;
        }
    }
}

// SAFETY: accessed only behind `RUNNING` mutex on the presenting thread.
unsafe impl Send for Running {}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

fn held() -> MutexGuard<'static, Option<Running>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Creates Intel's proxy swap chain for `hwnd` when XeSS FG is requested.
/// Returns `None` to fall back cleanly to a plain DXGI swap chain.
pub(crate) fn swap_chain(
    factory: &IDXGIFactory2,
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    hwnd: HWND,
    desc: &DXGI_SWAP_CHAIN_DESC1,
) -> Option<IDXGISwapChain3> {
    if !on() {
        return None;
    }
    let api = api()?;
    let mut xell = null_mut();
    // SAFETY: live device and valid out-pointer.
    if unsafe { (api.xell_create)(device.as_raw(), &mut xell) } != SUCCESS || xell.is_null() {
        tracing::warn!("XeSS frame generation: XeLL could not be made; presenting natively");
        FAILED.store(true, Release);
        return None;
    }
    let cleanup = |fg: Handle, xell: Handle| {
        if !fg.is_null() {
            // SAFETY: created context handle from `xefgSwapChainD3D12CreateContext`.
            unsafe { (api.destroy)(fg) };
        }
        if !xell.is_null() {
            // SAFETY: created context handle from `xellD3D12CreateContext`.
            unsafe { (api.xell_destroy)(xell) };
        }
    };
    // SAFETY: live XeLL context; enable low latency mode (required for XeSS FG).
    unsafe { (api.xell_sleep_mode)(xell, &SleepParams { minimum_interval_us: 0, bits: 1 }) };
    let mut fg = null_mut();
    // SAFETY: live device and valid out-pointer.
    if unsafe { (api.create)(device.as_raw(), &mut fg) } != SUCCESS || fg.is_null() {
        tracing::warn!("XeSS frame generation: not supported on this device; presenting natively");
        cleanup(null_mut(), xell);
        FAILED.store(true, Release);
        return None;
    }
    let flags = INIT_INVERTED_DEPTH;
    let ui_mode = configured_ui_mode();
    let xefg_debug = debug_enabled();
    let params = InitParams {
        application_swap_chain: null_mut(),
        init_flags: flags,
        max_interpolated_frames: u32::MAX,
        creation_node_mask: 0,
        visible_node_mask: 0,
        temp_buffer_heap: null_mut(),
        buffer_heap_offset: 0,
        temp_texture_heap: null_mut(),
        texture_heap_offset: 0,
        pipeline_library: null_mut(),
        ui_mode,
    };
    let mut chain = null_mut();
    // SAFETY: live handles, factory, queue, and stack descriptors outlive the call.
    let code = unsafe {
        (api.set_logging)(fg, if xefg_debug { LOG_DEBUG } else { LOG_WARNING }, log, null_mut());
        (api.set_latency)(fg, xell);
        let code = (api.init_from_desc)(fg, hwnd, desc, null(), queue.as_raw(), factory.as_raw(), &params);
        if code == SUCCESS {
            (api.swap_chain_ptr)(fg, &IDXGISwapChain4::IID, &mut chain)
        } else {
            code
        }
    };
    if code != SUCCESS || chain.is_null() {
        tracing::warn!(code, "XeSS frame generation: proxy swap chain creation failed; presenting natively");
        cleanup(fg, xell);
        FAILED.store(true, Release);
        return None;
    }
    let mut props = Properties::default();
    // SAFETY: live XeSS FG context and valid out-pointer.
    unsafe { (api.properties)(fg, &mut props) };
    tracing::info!(
        required_descriptors = props.required_descriptor_count,
        temp_buffer_heap_mb = props.temp_buffer_heap_size >> 20,
        temp_texture_heap_mb = props.temp_texture_heap_size >> 20,
        constant_buffer_kb = props.constant_buffer_size >> 10,
        max_supported_interpolations = props.max_supported_interpolations,
        "XeSS frame generation: SDK memory properties"
    );
    let interpolated = (asked().saturating_sub(1)).min(props.max_supported_interpolations.max(1));
    let most = props.max_supported_interpolations.saturating_add(1);
    let actual = interpolated.saturating_add(1);
    if asked() > most {
        tracing::warn!(
            asked = asked(),
            most,
            "XeSS frame generation: requested {}x, but GPU supports up to {}x; running at {}x",
            asked(),
            most,
            actual,
        );
    }
    // SAFETY: live XeSS FG context.
    unsafe { (api.set_interpolated)(fg, interpolated) };
    if xefg_debug && let Some(enable_debug) = api.enable_debug_feature {
        // SAFETY: live context and documented debug feature id.
        let dbg_code = unsafe { enable_debug(fg, DEBUG_TAG_INTERPOLATED, 1, null_mut()) };
        tracing::info!(code = dbg_code, "XeSS frame generation: debug tag-interpolated requested");
    }
    // SAFETY: SDK hands out an IDXGISwapChain4 with an owned reference.
    let swap_chain: IDXGISwapChain3 = match unsafe { IDXGISwapChain4::from_raw(chain) }.cast() {
        Ok(sc) => sc,
        Err(e) => {
            tracing::warn!(error = %e, "XeSS frame generation: swap chain did not cast to IDXGISwapChain3; presenting natively");
            cleanup(fg, xell);
            FAILED.store(true, Release);
            return None;
        }
    };
    tracing::info!(
        version = VERSION.get().map_or("?", String::as_str),
        asked = asked(),
        most,
        multiplier = actual,
        ui_mode,
        debug_mode = xefg_debug,
        "XeSS frame generation: its swap chain presents"
    );
    // SAFETY: live device; private fence strictly for post-Present retirement.
    let retire_fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.ok();
    *held() = Some(Running {
        fg,
        xell,
        id: 0,
        flags,
        ui_mode,
        enabled: false,
        tagged: false,
        slept: None,
        retire_fence,
        retire_val: 0,
        retire_items: Vec::new(),
        last_tag_diag: None,
        took: Took::default(),
        meter: Meter::new(),
    });
    SHOWN_EACH.store(0, Relaxed);
    PRESENTS.store(true, Release);
    Some(swap_chain)
}

fn flat(m: [[f32; 4]; 4]) -> [f32; 16] {
    let mut out = [0.0; 16];
    for (i, row) in m.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(row);
    }
    out
}

const IDENTITY: [f32; 16] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

/// Inputs extracted from `framegen::Inputs` for XeSS FG tagging.
pub(crate) struct TagFrame<'a> {
    pub(crate) depth: &'a ID3D12Resource,
    pub(crate) vectors: &'a ID3D12Resource,
    pub(crate) render: [u32; 2],
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    pub(crate) vectors_jittered: bool,
    pub(crate) vectors_at_output: bool,
    pub(crate) camera: Option<([[f32; 4]; 4], [[f32; 4]; 4])>,
}

/// Tags the current frame on `list` (open graphics list submitted right before `Present`).
///
/// # Safety
/// `list` must be open and submitted on the graphics queue before `Present()`.
/// The tagged resources must stay alive until `after_present()` retires them on `retire_fence`.
pub(crate) unsafe fn tag(
    list: &ID3D12GraphicsCommandList7,
    frame: Option<&TagFrame<'_>>,
    hudless: Option<(&ID3D12Resource, D3D12_RESOURCE_STATES)>,
    size: [u32; 2],
) {
    let mut running = held();
    let Some(r) = running.as_mut() else { return };
    let Some(api) = api() else { return };
    let id = r.id;
    sleep(api, r);
    // SAFETY: live XeLL context (`XELL_SIMULATION_START` was emitted in `sleep()`).
    unsafe {
        for marker in [XELL_SIMULATION_END, XELL_RENDERSUBMIT_START] {
            (api.xell_marker)(r.xell, id, marker);
        }
    }
    r.tagged = false;
    r.last_tag_diag = None;
    let Some(input) = frame else {
        r.meter.untagged += 1;
        if super::capture::xefg_tracing() {
            r.last_tag_diag = Some(format!(
                "id={id} frame={} tagged=false reason=no_inputs ui_mode={} hudless={}",
                super::frames::so_far(),
                r.ui_mode,
                hudless.is_some(),
            ));
        }
        set_enabled(api, r, false);
        return;
    };
    let want = (if input.depth_inverted { INIT_INVERTED_DEPTH } else { 0 })
        | (if input.vectors_jittered { INIT_JITTERED_MV } else { 0 })
        | (if input.vectors_at_output { INIT_HIGH_RES_MV } else { 0 });
    if want != r.flags {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                made = r.flags,
                frame = want,
                "XeSS frame generation: frame depth/MV flags mismatch; presenting without generation (said once)"
            );
        }
        if super::capture::xefg_tracing() {
            r.last_tag_diag = Some(format!(
                "id={id} frame={} tagged=false reason=flags_mismatch made={:#x} want={:#x}",
                super::frames::so_far(),
                r.flags,
                want,
            ));
        }
        set_enabled(api, r, false);
        return;
    }
    let make_res = |kind: u32, res: &ID3D12Resource, res_size: [u32; 2], state: D3D12_RESOURCE_STATES| ResourceData {
        kind,
        validity: RV_ONLY_NOW,
        base: [0, 0],
        size: res_size,
        resource: res.as_raw(),
        incoming_state: state.0,
    };
    let rest = framegen::XEFG_INPUT_STATE;
    let (view, projection) = input.camera.map_or((IDENTITY, IDENTITY), |(v, p)| (flat(v), flat(p)));
    let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
    let constants = FrameConstants {
        view,
        projection,
        jitter: input.jitter,
        motion_scale: [scale(input.vectors_scale[0]), scale(input.vectors_scale[1])],
        reset_history: u32::from(input.reset || !r.enabled),
        frame_render_time: r.took.ms,
    };
    let Ok(base_list) = list.cast::<ID3D12GraphicsCommandList>() else {
        set_enabled(api, r, false);
        return;
    };
    let raw = base_list.as_raw();
    // SAFETY: live XeSS FG context and open command list; caller retains tagged copies until post-Present fence.
    let code = unsafe {
        let mut code = (api.tag_resource)(r.fg, raw, id, &make_res(RES_DEPTH, input.depth, input.render, rest));
        if code == SUCCESS {
            code = (api.tag_resource)(r.fg, raw, id, &make_res(RES_MOTION_VECTOR, input.vectors, input.vectors_size, rest));
        }
        if code == SUCCESS && r.ui_mode != UI_MODE_NONE {
            if let Some((hudless_res, hudless_state)) = hudless {
                code = (api.tag_resource)(r.fg, raw, id, &make_res(RES_HUDLESS_COLOR, hudless_res, size, hudless_state));
            }
        }
        if code == SUCCESS {
            code = (api.tag_constants)(r.fg, id, &constants);
        }
        code
    };
    if super::capture::xefg_tracing() {
        let cam = match input.camera {
            Some((v, p)) => format!(
                "pos=({:.2},{:.2},{:.2}) proj=({:.3},{:.3},{:.5},{:.5})",
                v[3][0], v[3][1], v[3][2], p[0][0], p[1][1], p[2][2], p[3][2]
            ),
            None => "none".to_owned(),
        };
        r.last_tag_diag = Some(format!(
            "id={id} frame={} code={code} flags={:#x} ui_mode={} hudless={} render={}x{} mv={}x{} scale=({:.3},{:.3}) jitter=({:.4},{:.4}) reset={} cam=[{cam}]",
            super::frames::so_far(),
            r.flags,
            r.ui_mode,
            hudless.is_some(),
            input.render[0],
            input.render[1],
            input.vectors_size[0],
            input.vectors_size[1],
            constants.motion_scale[0],
            constants.motion_scale[1],
            constants.jitter[0],
            constants.jitter[1],
            constants.reset_history,
        ));
    }
    if code != SUCCESS {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(code, "XeSS frame generation: frame tagging failed; presenting without generation (said once)");
        }
        set_enabled(api, r, false);
        return;
    }
    r.tagged = true;
    set_enabled(api, r, true);
}

fn sleep(api: &Api, r: &mut Running) {
    if r.slept != Some(r.id) {
        let started = Instant::now();
        // SAFETY: live XeLL context; emit SIMULATION_START immediately after xellSleep (matches Tequila v0.8.2).
        unsafe {
            (api.xell_sleep)(r.xell, r.id);
            (api.xell_marker)(r.xell, r.id, XELL_SIMULATION_START);
        }
        let ms = started.elapsed().as_secs_f32() * 1000.0;
        r.meter.sleep_ms += f64::from(ms);
        r.meter.sleep_longest_ms = r.meter.sleep_longest_ms.max(ms);
        r.slept = Some(r.id);
    }
}

fn set_enabled(api: &Api, r: &mut Running, on: bool) {
    if r.enabled != on {
        // SAFETY: live XeSS FG context.
        unsafe { (api.set_enabled)(r.fg, u32::from(on)) };
        r.enabled = on;
        if !on {
            r.meter.pauses += 1;
            SHOWN_EACH.store(0, Relaxed);
        }
    }
}

/// Immediately before `IDXGISwapChain3::Present()`.
pub(crate) fn before_present() {
    let running = held();
    let Some(r) = running.as_ref() else { return };
    let Some(api) = api() else { return };
    // SAFETY: live contexts.
    unsafe {
        (api.xell_marker)(r.xell, r.id, XELL_RENDERSUBMIT_END);
        (api.set_present_id)(r.fg, r.id);
        (api.xell_marker)(r.xell, r.id, XELL_PRESENT_START);
    }
}

/// Drops any retired XeSS FG input copies whose post-`Present` GPU fence has completed,
/// freeing their `Arc` leases (`strong_count == 1`) before the next slot acquisition.
pub(crate) fn reap_retired() {
    let mut running = held();
    let Some(r) = running.as_mut() else { return };
    let Some(ref fence) = r.retire_fence else { return };
    // SAFETY: plain non-blocking fence query.
    let done = unsafe { fence.GetCompletedValue() };
    r.retire_items.retain(|(fv, _, _)| *fv > done);
}

/// Immediately after `IDXGISwapChain3::Present()`: collects status, retires tagged copies
/// on our dedicated fence, advances frame id, and paces the next frame via XeLL.
pub(crate) fn after_present(queue: &ID3D12CommandQueue, copies: Option<Arc<Copies>>, hudless: Option<Arc<BareSlot>>) {
    let mut running = held();
    let Some(r) = running.as_mut() else { return };
    let Some(api) = api() else { return };
    let mut status = PresentStatus::default();
    // SAFETY: live contexts and valid out-pointer.
    let status_code = unsafe {
        (api.xell_marker)(r.xell, r.id, XELL_PRESENT_END);
        (api.last_status)(r.fg, &mut status)
    };
    r.took.one(Instant::now());
    let status_ok = status_code >= 0;
    let shown_now = if status_ok { status.frames_presented } else { 1 };
    if super::capture::xefg_tracing() {
        let tag = r.last_tag_diag.take().unwrap_or_else(|| format!("id={} tagged=none", r.id));
        let [without, no_cam, lost, c_busy, b_busy] = framegen::diag_counters();
        let pres = format!(
            "shown={shown_now} fg_res={} status_code={status_code} fg_on={} enabled={} took_ms={:.2} cnt=[without={without},no_cam={no_cam},lost={lost},cbusy={c_busy},bbusy={b_busy}]",
            status.frame_gen_result,
            status.is_frame_gen_enabled,
            r.enabled,
            r.took.ms,
        );
        super::capture::record_xefg(&tag, &pres);
    }
    let mut wait_target: Option<(ID3D12Fence, u64)> = None;
    if let Some(ref fence) = r.retire_fence {
        r.retire_val = r.retire_val.saturating_add(1);
        let v = r.retire_val;
        // SAFETY: graphics queue and our dedicated retirement fence (isolated from `Screen::air.fence`).
        if unsafe { queue.Signal(fence, v) }.is_ok() {
            note_frame_fence(fence, v);
            if copies.is_some() || hudless.is_some() {
                r.retire_items.push((v, copies, hudless));
            }
            // SAFETY: plain fence query.
            let done = unsafe { fence.GetCompletedValue() };
            r.retire_items.retain(|(fv, _, _)| *fv > done);
            let target = match sync_present_mode() {
                SyncPresent::Full => Some(v),
                SyncPresent::Prev => v.checked_sub(1).filter(|&t| t > 0),
                SyncPresent::Off => None,
            };
            if let Some(target) = target.filter(|&t| done < t && done != u64::MAX) {
                wait_target = Some((fence.clone(), target));
            }
        }
    }
    r.id = r.id.wrapping_add(1);
    r.meter.presented(shown_now);
    if r.enabled {
        PRESENTS_ON.fetch_add(1, Relaxed);
        SHOWN_ALL.fetch_add(u64::from(shown_now.max(1)), Relaxed);
    }
    // Next frame starts here on the presenting thread.
    sleep(api, r);
    if r.enabled && (!status_ok || status.frame_gen_result < 0) {
        static SAID: AtomicU32 = AtomicU32::new(0);
        if SAID.fetch_add(1, Relaxed) < 20 {
            tracing::warn!(status_code, result = status.frame_gen_result, "XeSS frame generation: generating failed; paused for this frame");
        }
        set_enabled(api, r, false);
    } else if shown_now > 1 {
        if GENERATED.fetch_add(u64::from(shown_now - 1), Relaxed) == 0 {
            tracing::info!(shown = shown_now, "XeSS frame generation: generating");
        }
        SHOWN_EACH.store(shown_now, Relaxed);
    }
    drop(running);
    if let Some((fence, target)) = wait_target {
        // SAFETY: live dedicated retirement fence; waiting outside `RUNNING` avoids blocking `reap_retired()`.
        unsafe {
            let done = fence.GetCompletedValue();
            if done < target && done != u64::MAX {
                let _ = fence.SetEventOnCompletion(target, Default::default());
            }
        }
        reap_retired();
    }
}

/// Drains our dedicated retirement fence before swap chain resize so no tagged copy is held across resize.
pub(crate) fn resizing(queue: &ID3D12CommandQueue) {
    clear_frame_fence();
    let mut running = held();
    let Some(r) = running.as_mut() else { return };
    drain_retire(r, queue);
}

/// Tears down XeSS FG and XeLL contexts cleanly when `Screen` drops.
pub(crate) fn shutdown(queue: &ID3D12CommandQueue) {
    clear_frame_fence();
    let mut running = held();
    let Some(mut r) = running.take() else { return };
    drain_retire(&mut r, queue);
    PRESENTS.store(false, Release);
    SHOWN_EACH.store(0, Relaxed);
    if let Some(api) = api() {
        // SAFETY: owned handles created in `swap_chain()`, destroyed once.
        unsafe {
            (api.destroy)(r.fg);
            (api.xell_destroy)(r.xell);
        }
    }
}

fn drain_retire(r: &mut Running, queue: &ID3D12CommandQueue) {
    if let Some(ref fence) = r.retire_fence {
        r.retire_val = r.retire_val.saturating_add(1);
        let v = r.retire_val;
        // SAFETY: graphics queue and our dedicated fence.
        if unsafe { queue.Signal(fence, v) }.is_ok() {
            // SAFETY: blocking wait without event handle (NULL waits inline).
            if unsafe { fence.GetCompletedValue() } < v {
                let _ = unsafe { fence.SetEventOnCompletion(v, Default::default()) };
            }
        }
    }
    r.retire_items.clear();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct XefgUnlockSites {
    clamp_rva: u32,
    clamp_patched: bool,
    cap_rva: u32,
    cap_patched: bool,
    remap_init_rva: Option<(u32, bool)>,
    remap_set_rva: Option<(u32, bool)>,
}

#[derive(Debug, PartialEq, Eq)]
enum XefgScanResult {
    Found(XefgUnlockSites),
    NotFound,
    Ambiguous,
}

fn match_xefg_clamp(win: &[u8]) -> Option<bool> {
    if win.len() < 17
        || win[0..6] != [0xC7, 0x87, 0x6C, 0x01, 0x00, 0x00]
        || win[7..16] != [0x00, 0x00, 0x00, 0xC6, 0x87, 0x68, 0x01, 0x00, 0x00]
    {
        return None;
    }
    match (win[6], win[16]) {
        (1, 1) => Some(false),
        (5, 0) => Some(true),
        _ => None,
    }
}

fn match_xefg_cap(win: &[u8]) -> Option<bool> {
    if win.len() < 42
        || win[0..14] != [0x48, 0x89, 0x5C, 0x24, 0x08, 0x57, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x8B, 0xF9, 0xBB]
        || win[15..19] != [0x00, 0x00, 0x00, 0xE8]
        || win[23..31] != [0x84, 0xC0, 0x74, 0x0D, 0x48, 0x8B, 0xCF, 0xE8]
        || win[35..42] != [0x3B, 0xC3, 0x0F, 0x47, 0xD8, 0x8B, 0xC3]
    {
        return None;
    }
    match win[14] {
        3 => Some(false),
        5 => Some(true),
        _ => None,
    }
}

fn match_xefg_remap_init(win: &[u8]) -> Option<bool> {
    if win.len() < 74
        || win[0..27]
            != [
                0x83, 0xFF, 0x11, 0x75, 0x07, 0xBF, 0x0F, 0x00, 0x00, 0x00, 0xEB, 0x3E, 0x83, 0xFF, 0x12, 0x74, 0x34,
                0x83, 0xFF, 0x0F, 0x74, 0x34, 0x83, 0xFF, 0x10, 0x74, 0x2A,
            ]
        || win[59..65] != [0xB8, 0xF6, 0xFF, 0xFF, 0xFF, 0xE9]
        || win[69] != 0xBF
        || win[71..74] != [0x00, 0x00, 0x00]
    {
        return None;
    }
    match win[70] {
        0x10 => Some(false),
        0x12 => Some(true),
        _ => None,
    }
}

fn match_xefg_remap_set(win: &[u8]) -> Option<bool> {
    if win.len() < 25
        || win[0..10] != [0x83, 0xFA, 0x12, 0x74, 0x0E, 0x83, 0xFA, 0x0F, 0x0F, 0x84]
        || win[14..20] != [0x83, 0xFA, 0x10, 0x75, 0x0A, 0xBA]
        || win[21..25] != [0x00, 0x00, 0x00, 0xE9]
    {
        return None;
    }
    match win[20] {
        0x10 => Some(false),
        0x12 => Some(true),
        _ => None,
    }
}

fn scan_xefg_unlocker_sites(sections: &[super::mfg::ExecSlice<'_>]) -> XefgScanResult {
    let mut clamp: Option<(u32, bool)> = None;
    let mut cap: Option<(u32, bool)> = None;
    let mut remap_init: Option<(u32, bool)> = None;
    let mut remap_set: Option<(u32, bool)> = None;
    let mut dup_remap_init = false;
    let mut dup_remap_set = false;
    for sec in sections {
        for off in 0..sec.bytes.len() {
            let tail = &sec.bytes[off..];
            if let Some(patched) = match_xefg_clamp(tail) {
                if clamp.is_some() {
                    return XefgScanResult::Ambiguous;
                }
                clamp = Some((sec.rva + off as u32, patched));
            }
            if let Some(patched) = match_xefg_cap(tail) {
                if cap.is_some() {
                    return XefgScanResult::Ambiguous;
                }
                cap = Some((sec.rva + off as u32, patched));
            }
            if let Some(patched) = match_xefg_remap_init(tail) {
                if remap_init.is_some() {
                    dup_remap_init = true;
                } else {
                    remap_init = Some((sec.rva + off as u32, patched));
                }
            }
            if let Some(patched) = match_xefg_remap_set(tail) {
                if remap_set.is_some() {
                    dup_remap_set = true;
                } else {
                    remap_set = Some((sec.rva + off as u32, patched));
                }
            }
        }
    }
    match (clamp, cap) {
        (Some((clamp_rva, clamp_patched)), Some((cap_rva, cap_patched))) => XefgScanResult::Found(XefgUnlockSites {
            clamp_rva,
            clamp_patched,
            cap_rva,
            cap_patched,
            remap_init_rva: if dup_remap_init { None } else { remap_init },
            remap_set_rva: if dup_remap_set { None } else { remap_set },
        }),
        _ => XefgScanResult::NotFound,
    }
}

/// Unlocks Intel `libxess_fg.dll` in memory so non-Intel GPUs can run `3x`–`6x` (matching Classic `larp-src`).
fn try_unlock_xefg(fg_module: *mut c_void) {
    let hmod = fg_module as windows_sys::Win32::Foundation::HMODULE;
    let base = fg_module as *mut u8;
    let scan = match super::mfg::with_exec_slices(hmod, |_, sections| scan_xefg_unlocker_sites(sections)) {
        Ok(res) => res,
        Err(why) => {
            tracing::warn!(why, "XeSS MFG Unlocker: skipped PE scan of libxess_fg.dll");
            return;
        }
    };
    let sites = match scan {
        XefgScanResult::Found(sites) => sites,
        XefgScanResult::NotFound => {
            tracing::warn!("XeSS MFG Unlocker: gate signatures not found in libxess_fg.dll; keeping stock limit");
            return;
        }
        XefgScanResult::Ambiguous => {
            tracing::warn!("XeSS MFG Unlocker: multiple gate matches in libxess_fg.dll; keeping stock limit");
            return;
        }
    };
    if !sites.clamp_patched {
        // SAFETY: `sites.clamp_rva` is inside a validated committed `.text` region of `fg_module`.
        let p_max = unsafe { base.add(sites.clamp_rva as usize + 6) };
        let p_flag = unsafe { base.add(sites.clamp_rva as usize + 16) };
        if let Err(why) = super::mfg::patch_exec_read_bytes(p_max, &[5, 0, 0, 0])
            .and_then(|()| super::mfg::patch_exec_read_bytes(p_flag, &[0]))
        {
            tracing::warn!(why, "XeSS MFG Unlocker: failed to patch non-Intel clamp");
            return;
        }
    }
    if !sites.cap_patched {
        // SAFETY: `sites.cap_rva + 14` is inside the validated 42-byte signature.
        let p_cap = unsafe { base.add(sites.cap_rva as usize + 14) };
        if let Err(why) = super::mfg::patch_exec_read_bytes(p_cap, &[5]) {
            tracing::warn!(why, "XeSS MFG Unlocker: failed to patch SDK cap to 6x");
            return;
        }
    }
    let mut model_kept = false;
    if let Some((rva, patched)) = sites.remap_init_rva {
        if !patched {
            // SAFETY: `rva + 70` is inside the validated 74-byte signature.
            let p_model = unsafe { base.add(rva as usize + 70) };
            if let Err(why) = super::mfg::patch_exec_read_bytes(p_model, &[0x12]) {
                tracing::warn!(why, "XeSS MFG Unlocker: failed to keep non-Intel model 18 in Init");
            } else {
                model_kept = true;
            }
        } else {
            model_kept = true;
        }
    }
    if let Some((rva, patched)) = sites.remap_set_rva {
        if !patched {
            // SAFETY: `rva + 20` is inside the validated 25-byte signature.
            let p_model = unsafe { base.add(rva as usize + 20) };
            if let Err(why) = super::mfg::patch_exec_read_bytes(p_model, &[0x12]) {
                tracing::warn!(why, "XeSS MFG Unlocker: failed to keep non-Intel model 18 in SetNumInterpolatedFrames");
            }
        }
    }
    tracing::info!(
        clamp_rva = format_args!("{:#x}", sites.clamp_rva),
        cap_rva = format_args!("{:#x}", sites.cap_rva),
        model_18_kept = model_kept,
        max_x = 6,
        "XeSS MFG Unlocker: libxess_fg non-Intel 2x clamp and 4x SDK cap unlocked to 6x"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xess_multiplier_from_xess_fg_or_frame_generation() {
        assert_eq!(parse_env_multiplier(Some("2"), None), 2);
        assert_eq!(parse_env_multiplier(Some("4x"), None), 4);
        assert_eq!(parse_env_multiplier(Some("1"), None), 2);
        assert_eq!(parse_env_multiplier(Some("0"), None), 0);
        assert_eq!(parse_env_multiplier(Some("7"), None), 0);
        assert_eq!(parse_env_multiplier(None, Some("2x")), 2);
        assert_eq!(parse_env_multiplier(None, Some("3")), 3);
        assert_eq!(parse_env_multiplier(None, Some("off")), 0);
    }

    #[test]
    fn parses_xefg_ui_mode() {
        assert_eq!(parse_ui_mode(None), UI_MODE_BACKBUFFER_HUDLESS);
        assert_eq!(parse_ui_mode(Some("")), UI_MODE_BACKBUFFER_HUDLESS);
        assert_eq!(parse_ui_mode(Some("hudless")), UI_MODE_BACKBUFFER_HUDLESS);
        assert_eq!(parse_ui_mode(Some("auto")), UI_MODE_AUTO);
        assert_eq!(parse_ui_mode(Some("0")), UI_MODE_AUTO);
        assert_eq!(parse_ui_mode(Some("none")), UI_MODE_NONE);
        assert_eq!(parse_ui_mode(Some("1")), UI_MODE_NONE);
    }

    #[test]
    fn took_smoother_clamps_long_frames_and_resets_after_pause() {
        let mut took = Took::default();
        let mut now = Instant::now();
        let mut step = |ms: u64| {
            now += Duration::from_millis(ms);
            took.one(now)
        };
        assert_eq!(step(0), 0.0);
        assert!((step(16) - 16.0).abs() < 0.01);
        assert!((step(16) - 16.0).abs() < 0.01);
        // Single spike is clamped to 1.25x (+4 ms / 8 = +0.5 ms).
        assert!((step(48) - 16.5).abs() < 0.01);
        // Pause > 250 ms resets to 0.0, next frame seeds fresh.
        assert_eq!(step(300), 0.0);
        assert!((step(10) - 10.0).abs() < 0.01);
    }

    #[test]
    fn parses_fg_fence_cap_env() {
        assert!(parse_fence_cap(None));
        assert!(parse_fence_cap(Some("1")));
        assert!(parse_fence_cap(Some("on")));
        assert!(!parse_fence_cap(Some("0")));
        assert!(!parse_fence_cap(Some("off")));
        assert!(!parse_fence_cap(Some("FALSE")));
    }

    #[test]
    fn parses_sync_present_modes() {
        assert_eq!(parse_sync_present(None), SyncPresent::Full);
        assert_eq!(parse_sync_present(Some("")), SyncPresent::Full);
        assert_eq!(parse_sync_present(Some("1")), SyncPresent::Full);
        assert_eq!(parse_sync_present(Some("full")), SyncPresent::Full);
        assert_eq!(parse_sync_present(Some("prev")), SyncPresent::Prev);
        assert_eq!(parse_sync_present(Some(" OVERLAP ")), SyncPresent::Prev);
        assert_eq!(parse_sync_present(Some("1frame")), SyncPresent::Prev);
        assert_eq!(parse_sync_present(Some("0")), SyncPresent::Off);
        assert_eq!(parse_sync_present(Some("off")), SyncPresent::Off);
        assert_eq!(parse_sync_present(Some("FALSE")), SyncPresent::Off);
    }

    #[test]
    fn parses_diag_bool_flags() {
        assert!(!parse_bool_flag(None));
        assert!(!parse_bool_flag(Some("0")));
        assert!(!parse_bool_flag(Some("off")));
        assert!(parse_bool_flag(Some("1")));
        assert!(parse_bool_flag(Some("true")));
        assert!(parse_bool_flag(Some(" ON ")));
    }
}
