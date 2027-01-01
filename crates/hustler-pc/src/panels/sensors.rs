// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Universal non-Admin hardware telemetry sensors for the F9 Medium HUD.
//!
//! Runs strictly on the background panel thread (`pc-panels`) at a low cadence (`500 ms`) and
//! only while F9 Medium is visible (zero overhead when F9 is Off or Small):
//! 1. **NVIDIA NVML (`nvml.dll`)**: GPU Watt, TGP limit, GPU °C, Graphics Clock (MHz), GPU util %.
//! 2. **AMD ADL (`atiadlxx.dll`)**: RX 5000–9000 / APU PMLog + OverdriveN fallback (Watt, °C, MHz, %).
//! 3. **MSI Afterburner (`MAHMSharedMemory`) & HWiNFO (`HWiNFO_SENS_SM2`)**: user-mode RAM reads
//!    for CPU °C on any rig and universal GPU fallback (Intel Arc, older drivers, OEM laptops).
//!
//! Every provider is dynamically loaded, bounds-checked, and fails fast without warnings or crashes.
use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Memory::{
    FILE_MAP_READ, GetProcessHeap, HEAP_ZERO_MEMORY, HeapAlloc, MapViewOfFile, OpenFileMappingW,
    UnmapViewOfFile,
};

/// Live hardware sensor snapshot. Missing sensors stay `None` (never faked as `0`).
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(super) struct Telemetry {
    pub(super) gpu_watt: Option<f32>,
    pub(super) gpu_tgp: Option<f32>,
    pub(super) gpu_temp: Option<f32>,
    pub(super) gpu_clock_mhz: Option<u32>,
    pub(super) gpu_util: Option<f32>,
    pub(super) cpu_temp: Option<f32>,
}

const POLL_EVERY: Duration = Duration::from_millis(500);
const SHM_RETRY_EVERY: Duration = Duration::from_secs(5);

const VENDOR_NVIDIA: u32 = 0x10DE;
const VENDOR_AMD: u32 = 0x1002;

/// Stateful background sensor poller owned by `Load`.
pub(super) struct SensorHub {
    vendor: u32,
    adapter_name: String,
    initialized: bool,
    last_poll: Option<Instant>,
    last_shm_miss: Option<Instant>,
    shm_seen: bool,
    cached: Telemetry,
    nvml: Option<Nvml>,
    adl: Option<Adl>,
}

impl Default for SensorHub {
    fn default() -> Self {
        Self {
            vendor: 0,
            adapter_name: String::new(),
            initialized: false,
            last_poll: None,
            last_shm_miss: None,
            shm_seen: false,
            cached: Telemetry::default(),
            nvml: None,
            adl: None,
        }
    }
}

impl SensorHub {
    pub(super) fn poll(&mut self, vendor: u32, adapter_name: &str, now: Instant) -> Telemetry {
        if !self.initialized {
            self.initialized = true;
            self.vendor = vendor;
            self.adapter_name = adapter_name.to_owned();
            if vendor == VENDOR_NVIDIA || vendor == 0 {
                self.nvml = Nvml::init(adapter_name);
            }
            if self.nvml.is_none() && (vendor == VENDOR_AMD || vendor == 0) {
                self.adl = Adl::init();
            }
        }
        if let Some(last) = self.last_poll {
            if now.saturating_duration_since(last) < POLL_EVERY {
                return self.cached;
            }
        }
        self.last_poll = Some(now);

        let mut t = Telemetry::default();
        if let Some(nv) = &self.nvml {
            nv.sample(&mut t);
        } else if let Some(adl) = &self.adl {
            adl.sample(&mut t);
        }

        // Poll user-mode shared memory (Afterburner / HWiNFO) for CPU temp and universal GPU fallback.
        let try_shm = self.shm_seen
            || self
                .last_shm_miss
                .is_none_or(|last| now.saturating_duration_since(last) >= SHM_RETRY_EVERY);
        if try_shm {
            let mut got_any = read_mahm(&mut t);
            if t.cpu_temp.is_none() || t.gpu_temp.is_none() || t.gpu_watt.is_none() {
                got_any |= read_hwinfo(&mut t);
            }
            if got_any {
                self.shm_seen = true;
                self.last_shm_miss = None;
            } else {
                self.shm_seen = false;
                self.last_shm_miss = Some(now);
            }
        }

        self.cached = t;
        t
    }
}

// ================================================================================================
// 1. NVIDIA NVML (dynamic nvml.dll, zero link dependency)
// ================================================================================================

type NvmlDevice = *mut c_void;
type NvmlReturn = c_int;
const NVML_SUCCESS: NvmlReturn = 0;
const NVML_TEMPERATURE_GPU: c_uint = 0;
const NVML_CLOCK_GRAPHICS: c_uint = 0;

#[repr(C)]
#[derive(Default)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

type FnNvmlInit = unsafe extern "C" fn() -> NvmlReturn;
type FnNvmlShutdown = unsafe extern "C" fn() -> NvmlReturn;
type FnNvmlGetCount = unsafe extern "C" fn(*mut c_uint) -> NvmlReturn;
type FnNvmlGetHandle = unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> NvmlReturn;
type FnNvmlGetName = unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn;
type FnNvmlGetPower = unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn;
type FnNvmlGetTemp = unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn;
type FnNvmlGetClock = unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn;
type FnNvmlGetUtil = unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn;

struct Nvml {
    lib: HMODULE,
    device: NvmlDevice,
    shutdown: Option<FnNvmlShutdown>,
    get_power: Option<FnNvmlGetPower>,
    get_enforced_limit: Option<FnNvmlGetPower>,
    get_mgmt_limit: Option<FnNvmlGetPower>,
    get_temp: Option<FnNvmlGetTemp>,
    get_clock: Option<FnNvmlGetClock>,
    get_util: Option<FnNvmlGetUtil>,
}

// SAFETY: `Nvml` is owned exclusively by the single `pc-panels` background thread.
unsafe impl Send for Nvml {}

impl Drop for Nvml {
    fn drop(&mut self) {
        // SAFETY: shutdown matches init; FreeLibrary matches LoadLibraryW.
        unsafe {
            if let Some(f) = self.shutdown {
                let _ = f();
            }
            if !self.lib.is_null() {
                FreeLibrary(self.lib);
            }
        }
    }
}

unsafe fn load_sym<T>(lib: HMODULE, name: &[u8]) -> Option<T> {
    // SAFETY: `name` is NUL-terminated ASCII and `T` is a matching C function pointer.
    let ptr = unsafe { GetProcAddress(lib, name.as_ptr()) }?;
    Some(unsafe { std::mem::transmute_copy(&ptr) })
}

fn load_dll(paths: &[&str]) -> Option<HMODULE> {
    for path in paths {
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        // SAFETY: valid NUL-terminated UTF-16 path.
        let lib = unsafe { LoadLibraryW(wide.as_ptr()) };
        if !lib.is_null() {
            return Some(lib);
        }
    }
    None
}

impl Nvml {
    fn init(adapter_name: &str) -> Option<Self> {
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into());
        let nvsmi = format!("{pf}\\NVIDIA Corporation\\NVSMI\\nvml.dll");
        let lib = load_dll(&["nvml.dll", &nvsmi])?;
        // SAFETY: dynamic symbol lookup on loaded `nvml.dll`.
        unsafe {
            let init: FnNvmlInit = load_sym(lib, b"nvmlInit_v2\0")
                .or_else(|| load_sym(lib, b"nvmlInit\0"))?;
            let shutdown: Option<FnNvmlShutdown> = load_sym(lib, b"nvmlShutdown\0");
            let get_count: FnNvmlGetCount = load_sym(lib, b"nvmlDeviceGetCount_v2\0")
                .or_else(|| load_sym(lib, b"nvmlDeviceGetCount\0"))?;
            let get_handle: FnNvmlGetHandle = load_sym(lib, b"nvmlDeviceGetHandleByIndex_v2\0")
                .or_else(|| load_sym(lib, b"nvmlDeviceGetHandleByIndex\0"))?;
            let get_name: Option<FnNvmlGetName> = load_sym(lib, b"nvmlDeviceGetName\0");

            if init() != NVML_SUCCESS {
                FreeLibrary(lib);
                return None;
            }
            let mut count: c_uint = 0;
            if get_count(&mut count) != NVML_SUCCESS || count == 0 {
                if let Some(f) = shutdown {
                    let _ = f();
                }
                FreeLibrary(lib);
                return None;
            }

            // Pick the NVML device matching the active DXGI adapter name (fallback: index 0).
            let want = adapter_name.to_ascii_lowercase();
            let mut chosen: NvmlDevice = std::ptr::null_mut();
            let mut fallback: NvmlDevice = std::ptr::null_mut();
            for i in 0..count.min(16) {
                let mut dev: NvmlDevice = std::ptr::null_mut();
                if get_handle(i, &mut dev) != NVML_SUCCESS || dev.is_null() {
                    continue;
                }
                if fallback.is_null() {
                    fallback = dev;
                }
                if !want.is_empty() {
                    if let Some(gn) = get_name {
                        let mut buf = [0u8; 128];
                        if gn(dev, buf.as_mut_ptr().cast(), buf.len() as c_uint) == NVML_SUCCESS {
                            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                            let got = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
                            if !got.is_empty() && (want.contains(&got) || got.contains(&want)) {
                                chosen = dev;
                                break;
                            }
                        }
                    }
                }
            }
            let device = if !chosen.is_null() { chosen } else { fallback };
            if device.is_null() {
                if let Some(f) = shutdown {
                    let _ = f();
                }
                FreeLibrary(lib);
                return None;
            }
            Some(Nvml {
                lib,
                device,
                shutdown,
                get_power: load_sym(lib, b"nvmlDeviceGetPowerUsage\0"),
                get_enforced_limit: load_sym(lib, b"nvmlDeviceGetEnforcedPowerLimit\0"),
                get_mgmt_limit: load_sym(lib, b"nvmlDeviceGetPowerManagementLimit\0"),
                get_temp: load_sym(lib, b"nvmlDeviceGetTemperature\0"),
                get_clock: load_sym(lib, b"nvmlDeviceGetClockInfo\0"),
                get_util: load_sym(lib, b"nvmlDeviceGetUtilizationRates\0"),
            })
        }
    }

    fn sample(&self, out: &mut Telemetry) {
        // SAFETY: `self.device` is valid for the lifetime of `self`.
        unsafe {
            if let Some(f) = self.get_power {
                let mut mw: c_uint = 0;
                if f(self.device, &mut mw) == NVML_SUCCESS {
                    let w = mw as f32 / 1000.0;
                    if w > 0.5 && w < 1500.0 {
                        out.gpu_watt = Some(w);
                    }
                }
            }
            let mut limit_mw: c_uint = 0;
            let got_limit = self
                .get_enforced_limit
                .is_some_and(|f| f(self.device, &mut limit_mw) == NVML_SUCCESS && limit_mw > 0)
                || self
                    .get_mgmt_limit
                    .is_some_and(|f| f(self.device, &mut limit_mw) == NVML_SUCCESS && limit_mw > 0);
            if got_limit {
                let w = limit_mw as f32 / 1000.0;
                if w >= 10.0 && w < 1500.0 {
                    out.gpu_tgp = Some(w);
                }
            }
            if let Some(f) = self.get_temp {
                let mut deg: c_uint = 0;
                if f(self.device, NVML_TEMPERATURE_GPU, &mut deg) == NVML_SUCCESS
                    && (1..=130).contains(&deg)
                {
                    out.gpu_temp = Some(deg as f32);
                }
            }
            if let Some(f) = self.get_clock {
                let mut mhz: c_uint = 0;
                if f(self.device, NVML_CLOCK_GRAPHICS, &mut mhz) == NVML_SUCCESS
                    && (50..=5000).contains(&mhz)
                {
                    out.gpu_clock_mhz = Some(mhz);
                }
            }
            if let Some(f) = self.get_util {
                let mut u = NvmlUtilization::default();
                if f(self.device, &mut u) == NVML_SUCCESS && u.gpu <= 100 {
                    out.gpu_util = Some(u.gpu as f32);
                }
            }
        }
    }
}

// ================================================================================================
// 2. AMD ADL2 (dynamic atiadlxx.dll, RX 400..9000 & Ryzen APU)
// ================================================================================================

type AdlContext = *mut c_void;
type AdlAlloc = unsafe extern "C" fn(c_int) -> *mut c_void;
type FnAdl2Create = unsafe extern "C" fn(AdlAlloc, c_int, *mut AdlContext) -> c_int;
type FnAdl2Destroy = unsafe extern "C" fn(AdlContext) -> c_int;
type FnAdl2NumAdapters = unsafe extern "C" fn(AdlContext, *mut c_int) -> c_int;
type FnAdl2AdapterInfo = unsafe extern "C" fn(AdlContext, *mut AdlAdapterInfo, c_int) -> c_int;
type FnAdl2PmLog = unsafe extern "C" fn(AdlContext, c_int, *mut AdlPmLogDataOutput) -> c_int;
type FnAdl2OdnTemp = unsafe extern "C" fn(AdlContext, c_int, c_int, *mut c_int) -> c_int;

const ADL_OK: c_int = 0;
const ADL_MAX_PATH: usize = 256;
const ADL_PMLOG_MAX_SENSORS: usize = 256;
const ADL_PMLOG_CLK_GFXCLK: usize = 1;
const ADL_PMLOG_TEMPERATURE_EDGE: usize = 4;
const ADL_PMLOG_TEMPERATURE_HOTSPOT: usize = 5;
const ADL_PMLOG_INFO_ACTIVITY_GFX: usize = 20;
const ADL_PMLOG_ASIC_POWER: usize = 24;
const ADL_PMLOG_BOARD_POWER: usize = 25;

#[repr(C)]
#[derive(Clone, Copy)]
struct AdlAdapterInfo {
    size: c_int,
    adapter_index: c_int,
    udid: [c_char; ADL_MAX_PATH],
    bus_number: c_int,
    device_number: c_int,
    function_number: c_int,
    vendor_id: c_int,
    adapter_name: [c_char; ADL_MAX_PATH],
    display_name: [c_char; ADL_MAX_PATH],
    present: c_int,
    exist: c_int,
    driver_path: [c_char; ADL_MAX_PATH],
    driver_path_ext: [c_char; ADL_MAX_PATH],
    pnp_string: [c_char; ADL_MAX_PATH],
    os_display_index: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AdlSingleSensorData {
    supported: c_int,
    value: c_int,
}

#[repr(C)]
struct AdlPmLogDataOutput {
    size: c_int,
    sensors: [AdlSingleSensorData; ADL_PMLOG_MAX_SENSORS],
}

unsafe extern "C" fn adl_alloc(size: c_int) -> *mut c_void {
    if size <= 0 {
        return std::ptr::null_mut();
    }
    // SAFETY: standard process heap allocation for ADL2 callback.
    unsafe { HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, size as usize) }
}

struct Adl {
    lib: HMODULE,
    ctx: AdlContext,
    adapter_index: c_int,
    destroy: Option<FnAdl2Destroy>,
    pmlog: Option<FnAdl2PmLog>,
    odn_temp: Option<FnAdl2OdnTemp>,
}

// SAFETY: `Adl` is owned exclusively by the single `pc-panels` background thread.
unsafe impl Send for Adl {}

impl Drop for Adl {
    fn drop(&mut self) {
        // SAFETY: destroy matches create; FreeLibrary matches LoadLibraryW.
        unsafe {
            if let Some(f) = self.destroy {
                if !self.ctx.is_null() {
                    let _ = f(self.ctx);
                }
            }
            if !self.lib.is_null() {
                FreeLibrary(self.lib);
            }
        }
    }
}

impl Adl {
    fn init() -> Option<Self> {
        let lib = load_dll(&["atiadlxx.dll"])?;
        // SAFETY: dynamic symbol lookup on loaded `atiadlxx.dll`.
        unsafe {
            let create: FnAdl2Create = load_sym(lib, b"ADL2_Main_Control_Create\0")?;
            let destroy: Option<FnAdl2Destroy> = load_sym(lib, b"ADL2_Main_Control_Destroy\0");
            let num_fn: FnAdl2NumAdapters = load_sym(lib, b"ADL2_Adapter_NumberOfAdapters_Get\0")?;
            let info_fn: FnAdl2AdapterInfo = load_sym(lib, b"ADL2_Adapter_AdapterInfo_Get\0")?;

            let mut ctx: AdlContext = std::ptr::null_mut();
            if create(adl_alloc, 1, &mut ctx) != ADL_OK || ctx.is_null() {
                FreeLibrary(lib);
                return None;
            }
            let mut count: c_int = 0;
            if num_fn(ctx, &mut count) != ADL_OK || count <= 0 || count > 64 {
                if let Some(f) = destroy {
                    let _ = f(ctx);
                }
                FreeLibrary(lib);
                return None;
            }
            let mut infos: Vec<AdlAdapterInfo> = vec![std::mem::zeroed(); count as usize];
            let buf_bytes = (infos.len() * size_of::<AdlAdapterInfo>()) as c_int;
            if info_fn(ctx, infos.as_mut_ptr(), buf_bytes) != ADL_OK {
                if let Some(f) = destroy {
                    let _ = f(ctx);
                }
                FreeLibrary(lib);
                return None;
            }
            let adapter_index = infos
                .iter()
                .find(|a| (a.vendor_id == 1002 || a.vendor_id == VENDOR_AMD as c_int) && a.present != 0)
                .or_else(|| {
                    infos
                        .iter()
                        .find(|a| a.vendor_id == 1002 || a.vendor_id == VENDOR_AMD as c_int)
                })
                .map(|a| a.adapter_index);

            let Some(adapter_index) = adapter_index else {
                if let Some(f) = destroy {
                    let _ = f(ctx);
                }
                FreeLibrary(lib);
                return None;
            };
            let pmlog: Option<FnAdl2PmLog> = load_sym(lib, b"ADL2_New_QueryPMLogData_Get\0");
            let odn_temp: Option<FnAdl2OdnTemp> = load_sym(lib, b"ADL2_OverdriveN_Temperature_Get\0");
            if pmlog.is_none() && odn_temp.is_none() {
                if let Some(f) = destroy {
                    let _ = f(ctx);
                }
                FreeLibrary(lib);
                return None;
            }
            Some(Adl { lib, ctx, adapter_index, destroy, pmlog, odn_temp })
        }
    }

    fn sample(&self, out: &mut Telemetry) {
        // SAFETY: `self.ctx` and `self.adapter_index` are valid for the lifetime of `self`.
        unsafe {
            if let Some(f) = self.pmlog {
                let mut data: AdlPmLogDataOutput = std::mem::zeroed();
                data.size = size_of::<AdlPmLogDataOutput>() as c_int;
                if f(self.ctx, self.adapter_index, &mut data) == ADL_OK {
                    let get = |id: usize| -> Option<i32> {
                        let s = data.sensors.get(id)?;
                        (s.supported != 0).then_some(s.value)
                    };
                    if let Some(w) = get(ADL_PMLOG_BOARD_POWER).or_else(|| get(ADL_PMLOG_ASIC_POWER))
                    {
                        if (1..=1500).contains(&w) {
                            out.gpu_watt = Some(w as f32);
                        }
                    }
                    if let Some(t) =
                        get(ADL_PMLOG_TEMPERATURE_EDGE).or_else(|| get(ADL_PMLOG_TEMPERATURE_HOTSPOT))
                    {
                        if (1..=130).contains(&t) {
                            out.gpu_temp = Some(t as f32);
                        }
                    }
                    if let Some(clk) = get(ADL_PMLOG_CLK_GFXCLK) {
                        if (50..=5000).contains(&clk) {
                            out.gpu_clock_mhz = Some(clk as u32);
                        }
                    }
                    if let Some(u) = get(ADL_PMLOG_INFO_ACTIVITY_GFX) {
                        if (0..=100).contains(&u) {
                            out.gpu_util = Some(u as f32);
                        }
                    }
                }
            }
            if out.gpu_temp.is_none() {
                if let Some(f) = self.odn_temp {
                    let mut milli_c: c_int = 0;
                    if f(self.ctx, self.adapter_index, 1 /* EDGE */, &mut milli_c) == ADL_OK {
                        let c = milli_c as f32 / 1000.0;
                        if (1.0..=130.0).contains(&c) {
                            out.gpu_temp = Some(c);
                        }
                    }
                }
            }
        }
    }
}

// ================================================================================================
// 3. Universal User-Mode Shared Memory (MSI Afterburner MAHM & HWiNFO SM2)
// ================================================================================================

fn with_mapped_shm<F>(name: &str, f: F) -> bool
where
    F: FnOnce(*const u8) -> bool,
{
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: read-only open of named Windows file mapping; unmapped and closed before return.
    unsafe {
        let handle = OpenFileMappingW(FILE_MAP_READ, 0, wide.as_ptr());
        if handle.is_null() {
            return false;
        }
        let view = MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0);
        let ok = if !view.Value.is_null() {
            let r = f(view.Value.cast());
            UnmapViewOfFile(view);
            r
        } else {
            false
        };
        CloseHandle(handle);
        ok
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MahmHeader {
    signature: u32,
    version: u32,
    header_size: u32,
    num_entries: u32,
    entry_size: u32,
    time: i32,
}

const MAHM_SIG: u32 = 0x4D41_484D; // 'MAHM'
const MAHM_STR_LEN: usize = 260;

fn cstr_slice(bytes: &[u8]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    CStr::from_bytes_with_nul(&bytes[..end])
        .ok()
        .and_then(|c| c.to_str().ok())
        .unwrap_or_else(|| std::str::from_utf8(&bytes[..end]).unwrap_or(""))
}

fn read_mahm(out: &mut Telemetry) -> bool {
    with_mapped_shm("MAHMSharedMemory", |base| {
        // SAFETY: header is at offset 0 of valid MAHM mapping; bounds checked before entry walk.
        unsafe {
            let hdr = base.cast::<MahmHeader>().read_unaligned();
            if hdr.signature != MAHM_SIG
                || hdr.header_size < size_of::<MahmHeader>() as u32
                || hdr.entry_size < (MAHM_STR_LEN * 5 + 24) as u32
                || hdr.num_entries == 0
                || hdr.num_entries > 512
            {
                return false;
            }
            let total = (hdr.header_size as usize)
                .saturating_add((hdr.num_entries as usize).saturating_mul(hdr.entry_size as usize));
            if total > 4 * 1024 * 1024 {
                return false;
            }
            let slice = std::slice::from_raw_parts(base, total);
            parse_mahm_bytes(slice, out)
        }
    })
}

fn parse_mahm_bytes(buf: &[u8], out: &mut Telemetry) -> bool {
    if buf.len() < size_of::<MahmHeader>() {
        return false;
    }
    // SAFETY: length verified above.
    let hdr = unsafe { buf.as_ptr().cast::<MahmHeader>().read_unaligned() };
    if hdr.signature != MAHM_SIG || hdr.num_entries == 0 || hdr.num_entries > 512 {
        return false;
    }
    let h_sz = hdr.header_size as usize;
    let e_sz = hdr.entry_size as usize;
    let min_e = MAHM_STR_LEN * 5 + 24;
    if h_sz < size_of::<MahmHeader>() || e_sz < min_e {
        return false;
    }
    let mut found = false;
    for i in 0..hdr.num_entries as usize {
        let off = h_sz.saturating_add(i.saturating_mul(e_sz));
        let Some(entry) = buf.get(off..off.saturating_add(min_e)) else {
            break;
        };
        let name = cstr_slice(&entry[..MAHM_STR_LEN]);
        let f_off = MAHM_STR_LEN * 5;
        let data = f32::from_le_bytes(entry[f_off..f_off + 4].try_into().unwrap_or([0; 4]));
        if !data.is_finite() || data >= 1.0e30 || data < 0.0 {
            continue;
        }
        let src_id = u32::from_le_bytes(entry[f_off + 20..f_off + 24].try_into().unwrap_or([0; 4]));
        if (src_id == 0x80 || name.eq_ignore_ascii_case("CPU temperature"))
            && out.cpu_temp.is_none()
            && (1.0..=125.0).contains(&data)
        {
            out.cpu_temp = Some(data);
            found = true;
        } else if (src_id == 0x00 || name.eq_ignore_ascii_case("GPU temperature"))
            && out.gpu_temp.is_none()
            && (1.0..=130.0).contains(&data)
        {
            out.gpu_temp = Some(data);
            found = true;
        } else if (src_id == 0x60 || name.eq_ignore_ascii_case("Power"))
            && out.gpu_watt.is_none()
            && (0.5..=1500.0).contains(&data)
        {
            out.gpu_watt = Some(data);
            found = true;
        } else if (src_id == 0x20 || name.eq_ignore_ascii_case("Core clock"))
            && out.gpu_clock_mhz.is_none()
            && (50.0..=5000.0).contains(&data)
        {
            out.gpu_clock_mhz = Some(data.round() as u32);
            found = true;
        } else if (src_id == 0x30 || name.eq_ignore_ascii_case("GPU usage"))
            && out.gpu_util.is_none()
            && (0.0..=100.0).contains(&data)
        {
            out.gpu_util = Some(data);
            found = true;
        }
    }
    found
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct HwinfoHeader {
    signature: u32,
    version: u32,
    revision: u32,
    poll_time: i64,
    offset_sensors: u32,
    size_sensor: u32,
    num_sensors: u32,
    offset_readings: u32,
    size_reading: u32,
    num_readings: u32,
}

const HWINFO_SIG: u32 = 0x5369_5748; // 'HWiS'
const HWINFO_READING_TEMP: u32 = 1;
const HWINFO_READING_CLOCK: u32 = 5;
const HWINFO_READING_USAGE: u32 = 6;
const HWINFO_READING_POWER: u32 = 4;
const HWINFO_MIN_READING_SIZE: usize = 4 + 4 + 4 + 128 + 128 + 16 + 8; // 292 bytes up to `Value: f64`

fn read_hwinfo(out: &mut Telemetry) -> bool {
    for name in ["Global\\HWiNFO_SENS_SM2", "Local\\HWiNFO_SENS_SM2"] {
        let ok = with_mapped_shm(name, |base| {
            // SAFETY: header at offset 0 of valid HWiNFO mapping; bounds checked before reading walk.
            unsafe {
                let hdr = base.cast::<HwinfoHeader>().read_unaligned();
                let sig = hdr.signature;
                let off_r = hdr.offset_readings as usize;
                let sz_r = hdr.size_reading as usize;
                let n_r = hdr.num_readings as usize;
                if sig != HWINFO_SIG
                    || sz_r < HWINFO_MIN_READING_SIZE
                    || n_r == 0
                    || n_r > 4096
                {
                    return false;
                }
                let total = off_r.saturating_add(n_r.saturating_mul(sz_r));
                if total > 8 * 1024 * 1024 {
                    return false;
                }
                let slice = std::slice::from_raw_parts(base, total);
                parse_hwinfo_bytes(slice, out)
            }
        });
        if ok {
            return true;
        }
    }
    false
}

fn parse_hwinfo_bytes(buf: &[u8], out: &mut Telemetry) -> bool {
    if buf.len() < size_of::<HwinfoHeader>() {
        return false;
    }
    // SAFETY: length verified above.
    let hdr = unsafe { buf.as_ptr().cast::<HwinfoHeader>().read_unaligned() };
    let sig = hdr.signature;
    let off_r = hdr.offset_readings as usize;
    let sz_r = hdr.size_reading as usize;
    let n_r = hdr.num_readings as usize;
    if sig != HWINFO_SIG || sz_r < HWINFO_MIN_READING_SIZE || n_r == 0 || n_r > 4096 {
        return false;
    }
    let mut found = false;
    for i in 0..n_r {
        let off = off_r.saturating_add(i.saturating_mul(sz_r));
        let Some(rec) = buf.get(off..off.saturating_add(HWINFO_MIN_READING_SIZE)) else {
            break;
        };
        let kind = u32::from_le_bytes(rec[0..4].try_into().unwrap_or([0; 4]));
        let label = cstr_slice(&rec[12..140]).to_ascii_lowercase();
        let val = f64::from_le_bytes(rec[284..292].try_into().unwrap_or([0; 8])) as f32;
        if !val.is_finite() || val < 0.0 {
            continue;
        }
        match kind {
            HWINFO_READING_TEMP => {
                if out.cpu_temp.is_none()
                    && (label.contains("cpu package")
                        || label.contains("tctl/tdie")
                        || label.contains("core max")
                        || label == "cpu")
                    && (1.0..=125.0).contains(&val)
                {
                    out.cpu_temp = Some(val);
                    found = true;
                } else if out.gpu_temp.is_none()
                    && (label == "gpu temperature" || label.starts_with("gpu temperature"))
                    && (1.0..=130.0).contains(&val)
                {
                    out.gpu_temp = Some(val);
                    found = true;
                }
            }
            HWINFO_READING_POWER => {
                if out.gpu_watt.is_none()
                    && (label == "gpu power" || label.starts_with("gpu power"))
                    && (0.5..=1500.0).contains(&val)
                {
                    out.gpu_watt = Some(val);
                    found = true;
                }
            }
            HWINFO_READING_CLOCK => {
                if out.gpu_clock_mhz.is_none()
                    && (label == "gpu clock" || label == "gpu core clock")
                    && (50.0..=5000.0).contains(&val)
                {
                    out.gpu_clock_mhz = Some(val.round() as u32);
                    found = true;
                }
            }
            HWINFO_READING_USAGE => {
                if out.gpu_util.is_none()
                    && (label == "gpu core load" || label == "gpu utilization")
                    && (0.0..=100.0).contains(&val)
                {
                    out.gpu_util = Some(val);
                    found = true;
                }
            }
            _ => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synthetic_mahm_and_rejects_corrupt_buffers() {
        let mut t = Telemetry::default();
        assert!(!parse_mahm_bytes(&[], &mut t));
        assert!(!parse_mahm_bytes(&[0u8; 64], &mut t));

        let entry_size = MAHM_STR_LEN * 5 + 24;
        let hdr_size = size_of::<MahmHeader>();
        let mut buf = vec![0u8; hdr_size + 2 * entry_size];
        let hdr = MahmHeader {
            signature: MAHM_SIG,
            version: 0x0002_0000,
            header_size: hdr_size as u32,
            num_entries: 2,
            entry_size: entry_size as u32,
            time: 123,
        };
        // SAFETY: POD copy into sized buffer.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (&raw const hdr).cast::<u8>(),
                buf.as_mut_ptr(),
                hdr_size,
            );
        }
        // Entry 0: CPU temperature = 74.5°C
        let e0 = &mut buf[hdr_size..hdr_size + entry_size];
        e0[..15].copy_from_slice(b"CPU temperature");
        let f_off = MAHM_STR_LEN * 5;
        e0[f_off..f_off + 4].copy_from_slice(&74.5f32.to_le_bytes());
        e0[f_off + 20..f_off + 24].copy_from_slice(&0x80u32.to_le_bytes());

        // Entry 1: GPU power = 72.4 W (plus sentinel should be ignored if out of range)
        let e1 = &mut buf[hdr_size + entry_size..hdr_size + 2 * entry_size];
        e1[..5].copy_from_slice(b"Power");
        e1[f_off..f_off + 4].copy_from_slice(&72.4f32.to_le_bytes());
        e1[f_off + 20..f_off + 24].copy_from_slice(&0x60u32.to_le_bytes());

        assert!(parse_mahm_bytes(&buf, &mut t));
        assert_eq!(t.cpu_temp, Some(74.5));
        assert_eq!(t.gpu_watt, Some(72.4));
    }

    #[test]
    fn parses_synthetic_hwinfo_sm2() {
        let hdr_size = size_of::<HwinfoHeader>();
        let rec_size = HWINFO_MIN_READING_SIZE + 24;
        let mut buf = vec![0u8; hdr_size + rec_size];
        let hdr = HwinfoHeader {
            signature: HWINFO_SIG,
            version: 1,
            revision: 1,
            poll_time: 0,
            offset_sensors: hdr_size as u32,
            size_sensor: 0,
            num_sensors: 0,
            offset_readings: hdr_size as u32,
            size_reading: rec_size as u32,
            num_readings: 1,
        };
        // SAFETY: POD copy into sized buffer.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (&raw const hdr).cast::<u8>(),
                buf.as_mut_ptr(),
                hdr_size,
            );
        }
        let rec = &mut buf[hdr_size..hdr_size + rec_size];
        rec[0..4].copy_from_slice(&HWINFO_READING_TEMP.to_le_bytes());
        rec[12..23].copy_from_slice(b"CPU Package");
        rec[284..292].copy_from_slice(&68.0f64.to_le_bytes());

        let mut t = Telemetry::default();
        assert!(parse_hwinfo_bytes(&buf, &mut t));
        assert_eq!(t.cpu_temp, Some(68.0));
    }

    #[test]
    fn host_sensor_hub_polls_safely_without_panicking() {
        let mut hub = SensorHub::default();
        let t = hub.poll(VENDOR_NVIDIA, "NVIDIA GeForce RTX 4050 Laptop GPU", Instant::now());
        if let Some(w) = t.gpu_watt {
            assert!((0.5..=1500.0).contains(&w), "unexpected watt: {w}");
        }
        if let Some(deg) = t.gpu_temp {
            assert!((1.0..=130.0).contains(&deg), "unexpected gpu_temp: {deg}");
        }
    }
}
