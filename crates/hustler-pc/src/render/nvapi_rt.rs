// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! NVIDIA NVAPI DXR op98 native triangle-vertex fetch (`ALLOW_DATA_ACCESS_EX` + 0-ULP boot self-test)
//! for `hustler-pc` runtime PSO creation and BLAS position-pool elision.
#![allow(dead_code)]

use std::ffi::c_void;
use std::marker::PhantomData;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::{Interface, PCSTR, w};

pub(crate) const NVAPI_EXTN_REGISTER: u32 = 127;
pub(crate) const NVAPI_EXTN_SPACE: u32 = 99;
pub(crate) const NVAPI_BUILD_FLAG_ALLOW_DATA_ACCESS_EX: u32 = 0x200;

const ID_INITIALIZE: u32 = 0x0150_E828;
type QueryInterfaceFn = unsafe extern "C" fn(u32) -> *mut c_void;
type InitializeFn = unsafe extern "C" fn() -> i32;

struct Core {
    query_interface: QueryInterfaceFn,
}

fn parse_env_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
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

pub(crate) fn query_interface(id: u32) -> Option<*const c_void> {
    let core = core().ok()?;
    let ptr = unsafe { (core.query_interface)(id) };
    (!ptr.is_null()).then_some(ptr.cast_const())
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
            (1, super::bindings::FIRST_STRUCTURE),
            (3, super::bindings::POOL),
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

pub(crate) fn elide_copies_requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if let Ok(v) = std::env::var("LARP_RT_NVAPI_ELIDE_COPIES")
            && let Some(parsed) = parse_env_bool(&v)
        {
            return parsed;
        }
        true
    })
}

/// Runs the 0-ULP NVAPI op98 hardware qualification probe once per process.
pub(crate) fn op98_qualified(device: &ID3D12Device) -> bool {
    static OK: OnceLock<bool> = OnceLock::new();
    *OK.get_or_init(|| {
        if let Ok(v) = std::env::var("LARP_RT_NVAPI_NATIVE")
            && parse_env_bool(&v) == Some(false)
        {
            return false;
        }
        boot_self_test_rt_positions(device)
    })
}

/// Writes a null `RWStructuredBuffer<256>` UAV descriptor for the NVAPI shader extension slot (`u127, space99`).
pub(crate) fn null_extn_view(device: &ID3D12Device, cpu: D3D12_CPU_DESCRIPTOR_HANDLE) {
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
    // SAFETY: null resource with a valid UAV desc writes a D3D12 null descriptor at `cpu`.
    unsafe {
        device.CreateUnorderedAccessView(
            None::<&ID3D12Resource>,
            None::<&ID3D12Resource>,
            Some(&desc),
            cpu,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    #[test]
    fn nvapi_op98_0ulp_probe_and_psv0_marker() {
        // The standalone probe DXIL binds u0 space99 (not u127 space99), so uses_nvapi_op98 must be false for it.
        let probe_dxil = decode_b64(NVAPI_OP98_PROBE_DXIL_B64);
        assert!(!crate::render::pack::uses_nvapi_op98(&probe_dxil));
        // Synthetic DXBC with PSV0 carrying translated-shader marker [9, space99, u127, u127, 12].
        let mut psv = Vec::new();
        psv.extend_from_slice(&0u32.to_le_bytes()); // info size 0
        psv.extend_from_slice(&1u32.to_le_bytes()); // 1 binding
        psv.extend_from_slice(&24u32.to_le_bytes()); // stride 24
        for w in [9u32, NVAPI_EXTN_SPACE, NVAPI_EXTN_REGISTER, NVAPI_EXTN_REGISTER, 12, 0] {
            psv.extend_from_slice(&w.to_le_bytes());
        }
        let mut dxbc = Vec::new();
        dxbc.extend_from_slice(b"DXBC");
        dxbc.extend_from_slice(&[0u8; 24]); // digest + ver + total size
        dxbc.extend_from_slice(&1u32.to_le_bytes()); // 1 part
        dxbc.extend_from_slice(&36u32.to_le_bytes()); // part offset = 36
        dxbc.extend_from_slice(b"PSV0");
        dxbc.extend_from_slice(&(psv.len() as u32).to_le_bytes());
        dxbc.extend_from_slice(&psv);
        assert!(crate::render::pack::uses_nvapi_op98(&dxbc), "PSV0 u127 space99 marker must be detected");
        let Some(gpu) = Gpu::get() else { return };
        let ok = op98_qualified(&gpu.device);
        assert!(ok, "RTX 4050 NVAPI op98 0-ULP hardware probe must pass");
    }
}

