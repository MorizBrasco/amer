// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! NVIDIA Streamline: DLSS frame generation and Reflex, as larp-dilih 1.2.2 drives them (GPL-3.0; its way is Darner's).
//!
//! Streamline shows the frames: the window's buffers are its proxy, and one present of ours becomes the generated frames and the engine's own, at
//! the driver's pace. It is used with manual hooking: only the objects handed to `slUpgradeInterface` are proxies. The graphics queue is made
//! through its proxy of the device, and the native queue behind that does all our work.
//!
//! Loaded with `LARP_PC_STREAMLINE=1`, and nothing of this is without it. What it then does the player says by the options `frame_generation` and
//! `reflex`, also while the game runs (`LARP_FRAME_GENERATION`, `LARP_REFLEX` win over them, as with every option). NVIDIA's files are in
//! `streamline` beside the program (`LARP_PC_STREAMLINE_PATH`). What is missing is said in the log, and the game runs without it.
#![allow(dead_code, clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D12::{D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, ID3D12CommandQueue, ID3D12Device, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::IDXGIFactory2;
use windows::core::Interface;

use super::streamline_abi as abi;

const INTERPOSER: &str = "sl.interposer.dll";
/// The one [`super::dlss`] gives NGX.
const PROJECT_ID: &CStr = c"6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10";
const ENGINE_VERSION: &CStr = c"1.0";
const VIEWPORT: u32 = 0;
/// The state the copies of depth and motion rest in at present (D3D12_RESOURCE_STATE_COMMON = 0, matching ramegen::copies and Bare).
pub(crate) const INPUT_STATE: u32 = 0;

/// What the player chose last: see [`count`] and [`low_latency`].
static COUNT: AtomicU32 = AtomicU32::new(0);
static MODE: AtomicU32 = AtomicU32::new(1);

/// How many frames are to be generated to each of the engine's (2x is one).
pub(crate) fn count() -> u32 {
    COUNT.load(Relaxed)
}

/// The option `frame_generation`; from the next frame on (supports up to 6x = 5 generated frames).
pub(crate) fn generate(count: Option<f64>) {
    COUNT.store(count.map_or(0, |n| n.clamp(0.0, 5.0) as u32), Relaxed);
}

/// Reflex's mode: 0 off, 1 on, 2 with boost. While frames are generated it is never off: NVIDIA's frame generation does not run without.
pub(crate) fn low_latency() -> u32 {
    mode_with(MODE.load(Relaxed), count())
}

fn mode_with(chosen: u32, count: u32) -> u32 {
    chosen.max(u32::from(count > 0))
}

/// The option `reflex`; from the next frame on.
pub(crate) fn hold_back(mode: Option<f64>) {
    MODE.store(mode.map_or(1, |n| n.clamp(0.0, 2.0) as u32), Relaxed);
}

fn wanted() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| {
        if super::xefg::on() || super::between::is_selected() {
            return false;
        }
        if let Ok(v) = std::env::var("LARP_PC_STREAMLINE") {
            let t = v.trim();
            if t == "1" {
                return true;
            }
            if t == "0" {
                return false;
            }
        }
        crate::settings::initial_fg().is_some_and(|(gen_id, extra)| gen_id == 1 && extra > 0)
    })
}

/// Whether the two options do something: asked for, and nothing has failed (so far).
pub(crate) fn there() -> bool {
    wanted() && MISSING.get().is_none()
}

fn folder() -> PathBuf {
    for var in ["LARP_PC_STREAMLINE_PATH", "LARP_STREAMLINE_DIR"] {
        if let Some(dir) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            return PathBuf::from(dir);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let beside = dir.join("streamline");
            if beside.join(INTERPOSER).is_file() {
                return beside;
            }
            if let Some(parent_sl) = dir.parent().map(|p| p.join("streamline"))
                && parent_sl.join(INTERPOSER).is_file()
            {
                return parent_sl;
            }
            return beside;
        }
    }
    PathBuf::from("streamline")
}

/// The library's exports.
struct Sl {
    init: abi::SlInit,
    is_feature_supported: abi::SlIsFeatureSupported,
    set_tag_for_frame: abi::SlSetTagForFrame,
    get_feature_requirements: abi::SlGetFeatureRequirements,
    get_feature_version: abi::SlGetFeatureVersion,
    upgrade_interface: abi::SlUpgradeInterface,
    set_constants: abi::SlSetConstants,
    get_native_interface: abi::SlGetNativeInterface,
    get_feature_function: abi::SlGetFeatureFunction,
    get_new_frame_token: abi::SlGetNewFrameToken,
    set_d3d_device: abi::SlSetD3DDevice,
    evaluate_feature: abi::SlEvaluateFeature,
}

static SL: OnceLock<Sl> = OnceLock::new();

/// The per-feature functions, once the device is set.
struct Functions {
    dlssg_set_options: abi::SlDlssgSetOptions,
    dlssg_get_state: abi::SlDlssgGetState,
    reflex_set_options: abi::SlReflexSetOptions,
    reflex_sleep: abi::SlReflexSleep,
    pcl_set_marker: abi::SlPclSetMarker,
}

static FUNCTIONS: OnceLock<Functions> = OnceLock::new();

/// Streamline's proxies, kept for the run: the device the graphics queue
/// was made with, and that queue, which the swap chain is made on unless
/// it has a queue of its own ([`present_queue_wanted`]).
struct Proxies {
    _device: ID3D12Device,
    queue: ID3D12CommandQueue,
}


// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Proxies {}
// SAFETY: as above.
unsafe impl Sync for Proxies {}

static PROXIES: OnceLock<Proxies> = OnceLock::new();

/// Why Streamline's frame generation is not there (empty before the start
/// looked); set once.
static MISSING: OnceLock<String> = OnceLock::new();
/// The host's swap chain is Streamline's proxy.
static SWAP_CHAIN_PROXIED: AtomicBool = AtomicBool::new(false);
/// The most frames the card generates to each of the title's, as the driver
/// last said (1 until it says), after applying MFG unlocker policy.
static MOST: AtomicU32 = AtomicU32::new(1);
/// The raw native maximum reported by `slDLSSGGetState` (`0` before first query).
static NATIVE_MOST: AtomicU32 = AtomicU32::new(0);
/// Streamline refused >2x FG once; hold at 2x (1 generated) for the run.
static MFG_REFUSED: AtomicBool = AtomicBool::new(false);

fn effective_most(native_most: u32, mfg_refused: bool) -> u32 {
    if mfg_refused {
        1
    } else {
        super::mfg::effective_max_generated(native_most.clamp(1, 5)).clamp(1, 5)
    }
}

/// What the options last given say: on, and frames generated to each of the
/// title's (0 off). One caller at a time.
struct Given {
    on: bool,
    count: u32,
}

static GIVEN: Mutex<Given> = Mutex::new(Given { on: false, count: 0 });

fn given() -> std::sync::MutexGuard<'static, Given> {
    GIVEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the driver last said after a present: the frames it showed for it
/// (the title's and the generated), and its status.
static SHOWN: AtomicU32 = AtomicU32::new(0);
static STATUS: AtomicU32 = AtomicU32::new(0);
/// Presents with frame generation on, since the start.
static PRESENTS_ON: AtomicU64 = AtomicU64::new(0);
/// And all the frames the window showed for them.
static SHOWN_ALL: AtomicU64 = AtomicU64::new(0);

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

/// Loads Streamline and asks for frame generation and Reflex, where it was
/// chosen; before the host device is made. Fails soft: what is not there is
/// logged and left off.
pub(crate) fn init(card: LUID) {
    super::mfg::set_device_adapter(card);
    if !wanted() {
        let _ = MISSING.set("not asked for".into());
        return;
    }
    helper();
    // Register load-time Ada DLL notification BEFORE `slInit` / `slSetD3DDevice` so `nvngx_dlssg.dll`
    // and NVIDIA OTA `.bin` modules have both `ngx_mfg_gate` and `DLSSG.MultiFrameCountMax` patched
    // before `sl.dlss_g.dll` queries and caches the card's max generated frames.
    super::mfg::install_load_hook();
    super::mfg::try_unlock_loaded_providers();
    if let Err(why) = load_and_init(card) {
        tracing::warn!(folder = %folder().display(), "Streamline: {why}; no frame generation and no Reflex");
        let _ = MISSING.set(why);
    }
}

/// A library of the player's own that has to be there before Streamline (`LARP_PC_FG_HELPER`: its whole path), such as one that lets a card
/// generate more than one frame.
fn helper() {
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let Some(path) = std::env::var_os("LARP_PC_FG_HELPER").filter(|p| !p.is_empty()) else { return };
    let file = wide(Path::new(&path));
    // SAFETY: a path that ends; it stays for good.
    let there = Path::new(&path).is_file() && !unsafe { LoadLibraryW(file.as_ptr()) }.is_null();
    if there {
        super::mfg::set_external_loaded(true);
        tracing::info!("frame generation: {} is loaded", path.display());
    } else {
        tracing::warn!("frame generation: {} was not loaded ({})", path.display(), std::io::Error::last_os_error());
    }
}

fn load_and_init(luid: LUID) -> Result<(), String> {
    let dir = folder();
    let path = std::path::absolute(dir.join(INTERPOSER)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {INTERPOSER} in {} (LARP_PC_STREAMLINE_PATH)", dir.display()));
    }
    verify_signature(&path)?;
    let sl = match SL.get() {
        Some(sl) => sl,
        None => {
            let loaded = load(&path)?;
            SL.get_or_init(|| loaded)
        }
    };
    let dir_wide = wide(&dir);
    // Its own folder first, then DLSS's: NGX, which it sets up, finds that model too.
    let dlss_wide = wide(&crate::upscaler::folder().unwrap_or_else(|_| "dlss".into()));
    let paths = [dir_wide.as_ptr(), dlss_wide.as_ptr()];
    let log_dir = std::env::var_os("LARP_STREAMLINE_LOG").filter(|v| !v.is_empty() && v != "0").map(PathBuf::from);
    let log_wide = log_dir.as_deref().map(wide);
    let features = [abi::FEATURE_DLSS_G, abi::FEATURE_REFLEX, abi::FEATURE_PCL];
    let preferences = abi::Preferences {
        base: abi::BaseStructure::new(abi::PREFERENCES, 1),
        show_console: false,
        log_level: if log_dir.is_some() { abi::LOG_VERBOSE } else { abi::LOG_DEFAULT },
        paths_to_plugins: paths.as_ptr(),
        num_paths_to_plugins: paths.len() as u32,
        path_to_logs_and_data: log_wide.as_ref().map_or(std::ptr::null(), |w| w.as_ptr()),
        allocate_callback: std::ptr::null(),
        release_callback: std::ptr::null(),
        log_message_callback: Some(log_message),
        // No downloads: only what is in the folder runs.
        flags: abi::DISABLE_CL_STATE_TRACKING
            | abi::DISABLE_DEBUG_TEXT
            | abi::USE_MANUAL_HOOKING
            | abi::USE_DXGI_FACTORY_PROXY
            | abi::USE_FRAME_BASED_RESOURCE_TAGGING,
        features_to_load: features.as_ptr(),
        num_features_to_load: features.len() as u32,
        application_id: 0,
        engine: abi::ENGINE_CUSTOM,
        engine_version: ENGINE_VERSION.as_ptr(),
        project_id: PROJECT_ID.as_ptr(),
        render_api: abi::RENDER_API_D3D12,
    };
    // SAFETY: a filled preferences structure; the library copies what it keeps.
    let code = unsafe { (sl.init)(&preferences, abi::SDK_VERSION) };
    if code != abi::RESULT_OK {
        return Err(format!("slInit failed: {} ({code})", abi::result_name(code)));
    }
    let supported = |feature: u32, name: &str| -> Result<(), String> {
        let info = abi::AdapterInfo {
            base: abi::BaseStructure::new(abi::ADAPTER_INFO, 1),
            device_luid: std::ptr::from_ref(&luid).cast(),
            device_luid_size: size_of_val(&luid) as u32,
            vk_physical_device: std::ptr::null_mut(),
        };
        // SAFETY: an adapter description that lives through the call.
        let code = unsafe { (sl.is_feature_supported)(feature, &info) };
        let needs = requirements(sl, feature);
        if code == abi::RESULT_OK {
            tracing::info!(requirements = needs, "Streamline: {name} is supported on this card");
            Ok(())
        } else {
            let hint = match code {
                abi::RESULT_OS_DISABLED_HWS => " (turn on Hardware-accelerated GPU scheduling in Windows' graphics settings)",
                abi::RESULT_DRIVER_OUT_OF_DATE => " (update the NVIDIA driver)",
                _ => "",
            };
            Err(format!("{name} is not supported here: {} ({code}){hint}; {needs}", abi::result_name(code)))
        }
    };
    supported(abi::FEATURE_DLSS_G, "DLSS frame generation")?;
    supported(abi::FEATURE_REFLEX, "Reflex")?;
    tracing::info!(library = %path.display(), sdk = "2.14.16", "Streamline loaded (manual hooking, no downloads)");
    Ok(())
}

fn requirements(sl: &Sl, feature: u32) -> String {
    // SAFETY: plain data; pointers null, counts zero.
    let mut r: abi::FeatureRequirements = unsafe { std::mem::zeroed() };
    r.base = abi::BaseStructure::new(abi::FEATURE_REQUIREMENTS, 2);
    // SAFETY: a structure to fill.
    if unsafe { (sl.get_feature_requirements)(feature, &mut r) } != abi::RESULT_OK {
        return "requirements not known".into();
    }
    format!(
        "OS {} (needs {}), driver {} (needs {}){}{}",
        r.os_version_detected,
        r.os_version_required,
        r.driver_version_detected,
        r.driver_version_required,
        if r.flags & abi::REQUIRES_HARDWARE_SCHEDULING != 0 { ", hardware GPU scheduling" } else { "" },
        if r.flags & abi::REQUIRES_VSYNC_OFF != 0 { ", v-sync off" } else { "" },
    )
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn load(path: &Path) -> Result<Sl, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let file = wide(path);
    // Its own folder and System32 only, never the current folder.
    // SAFETY: a terminated full path.
    let module =
        unsafe { LoadLibraryExW(file.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(format!("{INTERPOSER} did not load ({})", std::io::Error::last_os_error()));
    }
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{INTERPOSER} has no {}", name.to_string_lossy()))
    };
    macro_rules! get {
        ($name:literal, $t:ty) => {
            // SAFETY: the export of that name has the header's signature.
            unsafe { std::mem::transmute::<*const c_void, $t>(find($name)?) }
        };
    }
    // The module stays loaded for the run.
    Ok(Sl {
        init: get!(c"slInit", abi::SlInit),
        is_feature_supported: get!(c"slIsFeatureSupported", abi::SlIsFeatureSupported),
        set_tag_for_frame: get!(c"slSetTagForFrame", abi::SlSetTagForFrame),
        get_feature_requirements: get!(c"slGetFeatureRequirements", abi::SlGetFeatureRequirements),
        get_feature_version: get!(c"slGetFeatureVersion", abi::SlGetFeatureVersion),
        upgrade_interface: get!(c"slUpgradeInterface", abi::SlUpgradeInterface),
        set_constants: get!(c"slSetConstants", abi::SlSetConstants),
        get_native_interface: get!(c"slGetNativeInterface", abi::SlGetNativeInterface),
        get_feature_function: get!(c"slGetFeatureFunction", abi::SlGetFeatureFunction),
        get_new_frame_token: get!(c"slGetNewFrameToken", abi::SlGetNewFrameToken),
        set_d3d_device: get!(c"slSetD3DDevice", abi::SlSetD3DDevice),
        evaluate_feature: get!(c"slEvaluateFeature", abi::SlEvaluateFeature),
    })
}

/// Streamline's own log lines: errors and warnings in the log (each the
/// first time and then every thousandth), the rest at debug.
unsafe extern "C" fn log_message(kind: u32, message: *const c_char) {
    if message.is_null() {
        return;
    }
    // SAFETY: a terminated message for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let text = text.trim_end();
    if text.contains("was not requested by the host") {
        return;
    }
    match kind {
        abi::LOG_ERROR | abi::LOG_WARN => {
            static SEEN: Mutex<Option<std::collections::HashMap<String, u64>>> = Mutex::new(None);
            // Without its leading `[time][thread]` marks, which change.
            let key = text.rsplit(']').next().unwrap_or(text).trim().to_owned();
            let times = {
                let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                let seen = seen.get_or_insert_with(Default::default);
                if seen.len() >= 4096 && !seen.contains_key(&key) {
                    1
                } else {
                    let n = seen.entry(key).or_insert(0);
                    *n += 1;
                    *n
                }
            };
            if times == 1 || times.is_multiple_of(1000) {
                if kind == abi::LOG_ERROR {
                    tracing::error!(target: "streamline", times, "{text}");
                } else {
                    tracing::warn!(target: "streamline", times, "{text}");
                }
            }
        }
        _ => tracing::debug!(target: "streamline", "{text}"),
    }
}

/// The host device is made: Streamline is given it, its feature functions
/// are fetched, and the graphics queue is made through its proxy of the
/// device. The native queue behind that proxy, for all the host's graphics
/// work; `None` to make the queue as before.
pub(crate) fn device_made(device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    let sl = SL.get()?;
    if MISSING.get().is_some() {
        return None;
    }
    let fail = |why: String| {
        tracing::warn!("Streamline: {why}; its frame generation is off for this run");
        let _ = MISSING.set(why);
        None
    };
    // SAFETY: the native device.
    let code = unsafe { (sl.set_d3d_device)(device.as_raw()) };
    if code != abi::RESULT_OK {
        return fail(format!("slSetD3DDevice failed: {} ({code})", abi::result_name(code)));
    }
    let function = |feature: u32, name: &CStr| -> Result<*mut c_void, String> {
        let mut f = std::ptr::null_mut();
        // SAFETY: a terminated name and an out pointer.
        let code = unsafe { (sl.get_feature_function)(feature, name.as_ptr(), &mut f) };
        if code != abi::RESULT_OK || f.is_null() {
            return Err(format!("no {} ({}, {code})", name.to_string_lossy(), abi::result_name(code)));
        }
        Ok(f)
    };
    macro_rules! f {
        ($feature:expr, $name:literal, $t:ty) => {
            // SAFETY: the function of that name has the header's signature.
            match function($feature, $name) {
                Ok(f) => unsafe { std::mem::transmute::<*mut c_void, $t>(f) },
                Err(why) => return fail(why),
            }
        };
    }
    let functions = Functions {
        dlssg_set_options: f!(abi::FEATURE_DLSS_G, c"slDLSSGSetOptions", abi::SlDlssgSetOptions),
        dlssg_get_state: f!(abi::FEATURE_DLSS_G, c"slDLSSGGetState", abi::SlDlssgGetState),
        reflex_set_options: f!(abi::FEATURE_REFLEX, c"slReflexSetOptions", abi::SlReflexSetOptions),
        reflex_sleep: f!(abi::FEATURE_REFLEX, c"slReflexSleep", abi::SlReflexSleep),
        pcl_set_marker: f!(abi::FEATURE_PCL, c"slPCLSetMarker", abi::SlPclSetMarker),
    };
    let loaded_features = [(abi::FEATURE_DLSS_G, "DLSS frame generation"), (abi::FEATURE_REFLEX, "Reflex")];
    for (feature, name) in loaded_features {
        let mut version = abi::FeatureVersion {
            base: abi::BaseStructure::new(abi::FEATURE_VERSION, 1),
            version_sl: abi::Version::default(),
            version_ngx: abi::Version::default(),
        };
        // SAFETY: a structure to fill.
        if unsafe { (sl.get_feature_version)(feature, &mut version) } == abi::RESULT_OK {
            tracing::info!(streamline = %version.version_sl, ngx = %version.version_ngx, "Streamline: {name} loaded");
        }
    }
    // Unlock Ada RTX 40xx 3x-6x DLSS MFG once Streamline loads `nvngx_dlssg.dll`.
    if super::mfg::enabled() || count() > 1 {
        super::mfg::try_unlock_loaded_providers();
    }
    // The graphics queue through the device's proxy.
    let mut raw = device.as_raw();
    // SAFETY: an owned reference of ours; on success `raw` is a new proxy
    // that holds its own reference to the device.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != abi::RESULT_OK || raw.is_null() || raw == device.as_raw() {
        return fail(format!("the device was not upgraded: {} ({code})", abi::result_name(code)));
    }
    // SAFETY: the proxy's one reference, now ours.
    let proxy_device = unsafe { ID3D12Device::from_raw(raw) };
    let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
    // SAFETY: plain queue creation through the proxy.
    let proxy_queue: ID3D12CommandQueue = match unsafe { proxy_device.CreateCommandQueue(&desc) } {
        Ok(q) => q,
        Err(e) => return fail(format!("no queue from the device's proxy ({e})")),
    };
    let mut native = std::ptr::null_mut();
    // SAFETY: a proxy queue; the native one comes back with a reference.
    let code = unsafe { (sl.get_native_interface)(proxy_queue.as_raw(), &mut native) };
    if code != abi::RESULT_OK || native.is_null() {
        return fail(format!("no native queue behind the proxy: {} ({code})", abi::result_name(code)));
    }
    // SAFETY: the reference slGetNativeInterface added.
    let native = unsafe { ID3D12CommandQueue::from_raw(native) };
    let _ = FUNCTIONS.set(functions);
    let _ = PROXIES.set(Proxies { _device: proxy_device, queue: proxy_queue });
    tracing::info!("Streamline: the host's graphics queue was made through its proxy of the device");
    Some(native)
}

/// For the swap chain: Streamline's proxy of `factory` and the queue proxy
/// to make it on (its own where there is one, [`present_queue_wanted`]);
/// `None` to make it as before.
pub(crate) fn swap_chain_factory(factory: &IDXGIFactory2) -> Option<(IDXGIFactory2, ID3D12CommandQueue)> {
    let sl = SL.get()?;
    FUNCTIONS.get()?;
    let proxies = PROXIES.get()?;
    let queue = proxies.queue.clone();
    let mut raw = factory.as_raw();
    // SAFETY: as for the device: a new proxy with its own reference.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != abi::RESULT_OK || raw.is_null() || raw == factory.as_raw() {
        let why = format!("the DXGI factory was not upgraded: {} ({code})", abi::result_name(code));
        tracing::warn!("Streamline: {why}; its frame generation is off");
        let _ = MISSING.set(why);
        return None;
    }
    // SAFETY: the proxy's reference, now ours.
    Some((unsafe { IDXGIFactory2::from_raw(raw) }, queue))
}

/// The swap chain was made through the proxy, or could not be (`error`):
/// then it was made as before and Streamline's frame generation stays off.
pub(crate) fn swap_chain_made(proxied: bool, error: Option<&windows::core::Error>) {
    SWAP_CHAIN_PROXIED.store(proxied, Release);
    if proxied {
        tracing::info!("Streamline: the swap chain is Streamline's proxy; its frame generation can run on the host's presents");
    } else {
        let why = format!("the swap chain could not be made through the proxy ({})", error.map(|e| e.to_string()).unwrap_or_default());
        tracing::warn!("Streamline: {why}; made as before, its frame generation off");
        let _ = MISSING.set(why);
    }
}

/// Streamline's frame generation can run: loaded, the device handed over,
/// and the swap chain its proxy.
pub(crate) fn ready() -> bool {
    FUNCTIONS.get().is_some() && SWAP_CHAIN_PROXIED.load(Acquire)
}

/// The most frames Streamline's frame generation makes to each of the
/// title's, or why it is not there. Before the swap chain is made, what the
/// start found.
pub fn offered() -> Result<u32, String> {
    if let Some(why) = MISSING.get() {
        return Err(why.clone());
    }
    if FUNCTIONS.get().is_none() {
        return Err("Streamline did not start".into());
    }
    Ok(MOST.load(Relaxed).max(1))
}

// Reflex, for `crate::reflex` while Streamline is in: Streamline's
// frame generation needs its sleep and markers to come through Streamline.

/// Streamline's Reflex can take the layer's sleep and markers.
pub(crate) fn reflex_ready() -> bool {
    FUNCTIONS.get().is_some()
}

/// The driver's low latency mode through Streamline: 0 off, 1 on, 2 on with
/// boost. Streamline's result.
pub(crate) fn reflex_mode(mode: u32) -> i32 {
    let Some(f) = FUNCTIONS.get() else { return -1 };
    let options = abi::ReflexOptions {
        base: abi::BaseStructure::new(abi::REFLEX_OPTIONS, 1),
        mode,
        frame_limit_us: 0,
        use_markers_to_optimize: false,
        virtual_key: 0,
        id_thread: 0,
    };
    // SAFETY: filled options.
    unsafe { (f.reflex_set_options)(&options) }
}

fn token(frame: u64) -> Option<*mut abi::FrameToken> {
    let sl = SL.get()?;
    let index = (frame as u32).max(1);
    let mut token = std::ptr::null_mut();
    // SAFETY: an out pointer and an index.
    let code = unsafe { (sl.get_new_frame_token)(&mut token, &index) };
    (code == abi::RESULT_OK && !token.is_null()).then_some(token)
}

/// Reflex's sleep before the simulation of `frame`.
pub(crate) fn reflex_sleep(frame: u64) -> i32 {
    let (Some(f), Some(token)) = (FUNCTIONS.get(), token(frame)) else { return -1 };
    // SAFETY: thread-safe per `sl_reflex.h` for a live frame token.
    unsafe { (f.reflex_sleep)(token) }
}

/// A latency marker (`NV_LATENCY_MARKER_TYPE`, the same numbers as
/// Streamline's `PCLMarker`) for `frame`.
pub(crate) fn reflex_marker(kind: u32, frame: u64) -> i32 {
    let (Some(f), Some(token)) = (FUNCTIONS.get(), token(frame)) else { return -1 };
    // SAFETY: thread-safe per `sl_pcl.h` for a live frame token.
    unsafe { (f.pcl_set_marker)(kind, token) }
}

/// What a frame gives frame generation: our copies of its depth and motion
/// vectors (in [`INPUT_STATE`]) and what its upscaler dispatch said.
#[derive(Clone, Copy)]
pub(crate) struct Frame<'a> {
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    pub render: [u32; 2],
    pub vectors_size: [u32; 2],
    /// FidelityFX's: multiplies the motion vectors into render pixels.
    pub vectors_scale: [f32; 2],
    /// In render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    pub planes: [f32; 2],
    /// Vertical, radians.
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    /// The title's camera for this frame and how it moved since the frame
    /// before ([`Camera`]); without it, a camera at the origin that never
    /// moves (the larp-framegen build's constants).
    pub camera: Option<Camera>,
    /// The frame's colour without the interface, at the back buffer's size,
    /// in the state given; tagged where there is one.
    pub hudless: Option<(&'a ID3D12Resource, u32)>,
}

/// The title's camera as Streamline takes it (row vectors, its layout):
/// camera space to clip space and back, without jitter; this frame's clip
/// space to the frame before's and back; the camera's place and axes in the
/// world; and its projection.
#[derive(Clone, Copy)]
pub(crate) struct Camera {
    pub view_to_clip: abi::Float4x4,
    pub clip_to_view: abi::Float4x4,
    pub clip_to_prev_clip: abi::Float4x4,
    pub prev_clip_to_clip: abi::Float4x4,
    pub position: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    pub near: f32,
    pub far: f32,
    /// Vertical, radians.
    pub fov: f32,
    pub aspect: f32,
}

const IDENTITY: abi::Float4x4 = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

/// A left-handed perspective projection in Streamline's layout (row
/// vectors): depth 0 at `near` and 1 at `far`, or reversed (Darner's).
fn projection(near: f32, far: f32, fov_y: f32, aspect: f32, inverted: bool) -> abi::Float4x4 {
    // A plane that is not a number (or a near plane at infinity) gives no
    // projection.
    if far.is_nan() || !(near > 0.0 && near.is_finite() && fov_y > 0.0 && fov_y < std::f32::consts::PI && aspect > 0.0) {
        return IDENTITY;
    }
    let y = 1.0 / (fov_y * 0.5).tan();
    let x = y / aspect;
    let infinite = !far.is_finite() || far > 1e30 || far <= near;
    let (a, b) = match (infinite, inverted) {
        (false, false) => (far / (far - near), -near * far / (far - near)),
        (false, true) => (near / (near - far), far * near / (far - near)),
        (true, false) => (1.0, -near),
        (true, true) => (0.0, near),
    };
    [[x, 0.0, 0.0, 0.0], [0.0, y, 0.0, 0.0], [0.0, 0.0, a, 1.0], [0.0, 0.0, b, 0.0]]
}

/// The inverse of [`projection`]'s form.
fn unprojection(m: &abi::Float4x4) -> abi::Float4x4 {
    let (x, y, a, b) = (m[0][0], m[1][1], m[2][2], m[3][2]);
    if x == 0.0 || y == 0.0 || b == 0.0 {
        return IDENTITY;
    }
    [[1.0 / x, 0.0, 0.0, 0.0], [0.0, 1.0 / y, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, 1.0, -a / b]]
}

/// Whether the title's camera is given to Streamline where there is one
/// (the default); `LARP_PC_FG_CAMERA=0` gives the projection only, as
/// Darner does, camera motion left to the motion vectors. Read once.
pub(crate) fn title_camera() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LARP_PC_FG_CAMERA").is_none_or(|v| v != "0");
        if !on {
            tracing::info!("Streamline: LARP_PC_FG_CAMERA=0: the projection only, not the title's camera");
        }
        on
    })
}

/// The frame's camera as given to Streamline: none with
/// `LARP_PC_FG_CAMERA=0`.
fn camera_of<'a>(f: &'a Frame) -> Option<&'a Camera> {
    f.camera.as_ref().filter(|_| title_camera())
}

/// The last tagged frame's render, motion vector and back buffer sizes;
/// a frame tagged at other sizes starts anew (reset). None after a resize.
static SIZES: Mutex<Option<[[u32; 2]; 3]>> = Mutex::new(None);

/// Whether a frame's numbers are fit to give Streamline: its jitter, motion
/// vector scale and planes are numbers (the far plane may be infinite: an
/// endless projection), and its render and motion vector sizes are not 0
/// and fit in the copies (`copies`: depth's and the motion vectors' width
/// and height).
fn fit(jitter: [f32; 2], vectors_scale: [f32; 2], planes: [f32; 2], sizes: [[u32; 2]; 2], copies: [(u64, u32); 2]) -> bool {
    let finite = jitter.iter().chain(&vectors_scale).all(|v| v.is_finite());
    let planes = !planes.iter().any(|p| p.is_nan()) && planes[0].min(planes[1]).is_finite();
    let sizes = sizes
        .into_iter()
        .zip(copies)
        .all(|(size, (width, height))| !size.contains(&0) && u64::from(size[0]) <= width && size[1] <= height);
    finite && planes && sizes
}

/// A frame's constants. With the title's camera ([`Frame::camera`]) its
/// matrices, place and axes, so DLSS-G knows how the camera moved between
/// the frames (what a moving object uncovers is placed by it). Without, as
/// Darner makes them: the projection made of the field of view, the aspect
/// and the depth range; camera motion only in the motion vectors, the camera
/// at the origin and clip-to-previous-clip the identity. With
/// `LARP_PC_FG_CAMERA=0` ([`title_camera`]) always the latter.
fn constants(f: &Frame) -> abi::Constants {
    let scale = |i: usize| {
        let s = if f.vectors_scale[i] == 0.0 { f.vectors_size[i] as f32 } else { f.vectors_scale[i] };
        s / f.vectors_size[i].max(1) as f32
    };
    if let Some(c) = camera_of(f) {
        return abi::Constants {
            base: abi::BaseStructure::new(abi::CONSTANTS, 2),
            camera_view_to_clip: c.view_to_clip,
            clip_to_camera_view: c.clip_to_view,
            clip_to_lens_clip: IDENTITY,
            clip_to_prev_clip: c.clip_to_prev_clip,
            prev_clip_to_clip: c.prev_clip_to_clip,
            jitter_offset: f.jitter,
            mvec_scale: [scale(0), scale(1)],
            camera_pinhole_offset: [0.0, 0.0],
            camera_pos: c.position,
            camera_up: c.up,
            camera_right: c.right,
            camera_fwd: c.forward,
            camera_near: c.near,
            camera_far: c.far,
            camera_fov: c.fov,
            camera_aspect_ratio: c.aspect,
            motion_vectors_invalid_value: 0.0,
            depth_inverted: abi::boolean(f.depth_inverted),
            camera_motion_included: abi::TRUE,
            motion_vectors_3d: abi::FALSE,
            reset: abi::boolean(f.reset),
            orthographic_projection: abi::FALSE,
            motion_vectors_dilated: abi::FALSE,
            motion_vectors_jittered: abi::boolean(f.vectors_jittered),
            min_relative_linear_depth_object_separation: 40.0,
        };
    }
    let (near, far) = (f.planes[0].min(f.planes[1]), f.planes[0].max(f.planes[1]));
    let aspect = f.render[0].max(1) as f32 / f.render[1].max(1) as f32;
    let to_clip = projection(near, far, f.fov, aspect, f.depth_inverted);
    abi::Constants {
        base: abi::BaseStructure::new(abi::CONSTANTS, 2),
        camera_view_to_clip: to_clip,
        clip_to_camera_view: unprojection(&to_clip),
        clip_to_lens_clip: IDENTITY,
        clip_to_prev_clip: IDENTITY,
        prev_clip_to_clip: IDENTITY,
        jitter_offset: f.jitter,
        mvec_scale: [scale(0), scale(1)],
        camera_pinhole_offset: [0.0, 0.0],
        camera_pos: [0.0, 0.0, 0.0],
        camera_up: [0.0, 1.0, 0.0],
        camera_right: [1.0, 0.0, 0.0],
        camera_fwd: [0.0, 0.0, 1.0],
        camera_near: near,
        camera_far: far,
        camera_fov: f.fov,
        camera_aspect_ratio: aspect,
        motion_vectors_invalid_value: 0.0,
        depth_inverted: abi::boolean(f.depth_inverted),
        camera_motion_included: abi::TRUE,
        motion_vectors_3d: abi::FALSE,
        reset: abi::boolean(f.reset),
        orthographic_projection: abi::FALSE,
        motion_vectors_dilated: abi::FALSE,
        motion_vectors_jittered: abi::boolean(f.vectors_jittered),
        min_relative_linear_depth_object_separation: 40.0,
    }
}

/// Before the host presents a title frame of `size` through Streamline's
/// swap chain: the frame's constants and tags (with `frame`, the inputs of
/// its upscaler dispatch; without, tags emptied: a menu or a load), and the
/// options for `count` frames generated to it (0 off), given when they
/// change. `number` is the frame's number in Reflex's markers. True if
/// frames are generated to it.
pub(crate) fn present(number: u64, frame: Option<&Frame>, size: [u32; 2], buffers: u32, count: u32) -> bool {
    if !ready() {
        return false;
    }
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else { return false };
    let Some(token) = token(number) else {
        once!(warn, number, "Streamline: no frame token; frames are presented as they are");
        return false;
    };
    let viewport = abi::ViewportHandle::new(VIEWPORT);
    let mut given = given();
    // A frame whose numbers are not fit ([`fit`]) is not tagged: frame
    // generation is off for it, as in a menu.
    let frame = frame.filter(|f| {
        let copies = [f.depth, f.vectors].map(|t| {
            // SAFETY: the description of a live texture.
            let desc = unsafe { t.GetDesc() };
            (desc.Width, desc.Height)
        });
        let fit = fit(f.jitter, f.vectors_scale, f.planes, [f.render, f.vectors_size], copies);
        if !fit {
            once!(
                warn,
                render = ?f.render,
                motion_vectors = ?f.vectors_size,
                copies = ?copies,
                jitter = ?f.jitter,
                mvec_scale = ?f.vectors_scale,
                planes = ?f.planes,
                "Streamline: a frame not tagged: its numbers are not finite or its sizes do not fit the copies (the first is logged)"
            );
        }
        fit
    });
    let tagged = match frame {
        Some(f) if count > 0 => {
            let sizes = [f.render, f.vectors_size, size];
            let mut last_sizes = SIZES.lock().unwrap_or_else(|e| e.into_inner());
            let mut constants = constants(f);
            // Other sizes than the last tagged frame's: start anew.
            if *last_sizes != Some(sizes) {
                constants.reset = abi::TRUE;
            }
            // SAFETY: constants for this frame and viewport.
            let code = unsafe { (sl.set_constants)(&constants, token, &viewport) };
            if code != abi::RESULT_OK {
                once!(warn, "Streamline frame generation: slSetConstants: {} ({code})", abi::result_name(code));
            }
            let mut depth = abi::Resource::texture(f.depth.as_raw(), INPUT_STATE);
            let mut vectors = abi::Resource::texture(f.vectors.as_raw(), INPUT_STATE);
            // The colour without the interface where there is one; else the
            // tag emptied, so none of an earlier frame's is taken.
            let mut hudless = f.hudless.map(|(t, state)| abi::Resource::texture(t.as_raw(), state));
            let hudless_tag = match hudless.as_mut() {
                Some(r) => abi::ResourceTag::new(r, abi::BUFFER_HUDLESS_COLOR, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(size)),
                None => abi::ResourceTag::new(std::ptr::null_mut(), abi::BUFFER_HUDLESS_COLOR, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(size)),
            };
            let tags = [
                abi::ResourceTag::new(&mut depth, abi::BUFFER_DEPTH, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(f.render)),
                abi::ResourceTag::new(&mut vectors, abi::BUFFER_MOTION_VECTORS, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(f.vectors_size)),
                hudless_tag,
            ];
            // SAFETY: tags of live textures in the state they are in at the
            // present, which follows the lists that wrote them on the queue.
            let tagged = unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
            if tagged != abi::RESULT_OK {
                once!(warn, "Streamline frame generation: slSetTagForFrame: {} ({tagged})", abi::result_name(tagged));
            }
            once!(
                info,
                render = ?f.render,
                motion_vectors = ?f.vectors_size,
                picture = ?size,
                near = constants.camera_near,
                far = constants.camera_far,
                fov = constants.camera_fov,
                depth_inverted = f.depth_inverted,
                jitter = ?constants.jitter_offset,
                mvec_scale = ?constants.mvec_scale,
                camera = camera_of(f).is_some(),
                hudless = f.hudless.is_some(),
                "Streamline frame generation: the first frame with depth and motion vectors tagged"
            );
            // Said once each, when the title's camera or the colour without
            // the interface comes or goes.
            static HAD: AtomicU32 = AtomicU32::new(u32::MAX);
            let has = u32::from(camera_of(f).is_some()) | (u32::from(f.hudless.is_some()) << 1);
            if HAD.swap(has, Relaxed) != has {
                tracing::info!(
                    camera = camera_of(f).is_some(),
                    hudless = f.hudless.is_some(),
                    "Streamline: the title's camera (else a still one at the origin) and the colour without the interface, as given now"
                );
            }
            let done = code == abi::RESULT_OK && tagged == abi::RESULT_OK;
            if done {
                *last_sizes = Some(sizes);
            }
            done
        }
        _ => {
            if given.on {
                // What was tagged may no longer hold what it did.
                let tags = [abi::BUFFER_DEPTH, abi::BUFFER_MOTION_VECTORS, abi::BUFFER_HUDLESS_COLOR]
                    .map(|kind| abi::ResourceTag::new(std::ptr::null_mut(), kind, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(size)));
                // SAFETY: null tags.
                unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
            }
            false
        }
    };
    let on = tagged && count > 0;
    if on && count > 1 && !MFG_REFUSED.load(Relaxed) && !super::mfg::gate_patched() {
        super::mfg::try_unlock_loaded_providers();
        let raw = NATIVE_MOST.load(Relaxed);
        if raw > 0 {
            MOST.store(effective_most(raw, false), Relaxed);
        }
    }
    let wanted = if on {
        if MFG_REFUSED.load(Relaxed) {
            1
        } else if given.on {
            count.min(MOST.load(Relaxed).max(1))
        } else {
            count
        }
    } else {
        0
    };
    if on != given.on || wanted != given.count {
        if wanted > 1 {
            super::mfg::try_unlock_loaded_providers();
        }
        let mut options = abi::DlssgOptions::new(if on { abi::DLSSG_ON } else { abi::DLSSG_OFF });
        options.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        options.num_back_buffers = buffers;
        options.color_width = size[0];
        options.color_height = size[1];
        options.on_error_callback = Some(present_error);
        options.num_frames_to_generate = 1;
        let mut native_most = NATIVE_MOST.load(Relaxed).clamp(1, 5);
        if on {
            // The most the driver makes for these back buffers and size.
            let mut state = abi::DlssgState::default();
            // SAFETY: a structure to fill, with the options it reads.
            let code = unsafe { (functions.dlssg_get_state)(&viewport, &mut state, &options) };
            // `sl.dlss_g.dll` may load `nvngx_dlssg.dll` lazily inside `dlssg_get_state`.
            if count > 1 && !super::mfg::gate_patched() {
                super::mfg::try_unlock_loaded_providers();
            }
            native_most = if code == abi::RESULT_OK || code == abi::RESULT_WARN_OUT_OF_VRAM {
                state.num_frames_to_generate_max.clamp(1, 5)
            } else {
                1
            };
            NATIVE_MOST.store(native_most, Relaxed);
            let most = effective_most(native_most, MFG_REFUSED.load(Relaxed));
            MOST.store(most, Relaxed);
            options.num_frames_to_generate = count.min(most).max(1);
        }
        // SAFETY: filled options for the viewport, on the presenting thread.
        let mut code = unsafe { (functions.dlssg_set_options)(&viewport, &options) };
        // If >2x was refused by Streamline (e.g. code=38), fall back to native_most (if >1) or 2x (1 generated) so FG never stays off!
        if on && options.num_frames_to_generate > 1 && code != abi::RESULT_OK && code != abi::RESULT_WARN_OUT_OF_VRAM {
            let requested = options.num_frames_to_generate;
            let fallback = if native_most > 1 && native_most < requested { native_most } else { 1 };
            tracing::warn!(
                generated_each = requested,
                fallback_each = fallback,
                code,
                result = abi::result_name(code),
                "Streamline: >2x FG refused, falling back"
            );
            if fallback == 1 {
                MFG_REFUSED.store(true, Relaxed);
            }
            MOST.store(fallback, Relaxed);
            options.num_frames_to_generate = fallback;
            code = unsafe { (functions.dlssg_set_options)(&viewport, &options) };
            if fallback > 1 && code != abi::RESULT_OK && code != abi::RESULT_WARN_OUT_OF_VRAM {
                MFG_REFUSED.store(true, Relaxed);
                MOST.store(1, Relaxed);
                options.num_frames_to_generate = 1;
                code = unsafe { (functions.dlssg_set_options)(&viewport, &options) };
            }
        }
        tracing::info!(
            on,
            generated_each = if on { options.num_frames_to_generate } else { 0 },
            most = MOST.load(Relaxed),
            native_most,
            code,
            result = abi::result_name(code),
            "Streamline frame generation switched"
        );
        if code == abi::RESULT_OK || code == abi::RESULT_WARN_OUT_OF_VRAM {
            given.on = on;
            given.count = if on { options.num_frames_to_generate } else { 0 };
            // `sl.dlss_g.dll` can load `nvngx_dlssg.dll` lazily on the first `DLSSG_ON`: patch now so the next frame upgrades to 3x-6x.
            if on && !MFG_REFUSED.load(Relaxed) && !super::mfg::gate_patched() {
                super::mfg::try_unlock_loaded_providers();
                let unlocked = effective_most(native_most, false);
                if unlocked > MOST.load(Relaxed) {
                    MOST.store(unlocked, Relaxed);
                    tracing::info!(most = unlocked, "Streamline: Ada MFG gate unlocked after provider load");
                }
            }
            if !on {
                SHOWN.store(0, Relaxed);
            }
        }
    }
    if given.on {
        PRESENTS_ON.fetch_add(1, Relaxed);
    }
    given.on
}

unsafe extern "C" fn present_error(error: *const i32) {
    // SAFETY: the error for the call.
    let code = unsafe { error.as_ref() }.copied().unwrap_or(0);
    once!(warn, hresult = format_args!("{:#x}", code as u32), "Streamline frame generation: a present failed");
}

/// After the host's present through Streamline's swap chain: what the
/// driver showed for it, and a change of its status, for the log.
pub(crate) fn presented() {
    if !ready() || !given().on {
        return;
    }
    let Some(functions) = FUNCTIONS.get() else { return };
    let mut state = abi::DlssgState::default();
    let viewport = abi::ViewportHandle::new(VIEWPORT);
    // SAFETY: a structure to fill, no options.
    let code = unsafe { (functions.dlssg_get_state)(&viewport, &mut state, std::ptr::null()) };
    if code != abi::RESULT_OK {
        return;
    }
    SHOWN.store(state.num_frames_actually_presented, Relaxed);
    SHOWN_ALL.fetch_add(u64::from(state.num_frames_actually_presented), Relaxed);
    if state.num_frames_to_generate_max > 0 {
        let native_most = state.num_frames_to_generate_max.clamp(1, 5);
        NATIVE_MOST.store(native_most, Relaxed);
        MOST.store(effective_most(native_most, MFG_REFUSED.load(Relaxed)), Relaxed);
    }
    let before = STATUS.swap(state.status, Relaxed);
    if state.status != before {
        tracing::warn!(
            status = format_args!("{:#x}", state.status),
            "Streamline frame generation: status changed (0 fine, 1 picture too small, 2 Reflex not seen, 4 HDR format, \
             8 constants not valid, 16 back buffer index not asked)"
        );
    }
}

/// The host's swap chain buffers are about to be made again: frame
/// generation is off until the next present that tags a frame (Streamline
/// asks so).
pub(crate) fn resizing() {
    // The next tagged frame starts anew.
    *SIZES.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if !ready() {
        return;
    }
    let Some(functions) = FUNCTIONS.get() else { return };
    let mut given = given();
    if given.on {
        let options = abi::DlssgOptions::new(abi::DLSSG_OFF);
        let viewport = abi::ViewportHandle::new(VIEWPORT);
        // SAFETY: filled options.
        unsafe { (functions.dlssg_set_options)(&viewport, &options) };
        given.on = false;
        given.count = 0;
        SHOWN.store(0, Relaxed);
    }
}

/// Frames the driver showed for the title's last presented one (its own and
/// the generated), 0 while Streamline's frame generation is off.
pub fn shown_each() -> u32 {
    SHOWN.load(Relaxed)
}

/// So many frames the window shows for one of the engine's, by what the driver said in about the last second; nothing while none are generated.
/// (For one caller, who comes several times a second.)
pub(crate) fn shown_for_one() -> Option<f32> {
    static SEEN: Mutex<VecDeque<(Instant, u64, u64)>> = Mutex::new(VecDeque::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if generating() == 0 {
        seen.clear();
        return None;
    }
    let now = (Instant::now(), PRESENTS_ON.load(Relaxed), SHOWN_ALL.load(Relaxed));
    seen.push_back(now);
    while seen.len() > 2 && now.0 - seen[1].0 >= Duration::from_secs(1) {
        seen.pop_front();
    }
    let (_, ours, all) = seen[0];
    let of = now.1.checked_sub(ours).filter(|&n| n > 0)?;
    Some(now.2.saturating_sub(all) as f32 / of as f32)
}

/// Frames generated to each of the title's as last given (0 off).
pub(crate) fn generating() -> u32 {
    let given = given();
    if given.on { given.count.min(MOST.load(Relaxed)) } else { 0 }
}

/// `Ok`: the file has a valid signature.
#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

fn verify_signature(path: &std::path::Path) -> Result<(), String> {
    #[repr(C)]
    struct FileInfo {
        size: u32,
        path: *const u16,
        file: *mut c_void,
        subject: *const Guid,
    }
    #[repr(C)]
    struct TrustData {
        size: u32,
        policy_callback_data: *mut c_void,
        sip_client_data: *mut c_void,
        ui_choice: u32,
        revocation_checks: u32,
        union_choice: u32,
        file: *mut FileInfo,
        state_action: u32,
        state_data: *mut c_void,
        url_reference: *const u16,
        provider_flags: u32,
        ui_context: u32,
        signature_settings: *mut c_void,
    }
    #[link(name = "wintrust")]
    unsafe extern "system" {
        fn WinVerifyTrust(window: *mut c_void, action: *const Guid, data: *mut TrustData) -> i32;
    }
    const GENERIC_VERIFY_V2: Guid = Guid(0x00aac56b, 0xcd44, 0x11d0, [0x8c, 0xc2, 0x00, 0xc0, 0x4f, 0xc2, 0x95, 0xee]);
    let name = wide(path);
    let mut file = FileInfo { size: size_of::<FileInfo>() as u32, path: name.as_ptr(), file: std::ptr::null_mut(), subject: std::ptr::null() };
    let mut data = TrustData {
        size: size_of::<TrustData>() as u32,
        policy_callback_data: std::ptr::null_mut(),
        sip_client_data: std::ptr::null_mut(),
        ui_choice: 2,        // WTD_UI_NONE
        revocation_checks: 0, // WTD_REVOKE_NONE
        union_choice: 1,     // WTD_CHOICE_FILE
        file: &mut file,
        state_action: 1, // WTD_STATEACTION_VERIFY
        state_data: std::ptr::null_mut(),
        url_reference: std::ptr::null(),
        provider_flags: 0x10, // WTD_REVOCATION_CHECK_NONE
        ui_context: 0,
        signature_settings: std::ptr::null_mut(),
    };
    // SAFETY: structures of the layouts `wintrust.h` gives, alive for the
    // calls; the state is closed again.
    let status = unsafe {
        let status = WinVerifyTrust(std::ptr::null_mut(), &GENERIC_VERIFY_V2, &mut data);
        data.state_action = 2; // WTD_STATEACTION_CLOSE
        WinVerifyTrust(std::ptr::null_mut(), &GENERIC_VERIFY_V2, &mut data);
        status
    };
    if status != 0 {
        return Err(format!("{} is not validly signed (WinVerifyTrust {:#010x})", path.display(), status as u32));
    }
    Ok(())
}

/// What the log says of it now and then; nothing: it is not in use.
pub(crate) fn line() -> Option<String> {
    FUNCTIONS.get()?;
    let (ours, all) = (PRESENTS_ON.load(Relaxed), SHOWN_ALL.load(Relaxed));
    Some(format!(
        "frame generation: {ours} of the engine's frames became {all} shown ({:.2} for one); the driver's status {:#x}; {} generated to each now",
        all as f64 / ours.max(1) as f64,
        STATUS.load(Relaxed),
        generating(),
    ))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflex_stays_on_while_frames_are_generated() {
        assert_eq!([(0, 0), (0, 2), (1, 2), (2, 0), (2, 3)].map(|(chosen, count)| mode_with(chosen, count)), [0, 1, 1, 2, 2]);
    }

    #[test]
    fn frames_with_unfit_numbers_are_not_tagged() {
        let copies = [(1920, 1080), (1920, 1080)];
        let sizes = [[1280, 720], [1280, 720]];
        assert!(fit([0.25, -0.25], [1.0, 1.0], [0.1, 1000.0], sizes, copies));
        // An endless far plane is a projection still.
        assert!(fit([0.0; 2], [1.0, 1.0], [f32::INFINITY, 0.1], sizes, copies));
        assert!(!fit([f32::NAN, 0.0], [1.0, 1.0], [0.1, 1000.0], sizes, copies));
        assert!(!fit([0.0; 2], [f32::INFINITY, 1.0], [0.1, 1000.0], sizes, copies));
        assert!(!fit([0.0; 2], [1.0, 1.0], [f32::NAN, 1000.0], sizes, copies));
        assert!(!fit([0.0; 2], [1.0, 1.0], [f32::INFINITY; 2], sizes, copies));
        assert!(!fit([0.0; 2], [1.0, 1.0], [0.1, 1000.0], [[1921, 720], [1280, 720]], copies));
        assert!(!fit([0.0; 2], [1.0, 1.0], [0.1, 1000.0], [[1280, 720], [1280, 1081]], copies));
        assert!(!fit([0.0; 2], [1.0, 1.0], [0.1, 1000.0], [[0, 720], [1280, 720]], copies));
    }

    #[test]
    fn planes_not_numbers_give_no_projection() {
        assert_eq!(projection(0.1, f32::NAN, 1.0, 1.5, true), IDENTITY);
        assert_eq!(projection(f32::NAN, 1000.0, 1.0, 1.5, true), IDENTITY);
        assert_ne!(projection(0.1, f32::INFINITY, 1.0, 1.5, true), IDENTITY);
    }

    #[test]
    fn effective_most_respects_refusal_and_bounds() {
        assert_eq!(effective_most(1, true), 1);
        assert_eq!(effective_most(5, true), 1);
        assert_eq!(effective_most(0, false), super::super::mfg::effective_max_generated(1).clamp(1, 5));
        assert_eq!(effective_most(99, false), super::super::mfg::effective_max_generated(5).clamp(1, 5));
        assert!(effective_most(1, false) >= 1 && effective_most(1, false) <= 5);
    }

    #[test]
    #[ignore = "requires live NVIDIA RTX 40 GPU + Streamline + nvngx_dlssg.dll without external winmm.dll"]
    fn live_ada_builtin_mfg_unlocks_streamline_3x_to_6x() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::D3D12CreateDevice;
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory2, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS,
            DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIFactory6,
        };

        assert!(
            std::env::var_os("LARP_PC_FG_HELPER").is_none(),
            "test must run purely built-in without external LARP_PC_FG_HELPER"
        );
        // SAFETY: single-threaded ignored silicon test process.
        unsafe {
            std::env::set_var("LARP_PC_STREAMLINE", "1");
            std::env::set_var("LARP_MFG_UNLOCKER", "1");
        }
        let factory: IDXGIFactory6 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }.expect("DXGI factory");
        let mut chosen: Option<(IDXGIAdapter1, LUID, String)> = None;
        for idx in 0..16 {
            let Ok(adapter) = (unsafe {
                factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(idx, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            }) else {
                break;
            };
            let Ok(desc) = (unsafe { adapter.GetDesc1() }) else { continue };
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) == 0 && desc.VendorId == 0x10DE {
                let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..len]);
                chosen = Some((adapter, desc.AdapterLuid, name));
                break;
            }
        }
        let (adapter, luid, name) = chosen.expect("NVIDIA adapter");
        eprintln!("[live_ada_mfg] adapter={name}");

        let mut device: Option<ID3D12Device> = None;
        unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device) }.expect("D3D12CreateDevice");
        let device = device.expect("device");

        init(luid);
        assert!(MISSING.get().is_none(), "Streamline init failed: {:?}", MISSING.get());
        let native_queue = device_made(&device);
        assert!(native_queue.is_some(), "device_made failed: {:?}", MISSING.get());
        assert!(!super::super::mfg::external_loaded(), "external unlocker must not be loaded");
        assert!(super::super::mfg::gate_patched(), "Gate #1 (ngx_mfg_gate) must be patched");
        assert!(super::super::mfg::cap_gate_patched(), "Gate #2 (cap_mfg_gate) must be patched");

        let functions = FUNCTIONS.get().expect("Streamline functions");
        let viewport = abi::ViewportHandle::new(VIEWPORT);
        let mut options = abi::DlssgOptions::new(abi::DLSSG_ON);
        options.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        options.num_back_buffers = 4;
        options.color_width = 1920;
        options.color_height = 1080;
        options.num_frames_to_generate = 1;

        let mut state = abi::DlssgState::default();
        let code = unsafe { (functions.dlssg_get_state)(&viewport, &mut state, &options) };
        eprintln!(
            "[live_ada_mfg] slDLSSGGetState code={code} ({}) num_frames_to_generate_max={}",
            abi::result_name(code),
            state.num_frames_to_generate_max
        );
        assert!(
            code == abi::RESULT_OK || code == abi::RESULT_WARN_OUT_OF_VRAM,
            "slDLSSGGetState failed: {code}"
        );
        assert!(
            state.num_frames_to_generate_max >= 3,
            "expected Streamline native max >= 3 (4x+), got {}",
            state.num_frames_to_generate_max
        );

        for gen_count in 1..=state.num_frames_to_generate_max {
            options.num_frames_to_generate = gen_count;
            let set_code = unsafe { (functions.dlssg_set_options)(&viewport, &options) };
            eprintln!(
                "[live_ada_mfg] slDLSSGSetOptions({}x / gen={gen_count}) -> code={set_code} ({})",
                gen_count + 1,
                abi::result_name(set_code)
            );
            assert!(
                set_code == abi::RESULT_OK || set_code == abi::RESULT_WARN_OUT_OF_VRAM,
                "slDLSSGSetOptions rejected {}x (gen={gen_count}): code={set_code} ({})",
                gen_count + 1,
                abi::result_name(set_code)
            );
        }
        // Cleanly switch off before process exit.
        options.mode = abi::DLSSG_OFF;
        let _ = unsafe { (functions.dlssg_set_options)(&viewport, &options) };
    }
}
