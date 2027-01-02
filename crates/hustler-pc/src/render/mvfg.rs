// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The layer's own frame generation from the title's motion vectors and depth: the third of [`crate::dlssfg`]'s
//! generators, beside NVIDIA's and AMD's. It needs neither vendor's runtime, so it runs on any card, and it generates
//! one to five frames to each of the title's (2x to 6x).
//!
//! Ported from the frame generator written for the PS5 version of the same title (`mvfg.hlsl` says where from). Its
//! rules were tuned there against real frames: B's texels are carried to the time being generated (the nearest wins a
//! place), the gaps that leaves get their motion from a pyramid fill checked against A's own motion, and each pixel of
//! the generated frame is taken from A and B where both see it, from the one that does where only one does, and from
//! the same place in both where the title's motion does not describe what is shown (shading that stays in place on
//! screen, text outside the interface plane).
//!
//! It is given what FSR's generation is given ([`Frame`]) and keeps the rest itself: the frame before's picture,
//! depth and motion vectors, copied at the end of each generation into textures of its own. The first frame after it
//! is made, or after a reset, has no frame before: the generated frames are the title's picture.
//!
//! The passes are recorded on [`crate::dlssfg`]'s list, with a root signature, pipelines and a shader-visible heap of
//! their own; the shaders are compiled by `D3DCompile` when the first context is made (`crate::host::compile`,
//! cs_5_1). A failure there makes no context, and [`crate::dlssfg`] says why.
//!
//! [`interface`] is a pass of the same shader for any generator given the title's picture without its interface
//! ([`crate::hudless`]): it puts the interface back, unmoved, over the frames generated from such pictures.

#![allow(dead_code)]
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

fn transition(resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: borrowed pointer the barrier never releases.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn root_param_constants(register: u32, count: u32) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: register, RegisterSpace: 0, Num32BitValues: count },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

type D3DCompileFn = unsafe extern "system" fn(
    *const c_void,
    usize,
    *const u8,
    *const c_void,
    *const c_void,
    *const u8,
    *const u8,
    u32,
    u32,
    *mut Option<ID3DBlob>,
    *mut Option<ID3DBlob>,
) -> i32;

fn compile_cs_5_1(source: &str) -> Result<Vec<u8>, String> {
    static FN: OnceLock<Result<D3DCompileFn, String>> = OnceLock::new();
    let compile = *FN
        .get_or_init(|| {
            use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
            // SAFETY: system DLL load & standard D3DCompile lookup.
            unsafe {
                let m = LoadLibraryA(c"d3dcompiler_47.dll".as_ptr().cast());
                if m.is_null() {
                    return Err("d3dcompiler_47.dll not found".into());
                }
                let p = GetProcAddress(m, c"D3DCompile".as_ptr().cast()).ok_or("D3DCompile export missing")?;
                Ok(std::mem::transmute::<_, D3DCompileFn>(p))
            }
        })
        .as_ref()
        .map_err(Clone::clone)?;
    let mut code: Option<ID3DBlob> = None;
    let mut errs: Option<ID3DBlob> = None;
    // SAFETY: valid HLSL UTF-8 slice and null-terminated entry/target strings.
    let hr = unsafe {
        compile(
            source.as_ptr().cast(),
            source.len(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            c"main".as_ptr().cast(),
            c"cs_5_1".as_ptr().cast(),
            0,
            0,
            &mut code,
            &mut errs,
        )
    };
    if hr < 0 {
        let msg = errs
            .and_then(|e| {
                // SAFETY: valid COM error blob.
                let slice = unsafe { std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize()) };
                String::from_utf8(slice.to_vec()).ok()
            })
            .unwrap_or_else(|| format!("HRESULT {hr:#x}"));
        return Err(msg);
    }
    let blob = code.ok_or("D3DCompile returned no bytecode")?;
    // SAFETY: valid COM bytecode blob.
    Ok(unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }.to_vec())
}

const SOURCE: &str = include_str!("mvfg.hlsl");

/// The most frames generated to one of the title's.
pub(crate) const MOST: u32 = 5;

/// Pyramid levels below the render size (7 textures in all).
const LEVELS: usize = 6;

/// Descriptors in one generated frame's table: t0-t5, then u0 (dilated motion), u1 (keys), u2-u8 (the levels),
/// u9 (the output).
const TABLE: u32 = 16;
const SRVS: u32 = 6;

/// Tables in our heap, used as a ring: each lasts until its list has run.
const TABLES: u32 = 96;

/// The constants' 32-bit values (`Constants` in the shader).
const CONSTANTS: u32 = 16;

/// The passes, by the shader's PASS number.
const CLEAR: usize = 0;
const PREP: usize = 1;
const KEYS: usize = 2;
const SCATTER: usize = 3;
const DOWN: usize = 4;
const UP: usize = 5;
const RESOLVE: usize = 6;
const INTERFACE: usize = 7;
const PASSES: usize = 8;

// The shader's flags.
const F_DEPTH_INVERTED: u32 = 1;
const F_HDR: u32 = 2;
const F_SHOW_B: u32 = 4;

/// The rules turned off for comparing, as the shader's flag bits: `LARP_MVFG_OFF`, names separated by commas
/// (nogap, noedge, noshade, nocore, noboth, nofringe), and `mvflip` for vectors that point the other way.
fn switches() -> u32 {
    static FLAGS: OnceLock<u32> = OnceLock::new();
    *FLAGS.get_or_init(|| {
        let Ok(list) = std::env::var("LARP_MVFG_OFF") else { return 0 };
        let mut flags = 0;
        for name in list.split(',').map(str::trim) {
            flags |= match name {
                "nogap" => 8,
                "noedge" => 16,
                "noshade" => 32,
                "nocore" => 64,
                "noboth" => 128,
                "mvflip" => 256,
                "nofringe" => 0x8000_0000,
                _ => 0,
            };
        }
        if flags != 0 {
            tracing::info!(flags = format_args!("{flags:#x}"), "MVFG frame generation: rules off by LARP_MVFG_OFF={list}");
        }
        flags
    })
}

/// `Constants` in the shader.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    rsz: [u32; 2],
    rsz_a: [u32; 2],
    osz: [u32; 2],
    vscale: [f32; 2],
    vscale_a: [f32; 2],
    t: f32,
    level: u32,
    flags: u32,
    near: f32,
    far: f32,
    pad: u32,
}
const _: () = assert!(size_of::<Constants>() == CONSTANTS as usize * 4);

/// What one generation is given.
pub(crate) struct Frame<'a> {
    /// Our copies of the frame's depth and motion vectors, in the state of a shader's read outside the pixel stage.
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    /// The title's picture, in the same state; and the generated ones' textures, in the state of unordered access.
    /// Each is left as it was.
    pub picture: &'a ID3D12Resource,
    pub outputs: &'a [ID3D12Resource],
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    /// The part of the depth and motion vectors in use, and the vectors' scale to its pixels.
    pub render: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// The two plane distances, in the title's order.
    pub planes: [f32; 2],
    pub depth_inverted: bool,
    pub reset: bool,
}

/// The root signature, the pipelines and the heap, made once for the run.
struct Shared {
    root: ID3D12RootSignature,
    pipelines: Vec<ID3D12PipelineState>,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

fn shared(device: &ID3D12Device) -> Result<&'static Shared, String> {
    static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();
    SHARED.get_or_init(|| Shared::new(device)).as_ref().map_err(Clone::clone)
}

impl Shared {
    fn new(device: &ID3D12Device) -> Result<Shared, String> {
        let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, SRVS, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, TABLE - SRVS, SRVS),
        ];
        let params = [
            root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: the description points at the live parameters, ranges and sampler; the blob's bytes are used
        // before it is dropped; plain heap creation and queries.
        let (root, views) = unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .map_err(|e| format!("its root signature ({e})"))?;
            let blob = blob.ok_or("its root signature (no blob)")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature =
                device.CreateRootSignature(0, bytes).map_err(|e| format!("its root signature ({e})"))?;
            let views: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: TABLE * TABLES,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| format!("its heap ({e})"))?;
            (root, views)
        };
        let started = std::time::Instant::now();
        let mut pipelines = Vec::with_capacity(PASSES);
        for pass in 0..PASSES {
            let source = format!("#define PASS {pass}\n{SOURCE}");
            let code = compile_cs_5_1(&source)
                .map_err(|e| format!("its pass {pass} did not compile ({e})"))?;
            // SAFETY: the description points at the live code and root signature through the call.
            let pso = unsafe {
                device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                })
            }
            .map_err(|e| format!("its pass {pass}'s pipeline ({e})"))?;
            pipelines.push(pso);
        }
        tracing::info!(ms = started.elapsed().as_millis() as u64, "MVFG frame generation: {PASSES} passes compiled");
        // SAFETY: plain queries of a live heap and device.
        unsafe {
            Ok(Shared {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                root,
                pipelines,
                next: AtomicU32::new(0),
            })
        }
    }
}

/// The frame before: our copies of its picture, depth and motion vectors, the part of the latter in use and their
/// scale; `valid` once a generation has copied them.
struct History {
    picture: ID3D12Resource,
    depth: Option<ID3D12Resource>,
    vectors: Option<ID3D12Resource>,
    render: [u32; 2],
    vectors_scale: [f32; 2],
    valid: bool,
}

/// Active mip dimensions at pyramid `level` for a dynamic render size `render` (#1423/#3611).
fn active_mip_size(render: [u32; 2], level: usize) -> [u32; 2] {
    let shift = level as u32;
    let round = (1u32 << shift) - 1;
    [
        render[0].max(1).saturating_add(round) >> shift,
        render[1].max(1).saturating_add(round) >> shift,
    ]
    .map(|v| v.max(1))
}

/// A frame generation context: for pictures of one size and format, and inputs of one render size at most.
pub(crate) struct Context {
    size: [u32; 2],
    format: DXGI_FORMAT,
    render: [u32; 2],
    dilated: ID3D12Resource,
    keys: ID3D12Resource,
    levels: Vec<ID3D12Resource>,
    history: Mutex<History>,
    /// The card memory it took, in bytes.
    pub(crate) memory: u64,
}

// SAFETY: D3D12 objects are free-threaded; the history is behind its lock.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

fn heap_default() -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
}

fn make_resource(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES, what: &str) -> Result<ID3D12Resource, String> {
    let card = super::card::get().ok_or("no host device")?;
    let heap = heap_default();
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a resource.
    unsafe { card.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) }
        .map_err(|e| format!("{what} could not be made ({e})"))?;
    made.ok_or_else(|| format!("{what} could not be made"))
}

fn texture_desc(size: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0].max(1)),
        Height: size[1].max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    }
}

/// The state our history copies rest in: a shader's read outside the pixel stage, as the inputs.
const HISTORY_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// A format a shader can read a texture of `format` through: depth formats and typeless ones by their data.
fn read_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS => DXGI_FORMAT_R16_UNORM,
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        other => other,
    }
}

/// A format the generated pictures can be written through (no sRGB storage).
fn write_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match read_format(format) {
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        other => other,
    }
}

impl Context {
    /// A context for pictures of `size` and `format`, from inputs of `render` at most.
    pub(crate) fn make(size: [u32; 2], format: DXGI_FORMAT, render: [u32; 2]) -> Result<Context, String> {
        let card = super::card::get().ok_or("no host device")?;
        shared(&card.device)?;
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dilated = make_resource(&texture_desc(render, DXGI_FORMAT_R16G16B16A16_FLOAT, uav), state, "the dilated motion")?;
        let elements = u64::from(render[0].max(1)) * u64::from(render[1].max(1));
        let keys_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: elements * 4,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: uav,
            ..Default::default()
        };
        let keys = make_resource(&keys_desc, state, "the scatter keys")?;
        let mut levels = Vec::with_capacity(LEVELS + 1);
        for l in 0..=LEVELS {
            let s = active_mip_size(render, l);
            levels.push(make_resource(&texture_desc(s, DXGI_FORMAT_R16G16B16A16_FLOAT, uav), state, "a motion level")?);
        }
        let picture = make_resource(&texture_desc(size, format, D3D12_RESOURCE_FLAG_NONE), HISTORY_REST, "the picture before")?;
        let memory = 8 * u64::from(render[0]) * u64::from(render[1]) * 2 + elements * 4 + 4 * u64::from(size[0]) * u64::from(size[1]);
        Ok(Context {
            size,
            format,
            render,
            dilated,
            keys,
            levels,
            history: Mutex::new(History {
                picture,
                depth: None,
                vectors: None,
                render: [0, 0],
                vectors_scale: [0.0, 0.0],
                valid: false,
            }),
            memory,
        })
    }

    /// Records the generation of `f.outputs.len()` frames between the frame before and `f`'s picture on `list`,
    /// at even steps; returns any replaced history textures so the caller can retire them past GPU completion.
    pub(crate) fn generate(&self, list: &ID3D12GraphicsCommandList, f: &Frame) -> Result<Vec<ID3D12Resource>, String> {
        let card = super::card::get().ok_or("no host device")?;
        let device = &card.device;
        let shared = shared(device)?;
        if f.size != self.size || f.format != self.format || f.render[0] > self.render[0] || f.render[1] > self.render[1] {
            return Err(format!(
                "the frame ({}x{} format {}, render {}x{}) does not fit the context",
                f.size[0], f.size[1], f.format.0, f.render[0], f.render[1]
            ));
        }
        let count = f.outputs.len().min(MOST as usize);
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut history = self.history.lock().unwrap_or_else(|e| e.into_inner());
        // Our copies of the frame's depth and motion vectors for the next generation: like the inputs, made again
        // when theirs change. Allocate both replacements first so a failure never leaves mixed state, and return
        // the prior resources for fence-retired release rather than dropping them while in flight.
        let like = |r: &ID3D12Resource| {
            // SAFETY: a live resource.
            let mut d = unsafe { r.GetDesc() };
            d.Alignment = 0;
            d.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
            d
        };
        let fits = |ours: &Option<ID3D12Resource>, theirs: &ID3D12Resource| {
            ours.as_ref().is_some_and(|o| {
                // SAFETY: live resources.
                let (a, b) = unsafe { (o.GetDesc(), theirs.GetDesc()) };
                (a.Width, a.Height, a.Format) == (b.Width, b.Height, b.Format)
            })
        };
        let mut retired = Vec::new();
        if !fits(&history.depth, f.depth) || !fits(&history.vectors, f.vectors) {
            let next_depth = make_resource(&like(f.depth), HISTORY_REST, "the depth before")?;
            let next_vectors = make_resource(&like(f.vectors), HISTORY_REST, "the motion vectors before")?;
            let h = &mut *history;
            retired = replace_history_pair(&mut h.depth, &mut h.vectors, next_depth, next_vectors);
            h.valid = false;
        }
        let (Some(depth_a), Some(vectors_a)) = (history.depth.clone(), history.vectors.clone()) else {
            return Err("no copies of the frame before".to_owned());
        };
        let show_b = !history.valid || f.reset;
        let mut flags = switches();
        if f.depth_inverted {
            flags |= F_DEPTH_INVERTED;
        }
        if read_format(f.format) == DXGI_FORMAT_R16G16B16A16_FLOAT {
            flags |= F_HDR;
        }
        if show_b {
            flags |= F_SHOW_B;
        }
        let a_render = if history.valid { history.render } else { f.render };
        let a_scale = if history.valid { history.vectors_scale } else { f.vectors_scale };
        let base = Constants {
            rsz: [f.render[0].max(1), f.render[1].max(1)],
            rsz_a: [a_render[0].max(1), a_render[1].max(1)],
            osz: f.size,
            vscale: f.vectors_scale,
            vscale_a: a_scale,
            t: 0.5,
            level: 0,
            flags,
            near: f.planes[0],
            far: f.planes[1],
            pad: 0,
        };

        // The tables: one per generated frame, alike but for the output.
        let first = shared.next.fetch_add(count as u32, Relaxed);
        let srv = |resource: &ID3D12Resource, format: DXGI_FORMAT, at: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: read_format(format),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                },
            };
            // SAFETY: a live resource and a slot of our heap.
            unsafe { device.CreateShaderResourceView(resource, Some(&desc), at) };
        };
        let uav_tex = |resource: &ID3D12Resource, format: DXGI_FORMAT, at: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
            };
            // SAFETY: a live resource and a slot of our heap.
            unsafe { device.CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, Some(&desc), at) };
        };
        let format_of = |r: &ID3D12Resource| {
            // SAFETY: a live resource.
            unsafe { r.GetDesc() }.Format
        };
        let mut tables = Vec::with_capacity(count);
        for k in 0..count {
            let slot = (first + k as u32) % TABLES * TABLE;
            let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((slot + at) * shared.step) as usize };
            srv(&history.picture, f.format, cpu(0));
            srv(f.picture, f.format, cpu(1));
            srv(f.depth, format_of(f.depth), cpu(2));
            srv(f.vectors, format_of(f.vectors), cpu(3));
            srv(&depth_a, format_of(&depth_a), cpu(4));
            srv(&vectors_a, format_of(&vectors_a), cpu(5));
            uav_tex(&self.dilated, DXGI_FORMAT_R16G16B16A16_FLOAT, cpu(6));
            let keys = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_UINT,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: self.render[0].max(1) * self.render[1].max(1),
                        ..Default::default()
                    },
                },
            };
            // SAFETY: a live buffer and a slot of our heap.
            unsafe { device.CreateUnorderedAccessView(&self.keys, None::<&ID3D12Resource>, Some(&keys), cpu(7)) };
            for (l, level) in self.levels.iter().enumerate() {
                uav_tex(level, DXGI_FORMAT_R16G16B16A16_FLOAT, cpu(8 + l as u32));
            }
            uav_tex(&f.outputs[k], write_format(f.format), cpu(15));
            tables.push(D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(slot * shared.step) });
        }

        let groups = |s: [u32; 2]| (s[0].div_ceil(8), s[1].div_ceil(8));
        // SAFETY: an open list; our heap, root signature and pipelines, live for the run; tables written above;
        // resources that live at least as long as the list (the context's, kept by the caller until its lists have
        // run; the caller's inputs and pictures, likewise).
        unsafe {
            let mut barriers = [uav_barrier_for(&self.keys), uav_barrier_for(&self.levels[0])];
            let mut dispatch = |pass: usize, table: D3D12_GPU_DESCRIPTOR_HANDLE, c: &Constants, size: [u32; 2], next_frame: bool| {
                list.SetPipelineState(&shared.pipelines[pass]);
                list.SetComputeRoot32BitConstants(0, CONSTANTS, (c as *const Constants).cast(), 0);
                list.SetComputeRootDescriptorTable(1, table);
                let (x, y) = groups(size);
                list.Dispatch(x, y, 1);
                let targets = post_pass_uavs(pass, c.level as usize, next_frame);
                if !targets.is_empty() {
                    for (i, target) in targets.iter().enumerate() {
                        barriers[i] = uav_barrier_for(match *target {
                            UavTarget::Dilated => &self.dilated,
                            UavTarget::Keys => &self.keys,
                            UavTarget::Level(l) => &self.levels[l],
                        });
                    }
                    list.ResourceBarrier(&barriers[..targets.len()]);
                }
            };
            list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
            list.SetComputeRootSignature(&shared.root);
            if !show_b {
                dispatch(PREP, tables[0], &base, f.render, false);
            }
            for (k, &table) in tables.iter().enumerate() {
                let mut c = base;
                c.t = (k + 1) as f32 / (count + 1) as f32;
                let next_frame = !show_b && k + 1 < count;
                if !show_b {
                    dispatch(CLEAR, table, &c, f.render, false);
                    dispatch(KEYS, table, &c, f.render, false);
                    dispatch(SCATTER, table, &c, f.render, false);
                    for l in 0..LEVELS {
                        c.level = l as u32;
                        dispatch(DOWN, table, &c, active_mip_size(f.render, l + 1), false);
                    }
                    for l in (0..LEVELS).rev() {
                        c.level = l as u32;
                        dispatch(UP, table, &c, active_mip_size(f.render, l), false);
                    }
                    c.level = 0;
                }
                dispatch(RESOLVE, table, &c, f.size, next_frame);
            }
            // This frame becomes the frame before.
            let copy = |from: &ID3D12Resource, to: &ID3D12Resource| {
                list.ResourceBarrier(&[
                    transition(from, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(to, HISTORY_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                list.CopyResource(to, from);
                list.ResourceBarrier(&[
                    transition(from, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    transition(to, D3D12_RESOURCE_STATE_COPY_DEST, HISTORY_REST),
                ]);
            };
            copy(f.picture, &history.picture);
            copy(f.depth, &depth_a);
            copy(f.vectors, &vectors_a);
        }
        history.render = f.render;
        history.vectors_scale = f.vectors_scale;
        history.valid = true;
        Ok(retired)
    }
}

/// Whether [`interface`] can run: its shader compiled (the first call compiles it).
pub(crate) fn interface_ready() -> bool {
    super::card::get().is_some_and(|card| shared(&card.device).is_ok())
}

/// Records on `list` the title's interface put back over `outputs`, frames generated from its pictures without it:
/// where `picture` (the title's) and `hudless` (the same before the interface was drawn, [`crate::hudless`]) differ,
/// `picture`'s, unmoved, so the interface does not move with the scene. `picture` and `hudless` of `size` and
/// `format`, in the state of a shader's read outside the pixel stage; the outputs in that of unordered access; each
/// left as it was. Err: what failed.
pub(crate) fn interface(
    list: &ID3D12GraphicsCommandList,
    picture: &ID3D12Resource,
    hudless: &ID3D12Resource,
    outputs: &[ID3D12Resource],
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> Result<(), String> {
    let card = super::card::get().ok_or("no host device")?;
    let device = &card.device;
    let shared = shared(device)?;
    // SAFETY: live resources.
    let (a, b) = unsafe { (picture.GetDesc(), hudless.GetDesc()) };
    if (a.Width, a.Height) != (b.Width, b.Height) || read_format(a.Format) != read_format(b.Format) {
        return Err(format!(
            "the picture ({}x{} format {}) and the one without the interface ({}x{} format {}) differ",
            a.Width, a.Height, a.Format.0, b.Width, b.Height, b.Format.0
        ));
    }
    if outputs.is_empty() {
        return Ok(());
    }
    let mut flags = 0;
    if read_format(format) == DXGI_FORMAT_R16G16B16A16_FLOAT {
        flags |= F_HDR;
    }
    let constants = Constants { osz: size, flags, ..Default::default() };
    // One table a frame: t0 the picture, t1 the one without the interface, u9 the frame; the pass reads no other.
    let first = shared.next.fetch_add(outputs.len() as u32, Relaxed);
    let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: read_format(format),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: write_format(format),
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    };
    let mut tables = Vec::with_capacity(outputs.len());
    for (k, output) in outputs.iter().enumerate() {
        let slot = (first + k as u32) % TABLES * TABLE;
        let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((slot + at) * shared.step) as usize };
        // SAFETY: live resources and slots of our heap.
        unsafe {
            device.CreateShaderResourceView(picture, Some(&srv), cpu(0));
            device.CreateShaderResourceView(hudless, Some(&srv), cpu(1));
            device.CreateUnorderedAccessView(output, None::<&ID3D12Resource>, Some(&uav), cpu(15));
        }
        tables.push(D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(slot * shared.step) });
    }
    let output_uavs: Vec<_> = outputs.iter().map(uav_barrier_for).collect();
    // SAFETY: an open list; our heap, root signature and pipeline, live for the run; tables written above; the
    // caller's resources live until the list has run.
    unsafe {
        // (the generator's writes to the frames finished before they are read here)
        list.ResourceBarrier(&output_uavs);
        list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
        list.SetComputeRootSignature(&shared.root);
        list.SetPipelineState(&shared.pipelines[INTERFACE]);
        list.SetComputeRoot32BitConstants(0, CONSTANTS, (&constants as *const Constants).cast(), 0);
        for table in tables {
            list.SetComputeRootDescriptorTable(1, table);
            list.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
        }
        list.ResourceBarrier(&output_uavs);
    }
    Ok(())
}

/// Replaces `depth` and `vectors` in place and returns any prior values so the caller can retire them after GPU work.
fn replace_history_pair<T>(depth: &mut Option<T>, vectors: &mut Option<T>, next_depth: T, next_vectors: T) -> Vec<T> {
    let mut retired = Vec::with_capacity(2);
    if let Some(old) = depth.replace(next_depth) {
        retired.push(old);
    }
    if let Some(old) = vectors.replace(next_vectors) {
        retired.push(old);
    }
    retired
}

/// UAV resource written (or read and later overwritten) by an MVFG pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UavTarget {
    Dilated,
    Keys,
    Level(usize),
}

/// Returns the targeted scratch UAV barriers required after `pass` (`level` for pyramid passes; `has_next_frame` for
/// `RESOLVE` when `CLEAR` will overwrite scratch UAVs in the same `generate` call).
fn post_pass_uavs(pass: usize, level: usize, has_next_frame: bool) -> &'static [UavTarget] {
    match pass {
        PREP => &[UavTarget::Dilated],
        CLEAR => &[UavTarget::Keys, UavTarget::Level(0)],
        KEYS => &[UavTarget::Keys],
        SCATTER => &[UavTarget::Level(0)],
        DOWN => match level {
            0 => &[UavTarget::Level(1)],
            1 => &[UavTarget::Level(2)],
            2 => &[UavTarget::Level(3)],
            3 => &[UavTarget::Level(4)],
            4 => &[UavTarget::Level(5)],
            5 => &[UavTarget::Level(6)],
            _ => &[],
        },
        UP => match level {
            0 => &[UavTarget::Level(0)],
            1 => &[UavTarget::Level(1)],
            2 => &[UavTarget::Level(2)],
            3 => &[UavTarget::Level(3)],
            4 => &[UavTarget::Level(4)],
            5 => &[UavTarget::Level(5)],
            _ => &[],
        },
        RESOLVE if has_next_frame => &[UavTarget::Keys, UavTarget::Level(0)],
        RESOLVE => &[],
        _ => &[],
    }
}

/// Builds a resource-scoped D3D12 UAV barrier (`pResource != NULL`).
fn uav_barrier_for(resource: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: borrowed pointer; barrier does not release it (same as host::transition).
                pResource: unsafe { std::mem::transmute_copy(resource) },
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CLEAR, DOWN, KEYS, LEVELS, PASSES, PREP, RESOLVE, SCATTER, SOURCE, UP, UavTarget, active_mip_size,
        post_pass_uavs, replace_history_pair,
    };

    #[test]
    fn active_mip_size_matches_iterative_div_ceil_for_dynamic_res() {
        for render in [[1920, 1080], [1280, 720], [1025, 577], [1, 1]] {
            let mut s = render;
            for l in 0..=LEVELS {
                assert_eq!(active_mip_size(render, l), s, "render={render:?} level={l}");
                s = [s[0].div_ceil(2).max(1), s[1].div_ceil(2).max(1)];
            }
        }
    }

    #[test]
    fn all_mvfg_hlsl_passes_compile_cleanly_for_cs_5_1() {
        for pass in 0..PASSES {
            let source = format!("#define PASS {pass}\n{SOURCE}");
            let compiled = super::compile_cs_5_1(&source);
            assert!(compiled.is_ok(), "mvfg.hlsl PASS {pass} failed to compile: {compiled:?}");
        }
    }

    #[test]
    fn replace_history_pair_returns_prior_entries_for_deferred_retirement() {
        let mut depth = Some("old_depth");
        let mut vectors = Some("old_vectors");
        let retired = replace_history_pair(&mut depth, &mut vectors, "new_depth", "new_vectors");
        assert_eq!(depth, Some("new_depth"));
        assert_eq!(vectors, Some("new_vectors"));
        assert_eq!(retired, vec!["old_depth", "old_vectors"]);

        let mut empty_d = None;
        let mut partial_v = Some("only_vectors");
        let retired = replace_history_pair(&mut empty_d, &mut partial_v, "d2", "v2");
        assert_eq!(retired, vec!["only_vectors"]);
    }

    #[test]
    fn post_pass_uavs_covers_all_passes_without_global_barriers() {
        assert_eq!(post_pass_uavs(PREP, 0, false), &[UavTarget::Dilated]);
        assert_eq!(post_pass_uavs(CLEAR, 0, false), &[UavTarget::Keys, UavTarget::Level(0)]);
        assert_eq!(post_pass_uavs(KEYS, 0, false), &[UavTarget::Keys]);
        assert_eq!(post_pass_uavs(SCATTER, 0, false), &[UavTarget::Level(0)]);
        for l in 0..LEVELS {
            assert_eq!(post_pass_uavs(DOWN, l, false), &[UavTarget::Level(l + 1)]);
            assert_eq!(post_pass_uavs(UP, l, false), &[UavTarget::Level(l)]);
        }
        assert_eq!(post_pass_uavs(RESOLVE, 0, true), &[UavTarget::Keys, UavTarget::Level(0)]);
        assert_eq!(post_pass_uavs(RESOLVE, 0, false), &[]);
    }

    #[test]
    #[ignore = "runs full MVFG pipeline on real RTX 4050 D3D12 device"]
    fn mvfg_disocclusion_behind_stationary_bumper_eliminates_trailing_ghost_on_gpu() {
        use std::mem::ManuallyDrop;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::core::Interface;

        fn f32_to_f16(v: f32) -> u16 {
            let b = v.to_bits();
            let sign = ((b >> 16) & 0x8000) as u16;
            let exp = ((b >> 23) & 0xff) as i32;
            let frac = b & 0x7f_ffff;
            if exp == 0 {
                return sign;
            }
            let e = exp - 127 + 15;
            if e <= 0 {
                return sign;
            }
            if e >= 31 {
                return sign | 0x7c00;
            }
            sign | ((e as u16) << 10) | ((frac >> 13) as u16)
        }

        crate::render::card::make().ok();
        let card = crate::render::card::get().expect("hardware D3D12 card");
        let device = &card.device;
        let queue = &card.graphics;
        let (w, h) = (256u32, 256u32);

        let make_tex = |fmt: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, init: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let mut r = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(w),
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: fmt,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: flags,
                ..Default::default()
            };
            unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    init,
                    None,
                    &mut r,
                )
            }
            .unwrap();
            r.unwrap()
        };
        let pitch = (w * 4).next_multiple_of(256);
        let buf_bytes = u64::from(pitch * h);
        let make_buf = |ty: D3D12_HEAP_TYPE, st: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let mut r = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: buf_bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: ty, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    st,
                    None,
                    &mut r,
                )
            }
            .unwrap();
            r.unwrap()
        };

        let pic = make_tex(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        let dep = make_tex(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        let mvt = make_tex(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        let out_tex = make_tex(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

        let up_pic = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let up_dep = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let up_mv = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let rb_out = make_buf(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);

        // Synthetic driving scene (worst case for Issue #95):
        // y=40..136, x=64..192: bright red rear bumper (220,20,20), stationary mv=(0,0), depth=0.030 (z=5.0m)
        // y=136..144, x=64..192: dark contact shadow (12,12,12), stationary mv=(0,0), depth=0.0298 (z=5.03m)
        // y=144..256: gray asphalt (128,128,128) rushing down-screen (cur->prev mv=(0,-24)), depth=0.0294 (z=5.10m)
        // Disocclusion strip y=144..168 behind bumper has hole==true and qA=y-12 landing directly on bumper/shadow!
        unsafe {
            let (mut pp, mut pd, mut pm) = (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
            up_pic.Map(0, None, Some(&mut pp)).unwrap();
            up_dep.Map(0, None, Some(&mut pd)).unwrap();
            up_mv.Map(0, None, Some(&mut pm)).unwrap();
            let ps = std::slice::from_raw_parts_mut(pp.cast::<u8>(), buf_bytes as usize);
            let ds = std::slice::from_raw_parts_mut(pd.cast::<u8>(), buf_bytes as usize);
            let ms = std::slice::from_raw_parts_mut(pm.cast::<u8>(), buf_bytes as usize);
            let mv0 = [0u16, 0u16];
            let mvr = [f32_to_f16(0.0), f32_to_f16(-24.0)];
            for y in 0..h {
                for x in 0..w {
                    let off = (y * pitch + x * 4) as usize;
                    let in_x = (64..192).contains(&x);
                    let (rgba, z, mv) = if in_x && (40..136).contains(&y) {
                        ([220u8, 20, 20, 255], 0.030f32, mv0)
                    } else if in_x && (136..144).contains(&y) {
                        ([12u8, 12, 12, 255], 0.0298f32, mv0)
                    } else if y >= 144 {
                        ([128u8, 128, 128, 255], 0.0294f32, mvr)
                    } else {
                        ([80u8, 140, 210, 255], 0.001f32, mv0)
                    };
                    ps[off..off + 4].copy_from_slice(&rgba);
                    ds[off..off + 4].copy_from_slice(&z.to_le_bytes());
                    ms[off..off + 2].copy_from_slice(&mv[0].to_le_bytes());
                    ms[off + 2..off + 4].copy_from_slice(&mv[1].to_le_bytes());
                }
            }
            up_pic.Unmap(0, None);
            up_dep.Unmap(0, None);
            up_mv.Unmap(0, None);
        }

        let ctx = super::Context::make([w, h], DXGI_FORMAT_R8G8B8A8_UNORM, [w, h]).expect("mvfg Context::make");
        let alloc: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.unwrap();
        let list: ID3D12GraphicsCommandList =
            unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None) }.unwrap();
        let copy_tex = |src: &ID3D12Resource, dst: &ID3D12Resource, fmt: DXGI_FORMAT| unsafe {
            let mut s = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(src.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: fmt, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                    },
                },
            };
            let mut d = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(dst.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&d, 0, 0, 0, &s, None);
            ManuallyDrop::drop(&mut s.pResource);
            ManuallyDrop::drop(&mut d.pResource);
        };
        copy_tex(&up_pic, &pic, DXGI_FORMAT_R8G8B8A8_UNORM);
        copy_tex(&up_dep, &dep, DXGI_FORMAT_R32_FLOAT);
        copy_tex(&up_mv, &mvt, DXGI_FORMAT_R16G16_FLOAT);
        unsafe {
            list.ResourceBarrier(&[
                super::transition(&pic, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                super::transition(&dep, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                super::transition(&mvt, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
            let outputs = [out_tex.clone()];
            let frame0 = super::Frame {
                depth: &dep,
                vectors: &mvt,
                picture: &pic,
                outputs: &outputs,
                size: [w, h],
                format: DXGI_FORMAT_R8G8B8A8_UNORM,
                render: [w, h],
                vectors_scale: [1.0, 1.0],
                planes: [10000.0, 0.15],
                depth_inverted: true,
                reset: true,
            };
            let _ = ctx.generate(&list, &frame0).expect("mvfg frame 0");
            let frame1 = super::Frame { reset: false, ..frame0 };
            let _ = ctx.generate(&list, &frame1).expect("mvfg frame 1");
            list.ResourceBarrier(&[super::transition(&out_tex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let mut s = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(out_tex.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let mut d = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(rb_out.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                            Width: w,
                            Height: h,
                            Depth: 1,
                            RowPitch: pitch,
                        },
                    },
                },
            };
            list.CopyTextureRegion(&d, 0, 0, 0, &s, None);
            ManuallyDrop::drop(&mut s.pResource);
            ManuallyDrop::drop(&mut d.pResource);
            list.Close().unwrap();
            let cl: ID3D12CommandList = list.cast().unwrap();
            queue.ExecuteCommandLists(&[Some(cl)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            device.GetDeviceRemovedReason().unwrap();

            let mut p_out = std::ptr::null_mut();
            rb_out.Map(0, None, Some(&mut p_out)).unwrap();
            let out = std::slice::from_raw_parts(p_out.cast::<u8>(), buf_bytes as usize);
            let px = |x: u32, y: u32| -> [u8; 4] {
                let o = (y * pitch + x * 4) as usize;
                [out[o], out[o + 1], out[o + 2], out[o + 3]]
            };
            let car = px(128, 90);
            let mut max_red_bleed = 0i32;
            let mut min_road_luma = 255i32;
            for y in 148..166 {
                let c = px(128, y);
                let red_bleed = i32::from(c[0]) - i32::from(c[1]);
                let luma = (i32::from(c[0]) + i32::from(c[1]) + i32::from(c[2])) / 3;
                max_red_bleed = max_red_bleed.max(red_bleed);
                min_road_luma = min_road_luma.min(luma);
            }
            rb_out.Unmap(0, None);
            println!("MVFG GPU: car={car:?}, disocclusion_strip max_red_bleed={max_red_bleed}, min_road_luma={min_road_luma}");
            assert!(car[0] > 200 && car[1] < 40, "stationary car body corrupted: {car:?}");
            assert!(max_red_bleed < 12, "bumper red ghost leaked into road behind car (red_bleed={max_red_bleed})");
            assert!(min_road_luma > 110, "dark trailing shadow ghost leaked into road behind car (min_luma={min_road_luma})");
        }
    }

    #[test]
    #[ignore = "requires hardware D3D12 GPU"]
    fn mvfg_road_halo_and_bottom_edge_stay_clean_on_gpu() {
        use std::mem::ManuallyDrop;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::core::Interface;

        fn f32_to_f16(v: f32) -> u16 {
            let b = v.to_bits();
            let sign = ((b >> 16) & 0x8000) as u16;
            let exp = ((b >> 23) & 0xff) as i32;
            let frac = b & 0x7f_ffff;
            if exp == 0 {
                return sign;
            }
            let e = exp - 127 + 15;
            if e <= 0 {
                return sign;
            }
            if e >= 31 {
                return sign | 0x7c00;
            }
            sign | ((e as u16) << 10) | ((frac >> 13) as u16)
        }

        crate::render::card::make().ok();
        let card = crate::render::card::get().expect("hardware D3D12 card");
        let device = &card.device;
        let queue = &card.graphics;
        let (w, h) = (256u32, 256u32);
        let pitch = (w * 4).next_multiple_of(256);
        let buf_bytes = u64::from(pitch * h);

        let make_tex = |fmt: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, init: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let mut r = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(w),
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: fmt,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: flags,
                ..Default::default()
            };
            unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    init,
                    None,
                    &mut r,
                )
            }
            .unwrap();
            r.unwrap()
        };
        let make_buf = |ty: D3D12_HEAP_TYPE, st: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let mut r = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: buf_bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: ty, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    st,
                    None,
                    &mut r,
                )
            }
            .unwrap();
            r.unwrap()
        };

        let pic = make_tex(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        let dep = make_tex(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        let mvt = make_tex(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        let out_tex = make_tex(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let up_pic_a = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let up_pic_b = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let up_dep = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let up_mv = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let rb_out = make_buf(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);

        // Moving road: mv=(0,-24) (rushing down 24 px/frame).
        // Stationary car at x=80..176, y=40..136.
        // Moving horizontal road stripe: in frame A at y=156..164, in frame B at y=180..188.
        // At t=0.5, the warped stripe MUST land cleanly at y=168..176 (even right behind car where qA hits car),
        // NOT double-exposed at y=156 & y=180! And at bottom edge y=240..252 (inB boundary), smooth continuous luma.
        let fill_pic = |buf: &ID3D12Resource, stripe_y: u32| unsafe {
            let mut p = std::ptr::null_mut();
            buf.Map(0, None, Some(&mut p)).unwrap();
            let s = std::slice::from_raw_parts_mut(p.cast::<u8>(), buf_bytes as usize);
            for y in 0..h {
                for x in 0..w {
                    let off = (y * pitch + x * 4) as usize;
                    let in_car = (80..176).contains(&x) && (40..136).contains(&y);
                    let in_shadow = (80..176).contains(&x) && (136..144).contains(&y);
                    let rgba = if in_car {
                        [210u8, 25, 25, 255]
                    } else if in_shadow {
                        [14u8, 14, 14, 255]
                    } else if y >= 144 {
                        // Realistic textured asphalt moving with road (stripe moves +24 px/frame)
                        let ry = y as i32 - stripe_y as i32;
                        let grain = (((ry * 11 + x as i32 * 5).rem_euclid(19)) as u8).saturating_sub(9);
                        if (stripe_y..stripe_y + 10).contains(&y) {
                            [196u8, 180, 96, 255]
                        } else {
                            let g = 120u8.wrapping_add(grain);
                            [g, g, g, 255]
                        }
                    } else {
                        [90u8, 140, 200, 255]
                    };
                    s[off..off + 4].copy_from_slice(&rgba);
                }
            }
            buf.Unmap(0, None);
        };
        fill_pic(&up_pic_a, 152);
        fill_pic(&up_pic_b, 176);

        unsafe {
            let (mut pd, mut pm) = (std::ptr::null_mut(), std::ptr::null_mut());
            up_dep.Map(0, None, Some(&mut pd)).unwrap();
            up_mv.Map(0, None, Some(&mut pm)).unwrap();
            let ds = std::slice::from_raw_parts_mut(pd.cast::<u8>(), buf_bytes as usize);
            let ms = std::slice::from_raw_parts_mut(pm.cast::<u8>(), buf_bytes as usize);
            let mv0 = [0u16, 0u16];
            let mvr = [f32_to_f16(0.0), f32_to_f16(-24.0)];
            for y in 0..h {
                for x in 0..w {
                    let off = (y * pitch + x * 4) as usize;
                    let in_car = (80..176).contains(&x) && (40..136).contains(&y);
                    let (z, mv) = if in_car {
                        (0.030f32, mv0)
                    } else if y >= 144 {
                        (0.0294f32, mvr)
                    } else {
                        (0.001f32, mv0)
                    };
                    ds[off..off + 4].copy_from_slice(&z.to_le_bytes());
                    ms[off..off + 2].copy_from_slice(&mv[0].to_le_bytes());
                    ms[off + 2..off + 4].copy_from_slice(&mv[1].to_le_bytes());
                }
            }
            up_dep.Unmap(0, None);
            up_mv.Unmap(0, None);
        }

        let ctx = super::Context::make([w, h], DXGI_FORMAT_R8G8B8A8_UNORM, [w, h]).expect("mvfg Context::make");
        let alloc: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.unwrap();
        let list: ID3D12GraphicsCommandList = unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None) }.unwrap();
        let copy_tex = |src: &ID3D12Resource, dst: &ID3D12Resource, fmt: DXGI_FORMAT| unsafe {
            let mut s = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(src.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: fmt, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                    },
                },
            };
            let mut d = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(dst.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&d, 0, 0, 0, &s, None);
            ManuallyDrop::drop(&mut s.pResource);
            ManuallyDrop::drop(&mut d.pResource);
        };

        unsafe {
            list.ResourceBarrier(&[
                super::transition(&pic, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
                super::transition(&dep, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
                super::transition(&mvt, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            copy_tex(&up_pic_a, &pic, DXGI_FORMAT_R8G8B8A8_UNORM);
            copy_tex(&up_dep, &dep, DXGI_FORMAT_R32_FLOAT);
            copy_tex(&up_mv, &mvt, DXGI_FORMAT_R16G16_FLOAT);
            list.ResourceBarrier(&[
                super::transition(&pic, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                super::transition(&dep, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                super::transition(&mvt, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
            let outputs = [out_tex.clone()];
            let frame0 = super::Frame {
                depth: &dep,
                vectors: &mvt,
                picture: &pic,
                outputs: &outputs,
                size: [w, h],
                format: DXGI_FORMAT_R8G8B8A8_UNORM,
                render: [w, h],
                vectors_scale: [1.0, 1.0],
                planes: [10000.0, 0.15],
                depth_inverted: true,
                reset: true,
            };
            let _ = ctx.generate(&list, &frame0).expect("mvfg frame 0");
            list.ResourceBarrier(&[super::transition(&pic, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
            copy_tex(&up_pic_b, &pic, DXGI_FORMAT_R8G8B8A8_UNORM);
            list.ResourceBarrier(&[super::transition(&pic, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
            let frame1 = super::Frame { reset: false, ..frame0 };
            let _ = ctx.generate(&list, &frame1).expect("mvfg frame 1");
            list.ResourceBarrier(&[super::transition(&out_tex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let mut s = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(out_tex.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let mut d = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(rb_out.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R8G8B8A8_UNORM, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                    },
                },
            };
            list.CopyTextureRegion(&d, 0, 0, 0, &s, None);
            ManuallyDrop::drop(&mut s.pResource);
            ManuallyDrop::drop(&mut d.pResource);
            list.Close().unwrap();
            let cl: ID3D12CommandList = list.cast().unwrap();
            queue.ExecuteCommandLists(&[Some(cl)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            device.GetDeviceRemovedReason().unwrap();

            let mut p_out = std::ptr::null_mut();
            rb_out.Map(0, None, Some(&mut p_out)).unwrap();
            let out = std::slice::from_raw_parts(p_out.cast::<u8>(), buf_bytes as usize);
            let px = |x: u32, y: u32| -> [u8; 4] {
                let o = (y * pitch + x * 4) as usize;
                [out[o], out[o + 1], out[o + 2], out[o + 3]]
            };
            // At y=168 behind car (x=128), warped yellow stripe from frame B (y=176..186 -> t=0.5 at y=164..174)
            // must stay crisp (>=175), NOT overwritten by static gray asphalt (~120)!
            let warped_stripe = px(128, 168)[0];
            // Contact shadow at y=140 must stay dark (<30).
            let contact_shadow = px(128, 140)[0];
            // Bottom edge (y=236..254 across inB boundary at y=244) must have no sharp artificial seam jump.
            let mut max_bottom_step = 0i32;
            for y in 236..254 {
                let a = i32::from(px(128, y)[0]);
                let b = i32::from(px(128, y + 1)[0]);
                max_bottom_step = max_bottom_step.max((a - b).abs());
            }
            rb_out.Unmap(0, None);
            println!("MVFG HALO/EDGE GPU: warped_stripe={warped_stripe}, contact_shadow={contact_shadow}, max_bottom_step={max_bottom_step}");
            assert!(warped_stripe >= 175, "crisp warped road stripe behind car was smeared by static halo (got {warped_stripe}, expected ~196)");
            assert!(contact_shadow <= 30, "stationary contact shadow under car was washed out (got {contact_shadow})");
            assert!(max_bottom_step <= 22, "sharp horizontal seam detected near bottom frame edge (step={max_bottom_step})");
        }
    }

    #[test]
    #[ignore = "requires hardware D3D12 GPU; run with -- --ignored"]
    fn mvfg_right_bottom_border_and_white_stripe_underbody_stay_clean_on_gpu() {
        use std::mem::ManuallyDrop;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::core::Interface;

        fn f32_to_f16(v: f32) -> u16 {
            let b = v.to_bits();
            let sign = ((b >> 16) & 0x8000) as u16;
            let exp = ((b >> 23) & 0xff) as i32;
            let frac = b & 0x7f_ffff;
            if exp == 0 {
                return sign;
            }
            let e = exp - 127 + 15;
            if e <= 0 {
                return sign;
            }
            if e >= 31 {
                return sign | 0x7c00;
            }
            sign | ((e as u16) << 10) | ((frac >> 13) as u16)
        }

        crate::render::card::make().ok();
        let card = crate::render::card::get().expect("hardware D3D12 card");
        let device = &card.device;
        let queue = &card.graphics;
        // Simulate upscaled render->display grid (256x256 -> 256x256) with fast diagonal+downward road motion
        // so Frame B exits BOTH right edge (x >= 244) and bottom edge (y >= 224), matching driving at ~27 Base FPS.
        let (w, h) = (256u32, 256u32);
        let pitch = (w * 4).next_multiple_of(256);
        let buf_bytes = u64::from(pitch * h);

        let make_tex = |fmt: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, init: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let mut r = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(w),
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: fmt,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: flags,
                ..Default::default()
            };
            unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    init,
                    None,
                    &mut r,
                )
            }
            .unwrap();
            r.unwrap()
        };
        let make_buf = |ty: D3D12_HEAP_TYPE, st: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let mut r = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: buf_bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: ty, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    st,
                    None,
                    &mut r,
                )
            }
            .unwrap();
            r.unwrap()
        };

        let pic = make_tex(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        let dep = make_tex(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        let mvt = make_tex(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        let out_tex = make_tex(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let up_pic_a = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let up_pic_b = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let up_dep = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let up_mv = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let rb_out = make_buf(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);

        // Case 1 (Center x=80..150): Stationary black car at y=130..204, pitch-black underbody shadow on road y=204..216,
        //   bright white road center line at x=112..120, y=216..255. Road MV=(0,-48) -> half-frame=24 px.
        //   At y=232..240 (!inB because qB.y >= 256), qA lands on the pitch-black underbody shadow (y=208..216)!
        //   The white center line at x=116, y=232..242 MUST stay bright white (>=190), NOT turn pitch black!
        // Case 2 (Right edge x=180..255, y=150..255): Smooth sunlit-to-building-shadow gradient moving diagonally
        //   with MV=(-24,-24) -> half-frame=(-12,-12) so !inB starts at x=244 & y=244.
        //   NO 90-degree rectangular jump across x=244 or y=244!
        let fill_pic = |buf: &ID3D12Resource, shift: i32| unsafe {
            let mut p = std::ptr::null_mut();
            buf.Map(0, None, Some(&mut p)).unwrap();
            let s = std::slice::from_raw_parts_mut(p.cast::<u8>(), buf_bytes as usize);
            for y in 0..h {
                for x in 0..w {
                    let off = (y * pitch + x * 4) as usize;
                    let in_car = (80..150).contains(&x) && (130..204).contains(&y);
                    let in_underbody = (80..150).contains(&x) && (204..216).contains(&y);
                    let rgba = if in_car {
                        [18u8, 18, 22, 255]
                    } else if in_underbody {
                        [10u8, 10, 10, 255]
                    } else if (112..120).contains(&x) && y >= 216 {
                        [240u8, 240, 240, 255]
                    } else if x >= 170 && y >= 150 {
                        // Moving building shadow + lit asphalt on right side (moves +24,+24 per frame)
                        let wx = x as i32 - shift;
                        let wy = y as i32 - shift;
                        let l = if wy < 210 { 85u8 } else { 145u8 };
                        let g = l.wrapping_add(((wx * 3 + wy * 5).rem_euclid(7)) as u8);
                        [g, g, g, 255]
                    } else {
                        [128u8, 128, 128, 255]
                    };
                    s[off..off + 4].copy_from_slice(&rgba);
                }
            }
            buf.Unmap(0, None);
        };
        fill_pic(&up_pic_a, 0);
        fill_pic(&up_pic_b, 24);

        unsafe {
            let (mut pd, mut pm) = (std::ptr::null_mut(), std::ptr::null_mut());
            up_dep.Map(0, None, Some(&mut pd)).unwrap();
            up_mv.Map(0, None, Some(&mut pm)).unwrap();
            let ds = std::slice::from_raw_parts_mut(pd.cast::<u8>(), buf_bytes as usize);
            let ms = std::slice::from_raw_parts_mut(pm.cast::<u8>(), buf_bytes as usize);
            let mv0 = [0u16, 0u16];
            let mv_center = [f32_to_f16(0.0), f32_to_f16(-48.0)];
            let mv_right = [f32_to_f16(-24.0), f32_to_f16(-24.0)];
            for y in 0..h {
                for x in 0..w {
                    let off = (y * pitch + x * 4) as usize;
                    let in_car = (80..150).contains(&x) && (130..204).contains(&y);
                    // Car depth 0.031 (~4.84m), road depth 0.0294 (~5.10m): <6% depth gap!
                    let (z, mv) = if in_car {
                        (0.031f32, mv0)
                    } else if x >= 170 && y >= 150 {
                        (0.0294f32, mv_right)
                    } else if y >= 130 {
                        (0.0294f32, mv_center)
                    } else {
                        (0.001f32, mv0)
                    };
                    ds[off..off + 4].copy_from_slice(&z.to_le_bytes());
                    ms[off..off + 2].copy_from_slice(&mv[0].to_le_bytes());
                    ms[off + 2..off + 4].copy_from_slice(&mv[1].to_le_bytes());
                }
            }
            up_dep.Unmap(0, None);
            up_mv.Unmap(0, None);
        }

        let ctx = super::Context::make([w, h], DXGI_FORMAT_R8G8B8A8_UNORM, [w, h]).expect("mvfg Context::make");
        let alloc: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.unwrap();
        let list: ID3D12GraphicsCommandList = unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None) }.unwrap();
        let copy_tex = |src: &ID3D12Resource, dst: &ID3D12Resource, fmt: DXGI_FORMAT| unsafe {
            let mut s = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(src.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: fmt, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                    },
                },
            };
            let mut d = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(dst.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&d, 0, 0, 0, &s, None);
            ManuallyDrop::drop(&mut s.pResource);
            ManuallyDrop::drop(&mut d.pResource);
        };

        unsafe {
            list.ResourceBarrier(&[
                super::transition(&pic, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
                super::transition(&dep, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
                super::transition(&mvt, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            copy_tex(&up_pic_a, &pic, DXGI_FORMAT_R8G8B8A8_UNORM);
            copy_tex(&up_dep, &dep, DXGI_FORMAT_R32_FLOAT);
            copy_tex(&up_mv, &mvt, DXGI_FORMAT_R16G16_FLOAT);
            list.ResourceBarrier(&[
                super::transition(&pic, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                super::transition(&dep, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                super::transition(&mvt, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
            let outputs = [out_tex.clone()];
            let frame0 = super::Frame {
                depth: &dep,
                vectors: &mvt,
                picture: &pic,
                outputs: &outputs,
                size: [w, h],
                format: DXGI_FORMAT_R8G8B8A8_UNORM,
                render: [w, h],
                vectors_scale: [1.0, 1.0],
                planes: [10000.0, 0.15],
                depth_inverted: true,
                reset: true,
            };
            let _ = ctx.generate(&list, &frame0).expect("mvfg frame 0");
            list.ResourceBarrier(&[super::transition(&pic, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
            copy_tex(&up_pic_b, &pic, DXGI_FORMAT_R8G8B8A8_UNORM);
            list.ResourceBarrier(&[super::transition(&pic, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
            let frame1 = super::Frame { reset: false, ..frame0 };
            let _ = ctx.generate(&list, &frame1).expect("mvfg frame 1");
            list.ResourceBarrier(&[super::transition(&out_tex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let mut s = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(out_tex.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let mut d = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(rb_out.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R8G8B8A8_UNORM, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                    },
                },
            };
            list.CopyTextureRegion(&d, 0, 0, 0, &s, None);
            ManuallyDrop::drop(&mut s.pResource);
            ManuallyDrop::drop(&mut d.pResource);
            list.Close().unwrap();
            let cl: ID3D12CommandList = list.cast().unwrap();
            queue.ExecuteCommandLists(&[Some(cl)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            device.GetDeviceRemovedReason().unwrap();

            let mut p_out = std::ptr::null_mut();
            rb_out.Map(0, None, Some(&mut p_out)).unwrap();
            let out = std::slice::from_raw_parts(p_out.cast::<u8>(), buf_bytes as usize);
            let px = |x: u32, y: u32| -> u8 { out[(y * pitch + x * 4) as usize] };

            // 1) White road center line at x=116, y=230..244 (!inB, qA hits pitch-black underbody shadow!)
            let mut min_white_stripe = 255u8;
            for y in 230..=244 {
                min_white_stripe = min_white_stripe.min(px(116, y));
            }
            // 2) Clean road behind car at y=228..236 (x=95) must have NO 1-pixel black horizontal line!
            let mut min_behind_road = 255u8;
            for y in 226..=240 {
                min_behind_road = min_behind_road.min(px(95, y));
            }
            // 3) Right-edge !inB border at x=240..250, y=200 (inside warped building shadow ~85, NOT static jump to ~145!)
            let mut max_right_step = 0i32;
            for x in 236..253 {
                let d = (i32::from(px(x, 200)) - i32::from(px(x + 1, 200))).abs();
                max_right_step = max_right_step.max(d);
            }
            // 4) Bottom-right corner !inB border at x=220, y=236..253 (warped building shadow crosses y=222 -> smooth below)
            let mut max_br_step = 0i32;
            for y in 236..253 {
                let d = (i32::from(px(220, y)) - i32::from(px(220, y + 1))).abs();
                max_br_step = max_br_step.max(d);
            }
            rb_out.Unmap(0, None);
            println!(
                "MVFG BORDER/UNDERBODY GPU: min_white_stripe={min_white_stripe}, min_behind_road={min_behind_road}, max_right_step={max_right_step}, max_br_step={max_br_step}"
            );
            assert!(
                min_white_stripe >= 190,
                "underbody shadow painted black blotch onto white road stripe during !inB (min={min_white_stripe})"
            );
            assert!(
                min_behind_road >= 100,
                "1-pixel black bumper line leaked onto road behind car at inB cutoff (min={min_behind_road})"
            );
            assert!(
                max_right_step <= 12,
                "sharp vertical frame border seam at right screen edge x=244 (step={max_right_step})"
            );
            assert!(
                max_br_step <= 12,
                "sharp horizontal frame border seam at bottom-right screen edge y=244 (step={max_br_step})"
            );
        }
    }

    #[test]
    #[ignore = "requires hardware D3D12 GPU; run with -- --ignored"]
    fn mvfg_perspective_road_seam_and_fast_mv_underbody_shadow_stay_clean_on_gpu() {
        use std::mem::ManuallyDrop;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::core::Interface;

        fn f32_to_f16(v: f32) -> u16 {
            let b = v.to_bits();
            let sign = ((b >> 16) & 0x8000) as u16;
            let exp = ((b >> 23) & 0xff) as i32;
            let frac = b & 0x7f_ffff;
            if exp == 0 {
                return sign;
            }
            let e = exp - 127 + 15;
            if e <= 0 {
                return sign;
            }
            if e >= 31 {
                return sign | 0x7c00;
            }
            sign | ((e as u16) << 10) | ((frac >> 13) as u16)
        }

        crate::render::card::make().ok();
        let card = crate::render::card::get().expect("hardware D3D12 card");
        let device = &card.device;
        let queue = &card.graphics;
        let (w, h) = (256u32, 256u32);
        let pitch = (w * 4).next_multiple_of(256);
        let buf_bytes = u64::from(pitch * h);

        let make_tex = |fmt: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, init: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let mut r = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(w),
                Height: h,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: fmt,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: flags,
                ..Default::default()
            };
            unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    init,
                    None,
                    &mut r,
                )
            }
            .unwrap();
            r.unwrap()
        };
        let make_buf = |ty: D3D12_HEAP_TYPE, st: D3D12_RESOURCE_STATES| -> ID3D12Resource {
            let mut r = None;
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: buf_bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_UNKNOWN,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            unsafe {
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES { Type: ty, ..Default::default() },
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    st,
                    None,
                    &mut r,
                )
            }
            .unwrap();
            r.unwrap()
        };

        let pic = make_tex(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        let dep = make_tex(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        let mvt = make_tex(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON);
        let out_tex = make_tex(DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let up_pic_a = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let up_pic_b = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let up_dep = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let up_mv = make_buf(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let rb_out = make_buf(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);

        // Realistic RAGE9 perspective road:
        // - Depth decreases smoothly toward bottom edge (y=120: z=8m -> y=255: z=2.5m), so MV accelerates
        //   from -16 px at y=120 to -56 px at y=255 (perspective foreshortening ratio mA/mB ~ 0.55!).
        // - Frame A & B have slightly different road luma/exposure (140 vs 164) to expose any hard 100% B -> 100% A
        //   seam at the bottom inB boundary (y ≈ 227)!
        // - Stationary white car bumper at x=80..176, y=80..150 (mv=(0,0)).
        // - Dark underbody contact shadow at x=80..176, y=150..162 carries FAST ROAD MV (just like RAGE9!), NOT (0,0)!
        // - Bright sunlit road + white center stripe at x=124..132, y=162..255.
        let fill_pic = |buf: &ID3D12Resource, road_base: u8| unsafe {
            let mut p = std::ptr::null_mut();
            buf.Map(0, None, Some(&mut p)).unwrap();
            let s = std::slice::from_raw_parts_mut(p.cast::<u8>(), buf_bytes as usize);
            for y in 0..h {
                for x in 0..w {
                    let off = (y * pitch + x * 4) as usize;
                    let in_car = (80..176).contains(&x) && (80..150).contains(&y);
                    let in_shadow = (80..176).contains(&x) && (150..162).contains(&y);
                    let rgba = if in_car {
                        [225u8, 225, 225, 255]
                    } else if in_shadow {
                        [18u8, 18, 18, 255]
                    } else if (124..132).contains(&x) && y >= 162 {
                        [240u8, 240, 240, 255]
                    } else if y >= 120 {
                        [road_base, road_base, road_base, 255]
                    } else {
                        [100u8, 150, 210, 255]
                    };
                    s[off..off + 4].copy_from_slice(&rgba);
                }
            }
            buf.Unmap(0, None);
        };
        fill_pic(&up_pic_a, 138);
        fill_pic(&up_pic_b, 166);

        unsafe {
            let (mut pd, mut pm) = (std::ptr::null_mut(), std::ptr::null_mut());
            up_dep.Map(0, None, Some(&mut pd)).unwrap();
            up_mv.Map(0, None, Some(&mut pm)).unwrap();
            let ds = std::slice::from_raw_parts_mut(pd.cast::<u8>(), buf_bytes as usize);
            let ms = std::slice::from_raw_parts_mut(pm.cast::<u8>(), buf_bytes as usize);
            let mv0 = [0u16, 0u16];
            for y in 0..h {
                let t_road = ((y as f32 - 120.0) / 135.0).clamp(0.0, 1.0);
                // Reversed depth: near=0.15, z goes from 8.0m (y=120) to 2.5m (y=255)
                let z_road = 0.15 / (8.0 - 5.5 * t_road);
                // Perspective road motion accelerates smoothly from -16 to -56 px/frame
                let mv_road_y = -(16.0 + 40.0 * t_road * t_road);
                let mv_road = [f32_to_f16(0.0), f32_to_f16(mv_road_y)];
                for x in 0..w {
                    let off = (y * pitch + x * 4) as usize;
                    let in_car = (80..176).contains(&x) && (80..150).contains(&y);
                    // Note: contact shadow y=150..162 intentionally gets `mv_road` (RAGE9 ground-projected shadow)!
                    let (z, mv) = if in_car {
                        (0.15 / 5.2, mv0)
                    } else if y >= 120 {
                        (z_road, mv_road)
                    } else {
                        (0.001, mv0)
                    };
                    ds[off..off + 4].copy_from_slice(&z.to_le_bytes());
                    ms[off..off + 2].copy_from_slice(&mv[0].to_le_bytes());
                    ms[off + 2..off + 4].copy_from_slice(&mv[1].to_le_bytes());
                }
            }
            up_dep.Unmap(0, None);
            up_mv.Unmap(0, None);
        }

        let ctx = super::Context::make([w, h], DXGI_FORMAT_R8G8B8A8_UNORM, [w, h]).expect("mvfg Context::make");
        let alloc: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.unwrap();
        let list: ID3D12GraphicsCommandList = unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None) }.unwrap();
        let copy_tex = |src: &ID3D12Resource, dst: &ID3D12Resource, fmt: DXGI_FORMAT| unsafe {
            let mut s = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(src.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: fmt, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                    },
                },
            };
            let mut d = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(dst.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&d, 0, 0, 0, &s, None);
            ManuallyDrop::drop(&mut s.pResource);
            ManuallyDrop::drop(&mut d.pResource);
        };

        unsafe {
            list.ResourceBarrier(&[
                super::transition(&pic, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
                super::transition(&dep, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
                super::transition(&mvt, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            copy_tex(&up_pic_a, &pic, DXGI_FORMAT_R8G8B8A8_UNORM);
            copy_tex(&up_dep, &dep, DXGI_FORMAT_R32_FLOAT);
            copy_tex(&up_mv, &mvt, DXGI_FORMAT_R16G16_FLOAT);
            list.ResourceBarrier(&[
                super::transition(&pic, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                super::transition(&dep, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                super::transition(&mvt, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
            let outputs = [out_tex.clone()];
            let frame0 = super::Frame {
                depth: &dep,
                vectors: &mvt,
                picture: &pic,
                outputs: &outputs,
                size: [w, h],
                format: DXGI_FORMAT_R8G8B8A8_UNORM,
                render: [w, h],
                vectors_scale: [1.0, 1.0],
                planes: [10000.0, 0.15],
                depth_inverted: true,
                reset: true,
            };
            let _ = ctx.generate(&list, &frame0).expect("mvfg frame 0");
            list.ResourceBarrier(&[super::transition(&pic, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
            copy_tex(&up_pic_b, &pic, DXGI_FORMAT_R8G8B8A8_UNORM);
            list.ResourceBarrier(&[super::transition(&pic, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
            let frame1 = super::Frame { reset: false, ..frame0 };
            let _ = ctx.generate(&list, &frame1).expect("mvfg frame 1");
            list.ResourceBarrier(&[super::transition(&out_tex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            let mut s = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(out_tex.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let mut d = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(rb_out.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R8G8B8A8_UNORM, Width: w, Height: h, Depth: 1, RowPitch: pitch },
                    },
                },
            };
            list.CopyTextureRegion(&d, 0, 0, 0, &s, None);
            ManuallyDrop::drop(&mut s.pResource);
            ManuallyDrop::drop(&mut d.pResource);
            list.Close().unwrap();
            let cl: ID3D12CommandList = list.cast().unwrap();
            queue.ExecuteCommandLists(&[Some(cl)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            device.GetDeviceRemovedReason().unwrap();

            let mut p_out = std::ptr::null_mut();
            rb_out.Map(0, None, Some(&mut p_out)).unwrap();
            let out = std::slice::from_raw_parts(p_out.cast::<u8>(), buf_bytes as usize);
            let px = |x: u32, y: u32| -> u8 { out[(y * pitch + x * 4) as usize] };

            // 1) Open perspective road across the bottom inB seam (x=210, y=210..248):
            //    Must fade smoothly with NO sharp 1-pixel step (old code jumped +28 luma in 1 px!).
            let mut max_persp_step = 0i32;
            for y in 210..248 {
                let step = (i32::from(px(210, y)) - i32::from(px(210, y + 1))).abs();
                max_persp_step = max_persp_step.max(step);
            }
            // 2) Sunlit road + white stripe behind car where hole==true && inB==true (y=164..186):
            //    qA lands on the fast-MV dark underbody shadow (y=150..162) — must NOT drag black blotch down!
            let mut min_stripe_in_hole = 255u8;
            let mut min_road_in_hole = 255u8;
            for y in 164..188 {
                min_stripe_in_hole = min_stripe_in_hole.min(px(128, y));
                min_road_in_hole = min_road_in_hole.min(px(100, y));
            }
            // 3) Contact shadow right under bumper (y=152..160) must stay dark with NO white horizontal tear!
            let mut max_shadow_tear = 0u8;
            for y in 152..160 {
                max_shadow_tear = max_shadow_tear.max(px(128, y));
            }
            rb_out.Unmap(0, None);
            println!(
                "MVFG PERSP GPU: max_persp_step={max_persp_step}, min_stripe_in_hole={min_stripe_in_hole}, min_road_in_hole={min_road_in_hole}, max_shadow_tear={max_shadow_tear}"
            );
            assert!(
                max_persp_step <= 4,
                "sharp horizontal perspective seam across bottom inB boundary (step={max_persp_step})"
            );
            assert!(
                min_stripe_in_hole >= 210,
                "fast-MV underbody shadow dragged black blotch onto white stripe behind bumper (min={min_stripe_in_hole})"
            );
            assert!(
                min_road_in_hole >= 120,
                "fast-MV underbody shadow dragged black blotch onto road behind bumper (min={min_road_in_hole})"
            );
            assert!(
                max_shadow_tear <= 45,
                "bright white horizontal tear cut through contact shadow under bumper (max={max_shadow_tear})"
            );
        }
    }
}
