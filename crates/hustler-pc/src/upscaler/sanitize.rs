// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Tequila / larpcity contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! GPU compute sanitization of upscaler & frame-generation inputs (`colour` and `motion`).
//!
//! Replaces non-finite (`NaN`/`Inf`) texels (and negative HDR colour values) in private
//! `COMMON`-layout copies before DLSS and before `framegen::copies` reads motion vectors for
//! XeSS FG (`LARP_DLSS_SANITIZE=0` disables; `LARP_DLSS_SANITIZE_FILL=0` disables neighbor fill).
//! Matches Tequila v0.8.2 (`ef01cac`, `dlss_inputs.rs` + `clean_pair.hlsl`).
use std::mem::ManuallyDrop;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::d3d::err;
use crate::render::textures::Tex;

const CLEAN_DXIL: &[u8] = include_bytes!("../../shaders/clean.dxil");
const CLEAN_PAIR_DXIL: &[u8] = include_bytes!("../../shaders/clean_pair.dxil");

/// Number of descriptor table slots in each compute pass ring (handles up to 64 in-flight frames).
const RING_RUNS: u32 = 64;
/// How long replaced private copies stay alive after a resolution/format change before release.
const RETIRE_AFTER: Duration = Duration::from_secs(5);

fn env_on(name: &str) -> bool {
    !std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_on("LARP_DLSS_SANITIZE"))
}

fn fill_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_on("LARP_DLSS_SANITIZE_FILL"))
}

/// Maps typeless formats to their typed floating-point equivalent suitable for `clean` / `clean_pair`.
fn float_format(format: u32) -> Option<DXGI_FORMAT> {
    let typed = match DXGI_FORMAT(format as i32) {
        DXGI_FORMAT_R32G32B32A32_TYPELESS => DXGI_FORMAT_R32G32B32A32_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R16_TYPELESS => DXGI_FORMAT_R16_FLOAT,
        other => other,
    };
    matches!(
        typed,
        DXGI_FORMAT_R11G11B10_FLOAT
            | DXGI_FORMAT_R16G16B16A16_FLOAT
            | DXGI_FORMAT_R32G32B32A32_FLOAT
            | DXGI_FORMAT_R16G16_FLOAT
            | DXGI_FORMAT_R32G32_FLOAT
            | DXGI_FORMAT_R16_FLOAT
            | DXGI_FORMAT_R32_FLOAT
    )
    .then_some(typed)
}

struct Pass {
    signature: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    cpu_start: usize,
    gpu_start: u64,
    step: u32,
    reads: u32,
    writes: u32,
    next: u32,
}

// SAFETY: D3D12 objects are free-threaded; access is serialized behind `STATE` mutex.
unsafe impl Send for Pass {}

impl Pass {
    fn new(device: &ID3D12Device, code: &[u8], reads: u32, writes: u32) -> Result<Self, String> {
        let range = |kind, count, offset| D3D12_DESCRIPTOR_RANGE1 {
            RangeType: kind,
            NumDescriptors: count,
            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
            OffsetInDescriptorsFromTableStart: offset,
            ..Default::default()
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, reads, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, writes, reads),
        ];
        let parameters = [
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    Constants: D3D12_ROOT_CONSTANTS { Num32BitValues: 3, ..Default::default() },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER1_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: parameters.len() as u32,
                    pParameters: parameters.as_ptr(),
                    ..Default::default()
                },
            },
        };
        // SAFETY: stack descriptors live for the duration of the calls.
        unsafe {
            let mut blob = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).map_err(err("sanitize root signature"))?;
            let blob = blob.ok_or("no sanitize root signature blob")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let signature: ID3D12RootSignature = device.CreateRootSignature(0, bytes).map_err(err("sanitize root signature"))?;
            let mut pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(signature.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let pipeline = device.CreateComputePipelineState::<ID3D12PipelineState>(&pso_desc);
            ManuallyDrop::drop(&mut pso_desc.pRootSignature);
            let pipeline = pipeline.map_err(err("sanitize compute pipeline"))?;
            let heap_desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: RING_RUNS * (reads + writes),
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            };
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&heap_desc).map_err(err("sanitize descriptor heap"))?;
            let cpu_start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let gpu_start = heap.GetGPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            Ok(Self { signature, pipeline, heap, cpu_start, gpu_start, step, reads, writes, next: 0 })
        }
    }

    unsafe fn dispatch(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        words: &[u32; 3],
        reads: &[(&ID3D12Resource, DXGI_FORMAT)],
        writes: &[(&ID3D12Resource, DXGI_FORMAT)],
        groups: [u32; 2],
    ) {
        debug_assert_eq!(reads.len(), self.reads as usize);
        debug_assert_eq!(writes.len(), self.writes as usize);
        let width = self.reads + self.writes;
        let run = self.next % RING_RUNS;
        self.next = self.next.wrapping_add(1);
        let base_slot = run * width;
        // SAFETY: open list; descriptors written within our ring slot; resources live until execution completes.
        unsafe {
            for (i, &(res, format)) in reads.iter().enumerate() {
                let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                    },
                };
                let dst = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: self.cpu_start + ((base_slot + i as u32) * self.step) as usize,
                };
                device.CreateShaderResourceView(res, Some(&srv), dst);
            }
            for (i, &(res, format)) in writes.iter().enumerate() {
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
                    },
                };
                let dst = D3D12_CPU_DESCRIPTOR_HANDLE {
                    ptr: self.cpu_start + ((base_slot + self.reads + i as u32) * self.step) as usize,
                };
                device.CreateUnorderedAccessView(res, None, Some(&uav), dst);
            }
            let table = D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: self.gpu_start + u64::from(base_slot * self.step),
            };
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetComputeRootSignature(&self.signature);
            list.SetPipelineState(&self.pipeline);
            list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, table);
            list.Dispatch(groups[0], groups[1], 1);
        }
    }
}

fn make_uav_texture(device: &ID3D12Device, [width, height]: [u32; 2], format: DXGI_FORMAT) -> Result<ID3D12Resource, String> {
    let device10: ID3D12Device10 = device.cast().map_err(err("sanitize ID3D12Device10"))?;
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width.into(),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain Enhanced-Barrier `COMMON` UAV texture creation.
    unsafe {
        device10.CreateCommittedResource3(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_BARRIER_LAYOUT_COMMON,
            None,
            None,
            None,
            &mut made,
        )
    }
    .map_err(err("sanitize texture"))?;
    made.ok_or_else(|| "no sanitize texture".into())
}

unsafe fn barrier_outputs(list: &ID3D12GraphicsCommandList7, outputs: [Option<&ID3D12Resource>; 2], writing: bool) {
    let (sync_before, sync_after, access_before, access_after, layout_before, layout_after) = if writing {
        (
            D3D12_BARRIER_SYNC_ALL_SHADING | D3D12_BARRIER_SYNC_COPY,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_COPY_SOURCE,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_LAYOUT_COMMON,
            D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
        )
    } else {
        (
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC_ALL_SHADING | D3D12_BARRIER_SYNC_COPY,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_COPY_SOURCE,
            D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
            D3D12_BARRIER_LAYOUT_COMMON,
        )
    };
    let make = |res: &ID3D12Resource| D3D12_TEXTURE_BARRIER {
        SyncBefore: sync_before,
        SyncAfter: sync_after,
        AccessBefore: access_before,
        AccessAfter: access_after,
        LayoutBefore: layout_before,
        LayoutAfter: layout_after,
        // SAFETY: borrowed pointer the barrier never releases.
        pResource: unsafe { std::mem::transmute_copy(res) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    };
    let mut barriers: [D3D12_TEXTURE_BARRIER; 2] = std::array::from_fn(|_| D3D12_TEXTURE_BARRIER::default());
    let mut count = 0usize;
    for res in outputs.into_iter().flatten() {
        barriers[count] = make(res);
        count += 1;
    }
    if count == 0 {
        return;
    }
    let group = [D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: count as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: barriers.as_ptr() },
    }];
    // SAFETY: stack arrays live for the call.
    unsafe { list.Barrier(&group) };
}

type Key = ([u32; 2], DXGI_FORMAT);

struct State {
    device_raw: usize,
    clean: Option<Pass>,
    clean_pair: Option<Pass>,
    slots: [Option<(Key, ID3D12Resource)>; 2],
    retired: Vec<(Instant, ID3D12Resource)>,
    warned: bool,
}

// SAFETY: guarded by `STATE` mutex.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);

impl State {
    fn new(device: &ID3D12Device) -> Self {
        let clean = Pass::new(device, CLEAN_DXIL, 1, 1).ok();
        let clean_pair = Pass::new(device, CLEAN_PAIR_DXIL, 2, 2).ok();
        Self {
            device_raw: device.as_raw() as usize,
            clean,
            clean_pair,
            slots: [None, None],
            retired: Vec::new(),
            warned: false,
        }
    }

    fn slot(&mut self, device: &ID3D12Device, which: usize, key: Key) -> Result<ID3D12Resource, String> {
        let now = Instant::now();
        self.retired.retain(|(since, _)| now.saturating_duration_since(*since) < RETIRE_AFTER);
        if let Some((k, res)) = &self.slots[which]
            && *k == key
        {
            return Ok(res.clone());
        }
        let made = make_uav_texture(device, key.0, key.1)?;
        if let Some((_, old)) = self.slots[which].replace((key, made.clone())) {
            self.retired.push((now, old));
        }
        Ok(made)
    }
}

/// Produces private `COMMON`-layout sanitized copies of `(colour, motion)` in `list`,
/// eliminating `NaN`/`Inf` (and negative HDR colour) before DLSS and before XeSS FG copies motion vectors.
/// Returns `[None, None]` if disabled, unsupported format, or allocation fails (safe fallback to originals).
///
/// # Safety
/// `list` is open; `colour` and `motion` lie at `COMMON` and live until `list` executes.
pub(super) unsafe fn clean(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList7,
    colour: (&Tex, [u32; 2]),
    motion: (&Tex, [u32; 2]),
) -> [Option<ID3D12Resource>; 2] {
    if !enabled() {
        return [None, None];
    }
    let fill = fill_enabled();
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let dev_key = device.as_raw() as usize;
    if guard.as_ref().is_none_or(|s| s.device_raw != dev_key) {
        *guard = Some(State::new(device));
    }
    let Some(state) = guard.as_mut() else { return [None, None] };
    if state.clean_pair.is_none() && state.clean.is_none() {
        if !std::mem::replace(&mut state.warned, true) {
            tracing::warn!("the upscaler: sanitize compute pipelines unavailable; reading raw colour/motion");
        }
        return [None, None];
    }
    let inputs = [colour, motion];
    let mut targets: [Option<(ID3D12Resource, DXGI_FORMAT)>; 2] = [None, None];
    for (i, &(tex, _)) in inputs.iter().enumerate() {
        let Some(fmt) = float_format(tex.format) else { continue };
        let size = [tex.title.width as u32, tex.title.height];
        if size[0] == 0 || size[1] == 0 {
            continue;
        }
        match state.slot(device, i, (size, fmt)) {
            Ok(res) => targets[i] = Some((res, fmt)),
            Err(why) => {
                if !std::mem::replace(&mut state.warned, true) {
                    tracing::warn!("the upscaler: sanitize texture allocation failed ({why}); reading raw");
                }
            }
        }
    }
    let areas = inputs.map(|(t, a)| [a[0].min(t.title.width as u32), a[1].min(t.title.height)]);
    if areas[0].contains(&0) {
        targets[0] = None;
    }
    if areas[1].contains(&0) {
        targets[1] = None;
    }
    let out_refs = targets.each_ref().map(|t| t.as_ref().map(|(r, _)| r));
    if out_refs == [None, None] {
        return [None, None];
    }
    let flags = 1u32 | if fill { 2 } else { 0 };
    // SAFETY: open list; private outputs transition COMMON -> UAV -> COMMON.
    unsafe {
        barrier_outputs(list, out_refs, true);
        if let ([Some((c_out, cf)), Some((m_out, mf))], Some(pass)) = (&targets, &mut state.clean_pair)
            && areas[0] == areas[1]
        {
            let area = areas[0];
            pass.dispatch(
                device,
                list,
                &[area[0], area[1], flags],
                &[(&colour.0.resource, *cf), (&motion.0.resource, *mf)],
                &[(c_out, *cf), (m_out, *mf)],
                area.map(|s| s.div_ceil(8)),
            );
        } else if let Some(pass) = &mut state.clean {
            for (i, slot) in targets.iter().enumerate() {
                let Some((out_res, fmt)) = slot else { continue };
                let area = areas[i];
                let words = [area[0], area[1], if i == 0 { flags } else { 0 }];
                pass.dispatch(
                    device,
                    list,
                    &words,
                    &[(&inputs[i].0.resource, *fmt)],
                    &[(out_res, *fmt)],
                    area.map(|s| s.div_ceil(8)),
                );
            }
        }
        barrier_outputs(list, out_refs, false);
    }
    targets.map(|t| t.map(|(r, _)| r))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::{Gpu, committed};
    use crate::render::textures::Textures;

    fn f32_to_f16(v: f32) -> u16 {
        let bits = v.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xff) as i32;
        let frac = bits & 0x7f_ffff;
        if exp == 0xff {
            return sign | 0x7c00 | if frac != 0 { 0x0200 } else { 0 };
        }
        let unbiased = exp - 127 + 15;
        if unbiased <= 0 {
            return sign;
        }
        if unbiased >= 31 {
            return sign | 0x7c00;
        }
        sign | ((unbiased as u16) << 10) | ((frac >> 13) as u16)
    }

    fn f16_to_f32(h: u16) -> f32 {
        let sign = u32::from(h & 0x8000) << 16;
        let exp = (h >> 10) & 0x1f;
        let frac = u32::from(h & 0x03ff);
        let bits = match exp {
            0 => sign,
            31 => sign | 0x7f80_0000 | (frac << 13),
            e => sign | (u32::from(e as u32 + 127 - 15) << 23) | (frac << 13),
        };
        f32::from_bits(bits)
    }

    #[test]
    fn clean_pair_removes_nan_inf_and_preserves_negative_motion_on_gpu() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).unwrap();
        let shape = |format| [3, 0, 0, 0, 8, 0, 8, 1 | 1 << 16, format, 1, 0, 0, 5, 0u32];
        // format 10 = R16G16B16A16_FLOAT (8 B/px), format 34 = R16G16_FLOAT (4 B/px)
        let colour = textures.of(0x9001, &shape(10)).unwrap();
        let motion = textures.of(0x9002, &shape(34)).unwrap();

        let upload = |dst: &ID3D12Resource, fmt: DXGI_FORMAT, bpp: u32, fill_px: &dyn Fn(u32, u32) -> Vec<u8>| {
            let pitch = 256u32;
            let buf = committed(&gpu.device, D3D12_HEAP_TYPE_UPLOAD, u64::from(pitch * 8), D3D12_RESOURCE_FLAG_NONE);
            unsafe {
                let mut ptr = std::ptr::null_mut();
                buf.Map(0, None, Some(&mut ptr)).unwrap();
                for y in 0..8 {
                    for x in 0..8 {
                        let px = fill_px(x, y);
                        std::ptr::copy_nonoverlapping(px.as_ptr(), ptr.cast::<u8>().add((y * pitch + x * bpp) as usize), px.len());
                    }
                }
                buf.Unmap(0, None);
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(dst),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let from = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&buf),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: fmt, Width: 8, Height: 8, Depth: 1, RowPitch: pitch },
                        },
                    },
                };
                gpu.run(|l| l.CopyTextureRegion(&to, 0, 0, 0, &from, None));
            }
        };

        // Put NaN at (2,2), +Inf at (3,3), negative colour at (4,4), valid colour 2.0 everywhere else.
        upload(&colour.resource, DXGI_FORMAT_R16G16B16A16_FLOAT, 8, &|x, y| {
            let vals = match (x, y) {
                (2, 2) => [f32::NAN, 1.0, 1.0, 1.0],
                (3, 3) => [f32::INFINITY, 1.0, 1.0, 1.0],
                (4, 4) => [-3.0, 0.5, 0.25, 1.0],
                _ => [2.0, 1.0, 0.5, 1.0],
            };
            vals.iter().flat_map(|&v| f32_to_f16(v).to_le_bytes()).collect()
        });
        // Put NaN at (2,2), -Inf at (3,3), valid negative MV (-4.5, 2.25) everywhere else.
        upload(&motion.resource, DXGI_FORMAT_R16G16_FLOAT, 4, &|x, y| {
            let vals = match (x, y) {
                (2, 2) => [f32::NAN, 1.5],
                (3, 3) => [f32::NEG_INFINITY, f32::INFINITY],
                _ => [-4.5, 2.25],
            };
            vals.iter().flat_map(|&v| f32_to_f16(v).to_le_bytes()).collect()
        });

        let mut out = [None, None];
        gpu.run(|list| {
            out = unsafe { clean(&gpu.device, list, (&colour, [8, 8]), (&motion, [8, 8])) };
        });
        let [Some(clean_c), Some(clean_m)] = out else { panic!("sanitize must produce both outputs") };

        let readback = |src: &ID3D12Resource, fmt: DXGI_FORMAT| -> Vec<u8> {
            let pitch = 256u32;
            let dst = committed(&gpu.device, D3D12_HEAP_TYPE_READBACK, u64::from(pitch * 8), D3D12_RESOURCE_FLAG_NONE);
            unsafe {
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&dst),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: fmt, Width: 8, Height: 8, Depth: 1, RowPitch: pitch },
                        },
                    },
                };
                let from = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(src),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                gpu.run(|l| l.CopyTextureRegion(&to, 0, 0, 0, &from, None));
                let mut ptr = std::ptr::null_mut();
                dst.Map(0, None, Some(&mut ptr)).unwrap();
                let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), (pitch * 8) as usize).to_vec();
                dst.Unmap(0, None);
                bytes
            }
        };

        let c_bytes = readback(&clean_c, DXGI_FORMAT_R16G16B16A16_FLOAT);
        let m_bytes = readback(&clean_m, DXGI_FORMAT_R16G16_FLOAT);
        let c_at = |x: usize, y: usize| {
            let off = y * 256 + x * 8;
            [0, 2, 4, 6].map(|k| f16_to_f32(u16::from_le_bytes([c_bytes[off + k], c_bytes[off + k + 1]])))
        };
        let m_at = |x: usize, y: usize| {
            let off = y * 256 + x * 4;
            [0, 2].map(|k| f16_to_f32(u16::from_le_bytes([m_bytes[off + k], m_bytes[off + k + 1]])))
        };

        // Colour: NaN/Inf filled from finite neighbors (~2.0, 1.0, 0.5), negative clamped to 0.0.
        assert!(c_at(2, 2).iter().all(|v| v.is_finite() && *v >= 0.0), "colour(2,2)={:?}", c_at(2, 2));
        assert!((c_at(2, 2)[0] - 2.0).abs() < 0.05, "neighbor fill expected ~2.0, got {:?}", c_at(2, 2));
        assert!(c_at(3, 3).iter().all(|v| v.is_finite() && *v >= 0.0), "colour(3,3)={:?}", c_at(3, 3));
        assert_eq!(c_at(4, 4)[0], 0.0, "negative colour must clamp to 0.0");
        // Motion: NaN/Inf -> 0.0, valid negative MV (-4.5, 2.25) preserved verbatim.
        assert_eq!(m_at(2, 2), [0.0, 1.5]);
        assert_eq!(m_at(3, 3), [0.0, 0.0]);
        assert_eq!(m_at(1, 1), [-4.5, 2.25]);
    }
}
