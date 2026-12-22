// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! NVIDIA NVAPI shared loader, CPU-Visible VRAM (CVV) heaps, and DXR NVAPI op98
//! native triangle-vertex fetch (`ALLOW_DATA_ACCESS_EX` + 0-ULP boot self-test).

use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{CloseHandle, E_FAIL, E_INVALIDARG, HANDLE};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::{GUID, Interface, PCSTR, w};

pub(crate) use larp_shader::emit::sites::{
    NVAPI_REGISTER as NVAPI_EXTN_REGISTER, NVAPI_SPACE as NVAPI_EXTN_SPACE,
};
pub(crate) const NVAPI_BUILD_FLAG_ALLOW_DATA_ACCESS_EX: u32 = 0x200;

/// Function IDs from NVIDIA's `nvapi_interface.h`.
const ID_INITIALIZE: u32 = 0x0150_E828;
const ID_QUERY_CPU_VISIBLE_VIDMEM: u32 = 0x2632_2BC3;
const ID_CREATE_HEAP2: u32 = 0x924B_E9D6;

/// `NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM` from `nvapi.h`.
const NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM: u32 = 1;

/// Stock non-ReBAR RTX 20/30 cards report 200-256 MiB of CVV; only treat CVV as a
/// Resizable-BAR-class mapped VRAM pool when the aperture exceeds 256 MiB.
pub(crate) const MIN_EXPANDED_BAR_BYTES: u64 = 256 << 20;

/// Whether CVV was requested via `settings.ini` / F10 (`nvapi_cvv = on`) at boot.
static ASKED: AtomicBool = AtomicBool::new(false);

/// Live status line for the F10 settings menu.
static STATUS: Mutex<Option<String>> = Mutex::new(None);

/// Sets whether NVAPI CVV is requested for this run (called by `larp-hle::settings::load`
/// before D3D12 device initialization). Off by default.
pub fn ask(on: bool) {
    ASKED.store(on, Ordering::Relaxed);
}

/// Records the probed mapped-card-memory backend status for the F10 menu.
pub(crate) fn note_status(text: impl Into<String>) {
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = Some(text.into());
}

/// Current CVV status line shown in the F10 menu.
pub fn status() -> String {
    if let Some(s) = STATUS.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return s.clone();
    }
    if cvv_asked() {
        "enabled (awaiting GPU probe)".to_owned()
    } else {
        "off (default)".to_owned()
    }
}

/// `NV_HEAP_PARAMS_V1` from `nvapi.h`.
#[repr(C)]
struct NvHeapParams {
    version: u32,
    nv_heap_flags: u32,
}

/// `MAKE_NVAPI_VERSION(NV_HEAP_PARAMS_V1, 1)`.
const NV_HEAP_PARAMS_VER1: u32 = (size_of::<NvHeapParams>() as u32) | (1 << 16);

const _: () = assert!(size_of::<NvHeapParams>() == 8);
const _: () = assert!(NV_HEAP_PARAMS_VER1 == 0x0001_0008);

type QueryInterfaceFn = unsafe extern "C" fn(u32) -> *mut c_void;
type InitializeFn = unsafe extern "C" fn() -> i32;
type QueryCvvFn = unsafe extern "C" fn(*mut c_void, *mut u64, *mut u64) -> i32;
type CreateHeap2Fn = unsafe extern "C" fn(
    *mut c_void,
    *const D3D12_HEAP_DESC,
    *const NvHeapParams,
    *const GUID,
    *mut *mut c_void,
) -> i32;

struct Core {
    query_interface: QueryInterfaceFn,
}

struct NvApi {
    query_cvv: QueryCvvFn,
    create_heap2: CreateHeap2Fn,
}

fn parse_env_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn cvv_asked() -> bool {
    if let Ok(v) = std::env::var("LARP_CVV")
        && let Some(parsed) = parse_env_bool(&v)
    {
        return parsed;
    }
    ASKED.load(Ordering::Relaxed)
}

fn core() -> Result<&'static Core, &'static str> {
    static CORE: OnceLock<Result<Core, String>> = OnceLock::new();
    CORE.get_or_init(|| unsafe {
        let Ok(dll) = LoadLibraryExW(w!("nvapi64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
            return Err("no nvapi64.dll".to_owned());
        };
        let Some(qi_raw) = GetProcAddress(dll, PCSTR::from_raw(c"nvapi_QueryInterface".as_ptr().cast()))
        else {
            return Err("nvapi64.dll missing nvapi_QueryInterface".to_owned());
        };
        let query_interface =
            std::mem::transmute::<unsafe extern "system" fn() -> isize, QueryInterfaceFn>(qi_raw);
        let init_raw = query_interface(ID_INITIALIZE);
        if init_raw.is_null() {
            return Err("NVAPI missing NvAPI_Initialize".to_owned());
        }
        let init = std::mem::transmute::<*mut c_void, InitializeFn>(init_raw);
        let status = init();
        if status != 0 {
            return Err(format!("NvAPI_Initialize failed: {status}"));
        }
        Ok(Core { query_interface })
    })
    .as_ref()
    .map_err(String::as_str)
}

pub fn query_interface(id: u32) -> Option<*const c_void> {
    let core = core().ok()?;
    let ptr = unsafe { (core.query_interface)(id) };
    (!ptr.is_null()).then_some(ptr.cast_const())
}

fn api() -> Option<&'static NvApi> {
    static API: OnceLock<Option<NvApi>> = OnceLock::new();
    API.get_or_init(|| {
        let query_raw = query_interface(ID_QUERY_CPU_VISIBLE_VIDMEM)?;
        let heap2_raw = query_interface(ID_CREATE_HEAP2)?;
        unsafe {
            Some(NvApi {
                query_cvv: std::mem::transmute::<*const c_void, QueryCvvFn>(query_raw),
                create_heap2: std::mem::transmute::<*const c_void, CreateHeap2Fn>(heap2_raw),
            })
        }
    })
    .as_ref()
}

/// Align a requested byte size up to D3D12's 64 KiB placement alignment (at least one alignment unit).
fn heap_size_bytes(size: u64) -> Option<u64> {
    let align = u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT);
    size.max(1).checked_next_multiple_of(align)
}

/// Whether a reported CVV total represents an expanded BAR1 aperture (> 256 MiB).
pub(crate) fn has_expanded_bar(total: u64) -> bool {
    total > MIN_EXPANDED_BAR_BYTES
}

/// Total bytes of NVAPI CPU-visible video memory reported for `device`, cached once per process.
/// Opt-in via F10 (`nvapi_cvv = on`) or `LARP_CVV=1`.
pub(crate) fn cpu_visible_vidmem(device: &ID3D12Device) -> Option<u64> {
    static TOTAL: OnceLock<Option<u64>> = OnceLock::new();
    *TOTAL.get_or_init(|| {
        if !cvv_asked() {
            return None;
        }
        let api = api()?;
        let mut total = 0u64;
        let mut free = 0u64;
        let status = unsafe { (api.query_cvv)(device.as_raw(), &raw mut total, &raw mut free) };
        if status != 0 || total == 0 {
            tracing::warn!(status, total, "NvAPI_D3D12_QueryCpuVisibleVidmem unavailable");
            return None;
        }
        tracing::info!(
            total_mib = total >> 20,
            free_mib = free >> 20,
            "NVAPI CPU-visible vidmem"
        );
        Some(total)
    })
}

/// Create a CPU-visible VRAM heap via `NvAPI_D3D12_CreateHeap2`.
pub(crate) fn create_cpu_visible_heap(
    device: &ID3D12Device,
    size: u64,
) -> windows::core::Result<ID3D12Heap> {
    let api = api().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    let bytes = heap_size_bytes(size).ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: bytes,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        },
        Alignment: u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT),
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let params = NvHeapParams {
        version: NV_HEAP_PARAMS_VER1,
        nv_heap_flags: NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM,
    };
    let iid = ID3D12Heap::IID;
    let mut raw: *mut c_void = null_mut();
    let status = unsafe {
        (api.create_heap2)(
            device.as_raw(),
            &raw const desc,
            &raw const params,
            &raw const iid,
            &raw mut raw,
        )
    };
    if status != 0 || raw.is_null() {
        tracing::warn!(status, bytes, "NvAPI_D3D12_CreateHeap2 failed");
        return Err(windows::core::Error::from(E_FAIL));
    }
    Ok(unsafe { ID3D12Heap::from_raw(raw) })
}

// =========================================================================
// NVAPI DXR op98 Native Triangle-Vertex Fetch (`ALLOW_DATA_ACCESS_EX`)
// =========================================================================

#[repr(C)]
#[derive(Clone, Copy)]
union NvGeometryDescExData {
    triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC,
    aabbs: D3D12_RAYTRACING_GEOMETRY_AABBS_DESC,
    raw: [u8; 240],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvGeometryDescEx {
    geom_type: u32,
    flags: u32,
    data: NvGeometryDescExData,
}

const _: () = assert!(size_of::<NvGeometryDescEx>() == 248);

#[repr(C)]
#[derive(Clone, Copy)]
struct NvBuildRtasInputsEx {
    ty: i32,
    flags: u32,
    num_descs: u32,
    descs_layout: i32,
    geometry_desc_stride_in_bytes: u32,
    descs_or_instances: u64,
}

#[repr(C)]
struct NvGetPrebuildExParams {
    version: u32,
    p_desc: *const NvBuildRtasInputsEx,
    p_info: *mut D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
}

const NV_GET_PREBUILD_EX_VER1: u32 = (size_of::<NvGetPrebuildExParams>() as u32) | (1 << 16);
const _: () = assert!(size_of::<NvBuildRtasInputsEx>() == 32);
const _: () = assert!(size_of::<NvGetPrebuildExParams>() == 24);
const _: () = assert!(NV_GET_PREBUILD_EX_VER1 == 0x0001_0018);

#[repr(C)]
#[derive(Clone, Copy)]
struct NvBuildRtasDescEx {
    dest: u64,
    inputs: NvBuildRtasInputsEx,
    source: u64,
    scratch: u64,
}

const _: () = assert!(size_of::<NvBuildRtasDescEx>() == 56);

#[repr(C)]
struct NvBuildRtasExParams {
    version: u32,
    p_desc: *const NvBuildRtasDescEx,
    num_postbuild_info_descs: u32,
    p_postbuild_info_descs: *const D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC,
}

const NV_BUILD_RTAS_EX_VER1: u32 = (size_of::<NvBuildRtasExParams>() as u32) | (1 << 16);
const _: () = assert!(size_of::<NvBuildRtasExParams>() == 32);
const _: () = assert!(NV_BUILD_RTAS_EX_VER1 == 0x0001_0020);

#[repr(C)]
#[derive(Clone, Copy)]
struct RtInstanceDesc {
    transform: [[f32; 4]; 3],
    id_and_mask: u32,
    contrib_and_flags: u32,
    accel: u64,
}

type IsOpSupportedFn = unsafe extern "C" fn(*mut c_void, u32, *mut u8) -> i32;
type SetSlotSpaceFn = unsafe extern "C" fn(*mut c_void, u32, u32) -> i32;
type GetPrebuildExFn = unsafe extern "C" fn(*mut c_void, *mut NvGetPrebuildExParams) -> i32;
type BuildRtasExFn = unsafe extern "C" fn(*mut c_void, *const NvBuildRtasExParams) -> i32;

struct RtApi {
    local: SetSlotSpaceFn,
    op_supported: Option<IsOpSupportedFn>,
    prebuild: GetPrebuildExFn,
    build: BuildRtasExFn,
}

fn rt_api() -> Option<&'static RtApi> {
    static RT: OnceLock<Option<RtApi>> = OnceLock::new();
    RT.get_or_init(|| unsafe {
        Some(RtApi {
            local: std::mem::transmute::<*const c_void, SetSlotSpaceFn>(query_interface(0x43d8_67c0)?),
            op_supported: query_interface(0x3dfa_cec8)
                .map(|p| std::mem::transmute::<*const c_void, IsOpSupportedFn>(p)),
            prebuild: std::mem::transmute::<*const c_void, GetPrebuildExFn>(query_interface(0x8d02_5b77)?),
            build: std::mem::transmute::<*const c_void, BuildRtasExFn>(query_interface(0xe24e_ad45)?),
        })
    })
    .as_ref()
}

pub(crate) struct ExtnSlotGuard<'a> {
    device: &'a ID3D12Device,
    local: SetSlotSpaceFn,
    _thread: PhantomData<std::rc::Rc<()>>,
}

impl Drop for ExtnSlotGuard<'_> {
    fn drop(&mut self) {
        unsafe { (self.local)(self.device.as_raw(), u32::MAX, 0) };
    }
}

pub(crate) fn enter_extn_slot_space(
    device: &ID3D12Device,
    reg: u32,
    space: u32,
) -> windows::core::Result<ExtnSlotGuard<'_>> {
    let local = rt_api().ok_or(E_FAIL)?.local;
    if unsafe { local(device.as_raw(), reg, space) } != 0 {
        return Err(E_FAIL.into());
    }
    Ok(ExtnSlotGuard {
        device,
        local,
        _thread: PhantomData,
    })
}

fn convert_geometry_desc(g: &D3D12_RAYTRACING_GEOMETRY_DESC) -> NvGeometryDescEx {
    let mut entry = NvGeometryDescEx {
        geom_type: g.Type.0 as u32,
        flags: g.Flags.0 as u32,
        data: NvGeometryDescExData { raw: [0; 240] },
    };
    if g.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
        entry.data.triangles = unsafe { g.Anonymous.Triangles };
    } else if g.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS {
        entry.data.aabbs = unsafe { g.Anonymous.AABBs };
    }
    entry
}

fn with_nv_geometries<R>(
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    f: impl FnOnce(&[NvGeometryDescEx]) -> R,
) -> R {
    if geometries.len() <= 4 {
        let mut stack = [NvGeometryDescEx {
            geom_type: 0,
            flags: 0,
            data: NvGeometryDescExData { raw: [0; 240] },
        }; 4];
        for (dst, src) in stack.iter_mut().zip(geometries) {
            *dst = convert_geometry_desc(src);
        }
        f(&stack[..geometries.len()])
    } else {
        let heap: Vec<NvGeometryDescEx> = geometries.iter().map(convert_geometry_desc).collect();
        f(&heap)
    }
}

pub(crate) fn prebuild_blas_ex(
    device: &ID3D12Device5,
    flags: u32,
    geometries: &[D3D12_RAYTRACING_GEOMETRY_DESC],
    info: &mut D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
) -> bool {
    if geometries.is_empty()
        || geometries
            .iter()
            .any(|g| g.Type != D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES)
    {
        return false;
    }
    let Some(prebuild_ex) = rt_api().map(|nv| nv.prebuild) else {
        return false;
    };
    with_nv_geometries(geometries, |nv_geoms| {
        let nv_inputs = NvBuildRtasInputsEx {
            ty: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL.0,
            flags: flags | NVAPI_BUILD_FLAG_ALLOW_DATA_ACCESS_EX,
            num_descs: nv_geoms.len() as u32,
            descs_layout: D3D12_ELEMENTS_LAYOUT_ARRAY.0,
            geometry_desc_stride_in_bytes: size_of::<NvGeometryDescEx>() as u32,
            descs_or_instances: if nv_geoms.is_empty() {
                0
            } else {
                nv_geoms.as_ptr() as u64
            },
        };
        let mut params = NvGetPrebuildExParams {
            version: NV_GET_PREBUILD_EX_VER1,
            p_desc: &raw const nv_inputs,
            p_info: info as *mut _,
        };
        unsafe { prebuild_ex(device.as_raw(), &raw mut params) == 0 }
    })
}

pub(crate) fn build_blas_ex(
    list: &ID3D12GraphicsCommandList4,
    desc: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    postbuild: Option<&D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC>,
) -> bool {
    let Some(build_ex) = rt_api().map(|nv| nv.build) else {
        return false;
    };
    if desc.Inputs.Type != D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL {
        return false;
    }
    let count = desc.Inputs.NumDescs as usize;
    let invoke = |nv_geoms: &[NvGeometryDescEx]| -> bool {
        if nv_geoms.is_empty()
            || nv_geoms
                .iter()
                .any(|g| g.geom_type != D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES.0 as u32)
        {
            return false;
        }
        let nv_inputs = NvBuildRtasInputsEx {
            ty: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL.0,
            flags: (desc.Inputs.Flags.0 as u32) | NVAPI_BUILD_FLAG_ALLOW_DATA_ACCESS_EX,
            num_descs: nv_geoms.len() as u32,
            descs_layout: D3D12_ELEMENTS_LAYOUT_ARRAY.0,
            geometry_desc_stride_in_bytes: size_of::<NvGeometryDescEx>() as u32,
            descs_or_instances: if nv_geoms.is_empty() {
                0
            } else {
                nv_geoms.as_ptr() as u64
            },
        };
        let desc_ex = NvBuildRtasDescEx {
            dest: desc.DestAccelerationStructureData,
            inputs: nv_inputs,
            source: desc.SourceAccelerationStructureData,
            scratch: desc.ScratchAccelerationStructureData,
        };
        let (num_post, p_post) = match postbuild {
            Some(p) => (1u32, p as *const _),
            None => (0u32, null()),
        };
        let params = NvBuildRtasExParams {
            version: NV_BUILD_RTAS_EX_VER1,
            p_desc: &raw const desc_ex,
            num_postbuild_info_descs: num_post,
            p_postbuild_info_descs: p_post,
        };
        unsafe { build_ex(list.as_raw(), &raw const params) == 0 }
    };
    if count == 0 {
        return invoke(&[]);
    }
    if desc.Inputs.DescsLayout == D3D12_ELEMENTS_LAYOUT_ARRAY {
        let ptr = unsafe { desc.Inputs.Anonymous.pGeometryDescs };
        if ptr.is_null() {
            return false;
        }
        let geoms = unsafe { std::slice::from_raw_parts(ptr, count) };
        with_nv_geometries(geoms, invoke)
    } else if desc.Inputs.DescsLayout == D3D12_ELEMENTS_LAYOUT_ARRAY_OF_POINTERS {
        let ptrs = unsafe { desc.Inputs.Anonymous.ppGeometryDescs };
        if ptrs.is_null() {
            return false;
        }
        let slice = unsafe { std::slice::from_raw_parts(ptrs, count) };
        let mut heap = Vec::with_capacity(count);
        for &p in slice {
            if p.is_null() {
                return false;
            }
            heap.push(convert_geometry_desc(unsafe { &*p }));
        }
        invoke(&heap)
    } else {
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NvapiTriReadback {
    pub(crate) hit: bool,
    pub(crate) primitive_index: u32,
    pub(crate) candidate_seen: bool,
    pub(crate) committed_vertices: [[f32; 3]; 3],
    pub(crate) candidate_vertices: [[f32; 3]; 3],
}

unsafe fn wait_fence(
    queue: &ID3D12CommandQueue,
    fence: &ID3D12Fence,
    event: HANDLE,
) -> Result<(), String> {
    unsafe {
        queue.Signal(fence, 1).map_err(|e| format!("Signal: {e}"))?;
        if fence.GetCompletedValue() >= 1 {
            return Ok(());
        }
        if fence.SetEventOnCompletion(1, event).is_ok() {
            WaitForSingleObject(event, INFINITE);
        } else {
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }
        }
        Ok(())
    }
}

struct EventGuard(HANDLE);

impl Drop for EventGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn decode_b64(src: &str) -> Vec<u8> {
    let val = |b: u8| -> u8 {
        match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 0,
        }
    };
    let bytes = src.as_bytes();
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    for chunk in bytes.chunks_exact(4) {
        let a = val(chunk[0]);
        let b = val(chunk[1]);
        let c = val(chunk[2]);
        let d = val(chunk[3]);
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            out.push((b << 4) | (c >> 2));
        }
        if chunk[3] != b'=' {
            out.push((c << 6) | d);
        }
    }
    out
}

const NVAPI_OP98_PROBE_DXIL_B64: &str = concat!(
    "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",
    "tMQ87MQsgYIAAAAAAAAAAA==",
);

fn probe_dxil() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| decode_b64(NVAPI_OP98_PROBE_DXIL_B64))
}

fn create_probe_buffer(
    device: &ID3D12Device,
    heap_type: D3D12_HEAP_TYPE,
    size: u64,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES {
        Type: heap_type,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: size.max(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
    };
    let mut res: Option<ID3D12Resource> = None;
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut res)
    }
    .map_err(|e| format!("CreateCommittedResource: {e}"))?;
    res.ok_or_else(|| "CreateCommittedResource returned null".to_owned())
}

fn create_probe_pso(
    device: &ID3D12Device,
    fixture: Option<&[u8]>,
    pool: bool,
) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
    let (reg, tlas, space) = if fixture.is_some() {
        (
            NVAPI_EXTN_REGISTER,
            u32::from(larp_shader::emit::sites::SLOT_RTAS),
            larp_shader::emit::ROOT_CBV_SPACE,
        )
    } else {
        (0, 0, 0)
    };
    let range = [D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 1,
        BaseShaderRegister: reg,
        RegisterSpace: NVAPI_EXTN_SPACE,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let mut params = [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: tlas,
                    RegisterSpace: space,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 1,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 0,
                    RegisterSpace: space,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 1,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    if pool {
        for (index, slot) in [
            (1, larp_shader::emit::sites::SLOT_INSTANCES),
            (3, larp_shader::emit::sites::SLOT_POOL),
        ] {
            params[index] = D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                        ShaderRegister: u32::from(slot),
                        RegisterSpace: space,
                        Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            };
        }
    }
    let ver = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    let mut blob: Option<ID3DBlob> = None;
    unsafe { D3D12SerializeVersionedRootSignature(&ver, &mut blob, None) }
        .map_err(|e| format!("D3D12SerializeVersionedRootSignature: {e}"))?;
    let blob = blob.ok_or_else(|| "serialized root signature blob missing".to_owned())?;
    let rs_bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    let root: ID3D12RootSignature =
        unsafe { device.CreateRootSignature(0, rs_bytes) }.map_err(|e| format!("CreateRootSignature: {e}"))?;

    let dxil = fixture.unwrap_or_else(|| probe_dxil());
    let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: unsafe { std::mem::transmute_copy(&root) },
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: dxil.as_ptr().cast(),
            BytecodeLength: dxil.len(),
        },
        ..Default::default()
    };
    let _guard = (!pool)
        .then(|| enter_extn_slot_space(device, reg, NVAPI_EXTN_SPACE))
        .transpose()
        .map_err(|e| format!("enter_extn_slot_space: {e}"))?;
    let pso: ID3D12PipelineState = unsafe { device.CreateComputePipelineState(&pso_desc) }
        .map_err(|e| format!("CreateComputePipelineState: {e}"))?;
    Ok((root, pso))
}

pub(crate) fn run_op98_probe_on_tlas(
    device: &ID3D12Device,
    tlas_va: u64,
    ray_origin: [f32; 3],
    ray_dir: [f32; 3],
    fixture: Option<&[u8]>,
    pool_views: Option<[u64; 2]>,
) -> Result<NvapiTriReadback, String> {
    let (root, pso) = create_probe_pso(device, fixture, pool_views.is_some())?;
    unsafe {
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                ..Default::default()
            })
            .map_err(|e| format!("CreateCommandQueue: {e}"))?;
        let alloc: ID3D12CommandAllocator = device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)
            .map_err(|e| format!("CreateCommandAllocator: {e}"))?;
        let list: ID3D12GraphicsCommandList4 = device
            .CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_COMPUTE,
                &alloc,
                None::<&ID3D12PipelineState>,
            )
            .map_err(|e| format!("CreateCommandList: {e}"))?;
        let fence: ID3D12Fence =
            device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| format!("CreateFence: {e}"))?;
        let event = EventGuard(
            CreateEventW(None, false, false, None).map_err(|e| format!("CreateEventW: {e}"))?,
        );

        let heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .map_err(|e| format!("CreateDescriptorHeap: {e}"))?;
        device.CreateUnorderedAccessView(
            None::<&ID3D12Resource>,
            None::<&ID3D12Resource>,
            Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: 1,
                        StructureByteStride: 256,
                        CounterOffsetInBytes: 0,
                        Flags: D3D12_BUFFER_UAV_FLAG_NONE,
                    },
                },
            }),
            heap.GetCPUDescriptorHandleForHeapStart(),
        );

        let ray_up = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            256,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        let out_uav = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            256,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;
        let out_rb = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_READBACK,
            256,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;

        let ray_data: [f32; 8] = [
            ray_origin[0],
            ray_origin[1],
            ray_origin[2],
            0.001,
            ray_dir[0],
            ray_dir[1],
            ray_dir[2],
            100.0,
        ];
        let mut p = null_mut();
        ray_up
            .Map(0, None, Some(&mut p))
            .map_err(|e| format!("Map ray_up: {e}"))?;
        std::ptr::copy_nonoverlapping(ray_data.as_ptr(), p.cast::<f32>(), 8);
        ray_up.Unmap(0, None);

        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootSignature(&root);
        list.SetPipelineState(&pso);
        list.SetComputeRootShaderResourceView(0, tlas_va);
        if let Some([instances, pool]) = pool_views {
            list.SetComputeRootUnorderedAccessView(1, instances);
            list.SetComputeRootUnorderedAccessView(3, pool);
        } else {
            list.SetComputeRootShaderResourceView(1, ray_up.GetGPUVirtualAddress());
            let count = 1u32;
            list.SetComputeRoot32BitConstants(3, 1, (&raw const count).cast(), 0);
        }
        list.SetComputeRootUnorderedAccessView(2, out_uav.GetGPUVirtualAddress());
        list.SetComputeRootDescriptorTable(4, heap.GetGPUDescriptorHandleForHeapStart());
        list.Dispatch(1, 1, 1);

        let barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::transmute_copy(&out_uav),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_SOURCE,
                }),
            },
        };
        list.ResourceBarrier(&[barrier]);
        list.CopyBufferRegion(&out_rb, 0, &out_uav, 0, 80);
        list.Close().map_err(|e| format!("Close: {e}"))?;

        let cmd: ID3D12CommandList = list.cast().map_err(|e| format!("cast CommandList: {e}"))?;
        queue.ExecuteCommandLists(&[Some(cmd)]);
        wait_fence(&queue, &fence, event.0)?;

        let mut rp = null_mut();
        out_rb
            .Map(0, Some(&D3D12_RANGE { Begin: 0, End: 80 }), Some(&mut rp))
            .map_err(|e| format!("Map out_rb: {e}"))?;
        let words = std::slice::from_raw_parts(rp.cast::<u32>(), 20);
        let st = words[0];
        let mut comm = [[0.0_f32; 3]; 3];
        let mut cand = [[0.0_f32; 3]; 3];
        for v in 0..3 {
            for c in 0..3 {
                comm[v][c] = f32::from_bits(words[1 + v * 3 + c]);
                cand[v][c] = f32::from_bits(words[10 + v * 3 + c]);
            }
        }
        out_rb.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));

        Ok(NvapiTriReadback {
            hit: (st & 0x8000_0000) != 0,
            primitive_index: st & 0xFFFF,
            candidate_seen: ((st >> 16) & 1) != 0,
            committed_vertices: comm,
            candidate_vertices: cand,
        })
    }
}

pub(crate) fn boot_self_test_rt_positions(device: &ID3D12Device) -> bool {
    let Some(nv) = rt_api() else {
        return false;
    };
    if let Some(is_op) = nv.op_supported {
        let mut op86_ok = 0u8;
        let status = unsafe { is_op(device.as_raw(), 86, &raw mut op86_ok) };
        if status != 0 || op86_ok == 0 {
            tracing::info!(
                status,
                op86_ok,
                "host device: NVAPI shader extension op86 unavailable"
            );
            return false;
        }
    }
    let mut rt_opts = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    let has_rt11 = unsafe {
        device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS5,
                (&raw mut rt_opts).cast(),
                size_of_val(&rt_opts) as u32,
            )
            .is_ok()
    } && rt_opts.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0;
    if !has_rt11 {
        return false;
    }
    let Ok(device5) = device.cast::<ID3D12Device5>() else {
        return false;
    };

    let tri: [[f32; 3]; 3] = [
        [2.1234567_f32, 0.11111111_f32, 1.4142135_f32],
        [2.9876542_f32, 0.22222222_f32, 1.7320508_f32],
        [2.5555556_f32, 0.9191919_f32, 1.618034_f32],
    ];

    let ok = (|| -> Result<bool, String> {
        let vb = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            256,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        let inst_up = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            256,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        let blas = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            65536,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        )?;
        let tlas = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            65536,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
        )?;
        let scratch = create_probe_buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            131072,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )?;

        unsafe {
            let mut p = null_mut();
            vb.Map(0, None, Some(&mut p))
                .map_err(|e| format!("Map vb: {e}"))?;
            std::ptr::copy_nonoverlapping(tri.as_ptr().cast::<f32>(), p.cast::<f32>(), 9);
            vb.Unmap(0, None);

            let inst = RtInstanceDesc {
                transform: [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0],
                ],
                id_and_mask: 0xFF << 24,
                contrib_and_flags: 0,
                accel: blas.GetGPUVirtualAddress(),
            };
            let mut ip = null_mut();
            inst_up
                .Map(0, None, Some(&mut ip))
                .map_err(|e| format!("Map inst_up: {e}"))?;
            std::ptr::write(ip.cast::<RtInstanceDesc>(), inst);
            inst_up.Unmap(0, None);

            let geom = D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
                Flags: D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
                    Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                        Transform3x4: 0,
                        IndexFormat: DXGI_FORMAT_UNKNOWN,
                        VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                        IndexCount: 0,
                        VertexCount: 3,
                        IndexBuffer: 0,
                        VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                            StartAddress: vb.GetGPUVirtualAddress(),
                            StrideInBytes: 12,
                        },
                    },
                },
            };
            let build_flags =
                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0 as u32;
            let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            if !prebuild_blas_ex(&device5, build_flags, std::slice::from_ref(&geom), &mut info)
                || info.ResultDataMaxSizeInBytes > 65536
                || info.ScratchDataSizeInBytes > 65536
            {
                return Ok(false);
            }

            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                    ..Default::default()
                })
                .map_err(|e| format!("CreateCommandQueue: {e}"))?;
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)
                .map_err(|e| format!("CreateCommandAllocator: {e}"))?;
            let list: ID3D12GraphicsCommandList4 = device
                .CreateCommandList(
                    0,
                    D3D12_COMMAND_LIST_TYPE_COMPUTE,
                    &alloc,
                    None::<&ID3D12PipelineState>,
                )
                .map_err(|e| format!("CreateCommandList: {e}"))?;
            let fence: ID3D12Fence = device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .map_err(|e| format!("CreateFence: {e}"))?;
            let event = EventGuard(
                CreateEventW(None, false, false, None).map_err(|e| format!("CreateEventW: {e}"))?,
            );

            let blas_desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: blas.GetGPUVirtualAddress(),
                Inputs: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                    Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
                    Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
                    NumDescs: 1,
                    DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                    Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                        pGeometryDescs: &raw const geom,
                    },
                },
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
            };
            let tlas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
                Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
                Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
                NumDescs: 1,
                DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
                Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                    InstanceDescs: inst_up.GetGPUVirtualAddress(),
                },
            };
            let mut tlas_info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            device5.GetRaytracingAccelerationStructurePrebuildInfo(&tlas_inputs, &mut tlas_info);
            if tlas_info.ResultDataMaxSizeInBytes > 65536 || tlas_info.ScratchDataSizeInBytes > 65536
            {
                return Ok(false);
            }

            if !build_blas_ex(&list, &blas_desc, None) {
                return Ok(false);
            }

            let uav_bar = D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: std::mem::transmute_copy(&blas),
                    }),
                },
            };
            list.ResourceBarrier(&[uav_bar]);

            let tdesc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: tlas.GetGPUVirtualAddress(),
                Inputs: tlas_inputs,
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress() + 65536,
            };
            list.BuildRaytracingAccelerationStructure(&tdesc, None);
            list.Close().map_err(|e| format!("Close: {e}"))?;

            let cmd: ID3D12CommandList =
                list.cast().map_err(|e| format!("cast CommandList: {e}"))?;
            queue.ExecuteCommandLists(&[Some(cmd)]);
            wait_fence(&queue, &fence, event.0)?;

            let rb = run_op98_probe_on_tlas(
                device,
                tlas.GetGPUVirtualAddress(),
                [2.55, 0.35, 0.0],
                [0.0, 0.0, 1.0],
                None,
                None,
            )?;
            if !rb.hit || rb.primitive_index != 0 || !rb.candidate_seen {
                return Ok(false);
            }
            for v in 0..3 {
                for c in 0..3 {
                    let exp = tri[v][c].to_bits();
                    if rb.committed_vertices[v][c].to_bits() != exp
                        || rb.candidate_vertices[v][c].to_bits() != exp
                    {
                        return Ok(false);
                    }
                }
            }
            if device.GetDeviceRemovedReason().is_err() {
                return Ok(false);
            }
            Ok(true)
        }
    })()
    .unwrap_or_else(|e| {
        tracing::warn!(error = %e, "host device: NVAPI op98 RT self-test failed");
        false
    });

    tracing::info!(
        self_test_0ulp = ok,
        "host device: NVAPI op98 RT triangle-vertex fetch boot probe"
    );
    ok
}

pub(crate) fn native_rt_requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if let Ok(v) = std::env::var("LARP_RT_NVAPI_NATIVE")
            && let Some(parsed) = parse_env_bool(&v)
        {
            return parsed;
        }
        !crate::host::on_wine()
    })
}

pub(crate) fn elide_copies_requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if let Ok(v) = std::env::var("LARP_RT_NVAPI_ELIDE_COPIES")
            && let Some(parsed) = parse_env_bool(&v)
        {
            return parsed;
        }
        !crate::host::on_wine()
    })
}

fn can_qualify_rt_positions(
    requested: bool,
    host_ray_queries: bool,
    on_wine: bool,
    adapter_vendor: Option<u32>,
) -> bool {
    requested && host_ray_queries && !on_wine && adapter_vendor == Some(0x10de)
}

/// Publish the qualified shader profile before either a translation key or a
/// triangle BLAS is made.
pub(crate) fn qualify_rt_positions() {
    static PROFILE: OnceLock<()> = OnceLock::new();
    if !native_rt_requested() || larp_shader::emit::sites::missed() {
        return;
    }
    PROFILE.get_or_init(|| {
        use larp_shader::emit::sites;
        let Some(host) = crate::host::host() else {
            return;
        };
        if can_qualify_rt_positions(
            true,
            sites::host_ray_queries(),
            crate::host::on_wine(),
            host.adapter_vendor(),
        ) && boot_self_test_rt_positions(&host.device)
        {
            sites::set_host_rt_mode(true, sites::TrianglePositions::NvapiOp98);
        }
    });
}

pub(crate) fn null_extn_view(heap: &crate::descriptor::host::HostHeap, index: u32) {
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                NumElements: 1,
                StructureByteStride: 256,
                ..Default::default()
            },
        },
    };
    unsafe {
        crate::host::host()
            .expect("bound device")
            .device
            .CreateUnorderedAccessView(
                None::<&ID3D12Resource>,
                None::<&ID3D12Resource>,
                Some(&desc),
                heap.cpu(index),
            );
    }
    heap.set_shift(index, 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_params_layout_and_version_match_nvapi() {
        assert_eq!(size_of::<NvHeapParams>(), 8);
        assert_eq!(NV_HEAP_PARAMS_VER1, 0x0001_0008);
    }

    #[test]
    fn expanded_bar_requires_more_than_256_mib() {
        assert!(!has_expanded_bar(0));
        assert!(!has_expanded_bar(200 << 20));
        assert!(!has_expanded_bar(256 << 20));
        assert!(has_expanded_bar((256 << 20) + 1));
        assert!(has_expanded_bar(16 << 30));
    }

    #[test]
    fn heap_size_rounds_up_to_placement_alignment() {
        let align = u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT);
        assert_eq!(heap_size_bytes(0), Some(align));
        assert_eq!(heap_size_bytes(1), Some(align));
        assert_eq!(heap_size_bytes(4096), Some(align));
        assert_eq!(heap_size_bytes(align), Some(align));
        assert_eq!(heap_size_bytes(align + 1), Some(2 * align));
        assert_eq!(heap_size_bytes(u64::MAX), None);
    }

    #[test]
    fn env_bool_parses_standard_tokens() {
        assert_eq!(parse_env_bool("1"), Some(true));
        assert_eq!(parse_env_bool("on"), Some(true));
        assert_eq!(parse_env_bool("0"), Some(false));
        assert_eq!(parse_env_bool("off"), Some(false));
        assert_eq!(parse_env_bool(""), None);
    }

    #[test]
    fn rtx4050_nvapi_op98_0ulp_hardware_probe() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_1;
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
            IDXGIAdapter1, IDXGIFactory6,
        };
        unsafe {
            let factory: IDXGIFactory6 =
                CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("CreateDXGIFactory2");
            let mut nvidia: Option<IDXGIAdapter1> = None;
            let mut i = 0u32;
            while let Ok(a) =
                factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            {
                if let Ok(d) = a.GetDesc1()
                    && d.VendorId == 0x10de
                {
                    nvidia = Some(a);
                    break;
                }
                i += 1;
            }
            let Some(adapter) = nvidia else {
                eprintln!("No NVIDIA adapter found; skipping hardware probe");
                return;
            };
            let mut dev: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_1, &mut dev).expect("D3D12CreateDevice");
            let dev = dev.expect("device");
            let ok = boot_self_test_rt_positions(&dev);
            assert!(ok, "NVAPI op98 0-ULP hardware probe FAILED on RTX 4050!");
        }
    }
}
