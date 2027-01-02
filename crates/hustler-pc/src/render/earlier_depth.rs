// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Darner / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Camera-reprojected previous-frame depth & pixel-exact vehicle contact-shadow velocity
//! pass for AMD FSR 3.1/4 frame generation (`earlier_depth.hlsl`).
//!
//! Replaces heuristic road-MV crushing: open road motion vectors stay 100% untouched
//! (zero Optical Flow gray halos), static world depth is reprojected to the previous camera
//! so newly exposed road behind a driving car is correctly classified as background, and
//! only pixels whose road-warped luma disagrees with the previous frame while matching the
//! moving car above adopt the car's velocity.
//!
//! Default ON for AMD FSR FG; opt-out via `LARP_FSR_FG_EARLIER_DEPTH=0`.
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const SOURCE: &str = include_str!("earlier_depth.hlsl");
const WORDS: usize = 24;
const SLOTS: u32 = 64;
const DESCRIPTORS: u32 = 6; // t0..t3 + u0..u1
const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

struct Shared {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 root signatures and pipeline state objects are immutable and free-threaded.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();

struct State {
    /// Output `(depth_out: R32_FLOAT, vectors_out: R16G16_FLOAT)` per input texture size.
    outputs: Vec<([u32; 2], [ID3D12Resource; 2])>,
    /// Stored previous frame picture per `(size, format)`.
    pictures: Vec<([u32; 2], DXGI_FORMAT, ID3D12Resource)>,
    /// Index in `pictures` holding the previous frame's picture, if valid.
    prev: Option<usize>,
    /// Set if an unrecoverable resource error occurs so subsequent frames fall back cleanly.
    broken: bool,
}

impl Default for State {
    fn default() -> Self {
        Self { outputs: Vec::new(), pictures: Vec::new(), prev: None, broken: false }
    }
}

pub(super) struct Pass {
    device: ID3D12Device,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    slot: AtomicU32,
    state: Mutex<State>,
}

// SAFETY: D3D12 objects are free-threaded; mutable history lives behind `Mutex`.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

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
    let mut errors: Option<ID3DBlob> = None;
    // D3DCOMPILE_OPTIMIZATION_LEVEL3 = (1 << 15)
    const OPT_L3: u32 = 1 << 15;
    // SAFETY: valid HLSL source slice and null-terminated entry/target strings.
    let hr = unsafe {
        compile(
            source.as_ptr().cast(),
            source.len(),
            c"earlier_depth.hlsl".as_ptr().cast(),
            std::ptr::null(),
            std::ptr::null(),
            c"main".as_ptr().cast(),
            c"cs_5_1".as_ptr().cast(),
            OPT_L3,
            0,
            &mut code,
            &mut errors,
        )
    };
    if hr < 0 {
        let msg = errors
            .map(|b| {
                // SAFETY: D3DCompile populates a valid byte buffer on error.
                let slice = unsafe { std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize()) };
                String::from_utf8_lossy(slice).trim().to_owned()
            })
            .unwrap_or_default();
        return Err(format!("earlier_depth.hlsl CS 5.1 compile failed ({hr:#x}): {msg}"));
    }
    let blob = code.ok_or_else(|| "earlier_depth.hlsl produced no bytecode".to_owned())?;
    // SAFETY: non-null bytecode blob from D3DCompile.
    let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
    Ok(bytes.to_vec())
}

fn build_shared(device: &ID3D12Device) -> Result<Shared, String> {
    let bytecode = compile_cs_5_1(SOURCE)?;
    let ranges = [
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 4,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        },
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: 2,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 4,
        },
    ];
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: WORDS as u32,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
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
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut sig_blob: Option<ID3DBlob> = None;
    let mut sig_err: Option<ID3DBlob> = None;
    // SAFETY: valid root signature description alive for the call.
    unsafe { D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut sig_blob, Some(&mut sig_err)) }
        .map_err(|e| format!("earlier_depth root signature serialize failed ({e})"))?;
    let sig_blob = sig_blob.ok_or_else(|| "earlier_depth root signature blob missing".to_owned())?;
    // SAFETY: valid serialized root signature blob and compiled CS 5.1 bytecode.
    unsafe {
        let sig_bytes = std::slice::from_raw_parts(sig_blob.GetBufferPointer().cast::<u8>(), sig_blob.GetBufferSize());
        let root: ID3D12RootSignature = device
            .CreateRootSignature(0, sig_bytes)
            .map_err(|e| format!("earlier_depth CreateRootSignature failed ({e})"))?;
        let mut pipeline = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytecode.as_ptr().cast(),
                BytecodeLength: bytecode.len(),
            },
            ..Default::default()
        };
        let pso = device.CreateComputePipelineState(&pipeline);
        ManuallyDrop::drop(&mut pipeline.pRootSignature);
        let pso = pso.map_err(|e| format!("earlier_depth CreateComputePipelineState failed ({e})"))?;
        Ok(Shared { root, pso })
    }
}

fn srv_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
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

fn transition(resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: borrowed COM pointer owned by caller for command-list lifetime.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn make_tex(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> Result<ID3D12Resource, String> {
    let mut tex: Option<ID3D12Resource> = None;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0].max(1)),
        Height: size[1].max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
        ..Default::default()
    };
    // SAFETY: plain committed 2D texture resting in NON_PIXEL_SHADER_RESOURCE.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, READ, None, &mut tex) }
        .map_err(|e| format!("earlier_depth texture ({size:?}, {format:?}) failed ({e})"))?;
    tex.ok_or_else(|| "earlier_depth texture missing".to_owned())
}

fn env_disabled() -> bool {
    std::env::var("LARP_FSR_FG_EARLIER_DEPTH")
        .or_else(|_| std::env::var("LARP_FSR_FG_MOTION"))
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false"))
}

/// Packs the 24 root constant dwords for `earlier_depth.hlsl`.
pub(super) fn build_words(
    to_earlier: &[[f32; 4]; 4],
    render: [u32; 2],
    vectors_size: [u32; 2],
    scale: [f32; 2],
    shown: [u32; 2],
) -> Option<[u32; WORDS]> {
    if !to_earlier.iter().flatten().all(|v| v.is_finite()) {
        return None;
    }
    let mut words = [0u32; WORDS];
    for (dst, src) in words.iter_mut().zip(to_earlier.iter().flatten()) {
        *dst = src.to_bits();
    }
    words[16..18].copy_from_slice(&render);
    words[18..20].copy_from_slice(&vectors_size);
    words[20..22].copy_from_slice(&scale.map(f32::to_bits));
    words[22..24].copy_from_slice(&shown);
    Some(words)
}

impl Pass {
    /// Default ON for AMD FSR FG (opt-out via `LARP_FSR_FG_EARLIER_DEPTH=0`).
    pub(super) fn requested() -> bool {
        !env_disabled()
    }

    pub(super) fn new(device: &ID3D12Device) -> Result<Self, String> {
        let shared = SHARED.get_or_init(|| build_shared(device)).as_ref().map_err(Clone::clone)?;
        let heap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NumDescriptors: DESCRIPTORS * SLOTS,
                NodeMask: 0,
            })
        }
        .map_err(|e| format!("earlier_depth descriptor heap failed ({e})"))?;
        Ok(Self {
            device: device.clone(),
            root: shared.root.clone(),
            pso: shared.pso.clone(),
            heap,
            slot: AtomicU32::new(0),
            state: Mutex::new(State::default()),
        })
    }

    /// Runs `earlier_depth.hlsl` when `to_earlier` is available and `!reset`, then copies
    /// `picture` into history for the next frame.
    ///
    /// # Safety
    /// `list` is open; `depth`, `vectors`, and `picture` are in `NON_PIXEL_SHADER_RESOURCE`
    /// and remain alive until `list` finishes executing. Returned `[depth_out, vectors_out]`
    /// are left in `NON_PIXEL_SHADER_RESOURCE`.
    #[expect(clippy::too_many_arguments, reason = "exact inputs of the earlier_depth dispatch")]
    pub(super) unsafe fn run(
        &self,
        list: &ID3D12GraphicsCommandList,
        depth: &ID3D12Resource,
        vectors: &ID3D12Resource,
        picture: &ID3D12Resource,
        render: [u32; 2],
        vectors_size: [u32; 2],
        scale: [f32; 2],
        to_earlier: Option<&[[f32; 4]; 4]>,
        reset: bool,
    ) -> Option<[ID3D12Resource; 2]> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.broken {
            return None;
        }
        // SAFETY: live D3D12 textures.
        let pic_desc = unsafe { picture.GetDesc() };
        let pic_of = ([pic_desc.Width as u32, pic_desc.Height], pic_desc.Format);
        let depth_desc = unsafe { depth.GetDesc() };
        let mv_desc = unsafe { vectors.GetDesc() };
        let tex_size = [depth_desc.Width as u32, depth_desc.Height];

        let active_words = if reset {
            st.prev = None;
            None
        } else {
            to_earlier.and_then(|m| {
                let has_prev = st.prev.is_some_and(|i| {
                    let p = &st.pictures[i];
                    (p.0, p.1) == pic_of
                });
                let shown = if has_prev { pic_of.0 } else { [0, 0] };
                build_words(m, render, vectors_size, scale, shown)
            })
        };

        let result = if let Some(words) = active_words {
            let out_idx = match st.outputs.iter().position(|(sz, _)| *sz == tex_size) {
                Some(i) => i,
                None => {
                    let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
                    let pair = match (
                        make_tex(&self.device, tex_size, DXGI_FORMAT_R32_FLOAT, uav),
                        make_tex(&self.device, tex_size, DXGI_FORMAT_R16G16_FLOAT, uav),
                    ) {
                        (Ok(d), Ok(v)) => [d, v],
                        (Err(e), _) | (_, Err(e)) => {
                            st.broken = true;
                            tracing::warn!("earlier_depth disabled: {e}");
                            return None;
                        }
                    };
                    st.outputs.push((tex_size, pair));
                    st.outputs.len() - 1
                }
            };
            let prev_pic = st
                .prev
                .and_then(|i| st.pictures.get(i))
                .filter(|p| (p.0, p.1) == pic_of)
                .map(|p| &p.2);
            let out_pair = &st.outputs[out_idx].1;
            // SAFETY: caller guarantees inputs are in READ and stay alive; outputs rest in READ.
            unsafe {
                self.dispatch(
                    list,
                    &words,
                    render,
                    (depth, srv_format(depth_desc.Format)),
                    (vectors, srv_format(mv_desc.Format)),
                    (picture, srv_format(pic_of.1)),
                    (prev_pic.unwrap_or(picture), srv_format(pic_of.1)),
                    out_pair,
                );
            }
            Some([out_pair[0].clone(), out_pair[1].clone()])
        } else {
            None
        };

        // Keep current picture for the next frame's shadow comparison.
        let pic_idx = match st.pictures.iter().position(|p| (p.0, p.1) == pic_of) {
            Some(i) => i,
            None => match make_tex(&self.device, pic_of.0, pic_of.1, D3D12_RESOURCE_FLAG_NONE) {
                Ok(tex) => {
                    st.pictures.push((pic_of.0, pic_of.1, tex));
                    st.pictures.len() - 1
                }
                Err(e) => {
                    st.broken = true;
                    tracing::warn!("earlier_depth picture history disabled: {e}");
                    return result;
                }
            },
        };
        let kept = &st.pictures[pic_idx].2;
        // SAFETY: `picture` and `kept` are both in READ; copy and restore both to READ.
        unsafe {
            list.ResourceBarrier(&[
                transition(picture, READ, D3D12_RESOURCE_STATE_COPY_SOURCE),
                transition(kept, READ, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            list.CopyResource(kept, picture);
            list.ResourceBarrier(&[
                transition(kept, D3D12_RESOURCE_STATE_COPY_DEST, READ),
                transition(picture, D3D12_RESOURCE_STATE_COPY_SOURCE, READ),
            ]);
        }
        st.prev = Some(pic_idx);
        result
    }

    #[expect(clippy::too_many_arguments, reason = "explicit SRV/UAV bindings for earlier_depth")]
    unsafe fn dispatch(
        &self,
        list: &ID3D12GraphicsCommandList,
        words: &[u32; WORDS],
        render: [u32; 2],
        depth: (&ID3D12Resource, DXGI_FORMAT),
        vectors: (&ID3D12Resource, DXGI_FORMAT),
        picture: (&ID3D12Resource, DXGI_FORMAT),
        before: (&ID3D12Resource, DXGI_FORMAT),
        outputs: &[ID3D12Resource; 2],
    ) {
        let slot = self.slot.fetch_add(1, Ordering::Relaxed) % SLOTS;
        let step = unsafe { self.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) } as usize;
        let base_idx = (slot * DESCRIPTORS) as usize;
        let cpu_start = unsafe { self.heap.GetCPUDescriptorHandleForHeapStart() }.ptr;
        let gpu_start = unsafe { self.heap.GetGPUDescriptorHandleForHeapStart() }.ptr;
        let cpu = |off: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu_start + (base_idx + off) * step };
        let gpu_table = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu_start + ((base_idx * step) as u64) };

        let write_srv = |res: &ID3D12Resource, fmt: DXGI_FORMAT, off: usize| {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: fmt,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                },
            };
            unsafe { self.device.CreateShaderResourceView(res, Some(&desc), cpu(off)) };
        };
        write_srv(depth.0, depth.1, 0);
        write_srv(vectors.0, vectors.1, 1);
        write_srv(picture.0, picture.1, 2);
        write_srv(before.0, before.1, 3);

        let write_uav = |res: &ID3D12Resource, fmt: DXGI_FORMAT, off: usize| {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: fmt,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
                },
            };
            unsafe { self.device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(&desc), cpu(off)) };
        };
        write_uav(&outputs[0], DXGI_FORMAT_R32_FLOAT, 4);
        write_uav(&outputs[1], DXGI_FORMAT_R16G16_FLOAT, 5);

        unsafe {
            list.ResourceBarrier(&[
                transition(&outputs[0], READ, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&outputs[1], READ, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, gpu_table);
            list.Dispatch(render[0].max(1).div_ceil(8), render[1].max(1).div_ceil(8), 1);
            list.ResourceBarrier(&[
                transition(&outputs[0], D3D12_RESOURCE_STATE_UNORDERED_ACCESS, READ),
                transition(&outputs[1], D3D12_RESOURCE_STATE_UNORDERED_ACCESS, READ),
            ]);
        }
    }
}
