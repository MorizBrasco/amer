// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp, Darner (TrustNo1), and AURA contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! AURA: lone bright pixels taken out of the picture FSR upscales (`LARP_FIREFLY`).
//!
//! Without hardware ray tracing the title's light near a window is noisy: indoors by day the
//! outdoors behind the glass is hundreds of times brighter than the room, and the noisy passes
//! (the screen probes, the stand-in's dithered points, `crate::ambient`) leave single pixels of
//! it along every pane. FSR takes each as detail and keeps it: white grains on the panes and
//! the frames, gone at night, when the outdoors is dark. Before each FSR dispatch a pass of ours
//! copies the title's colour to a texture of ours, each pixel held to a multiple of the
//! brightest of its eight neighbours, and FSR reads that copy. The title's colour is not
//! written. An edge keeps its bright side (a bright pixel there has bright neighbours); a lone
//! grain has none. A lone dark pixel is lifted to half its darkest neighbour in the same way.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::barriers::{ACCESS_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS};
use crate::host::HostList;

const GROUP_DIM: u32 = 8;
/// Views in our heap, as a ring: a pass writes two, which last until its list has run.
const VIEWS: u32 = 64;
const FIRST: [u32; 6] = [0; 6];

#[repr(C)]
#[derive(Clone, Copy)]
struct Params {
    width: u32,
    height: u32,
    most: f32,
    _pad: u32,
}
const CONSTANTS: u32 = (size_of::<Params>() / 4) as u32;

const SOURCE: &str = r#"
Texture2D<float4> src : register(t0);
RWTexture2D<float4> dst : register(u0);
cbuffer P : register(b0) { uint width; uint height; float most; uint pad; };
#define RS "RootConstants(num32BitConstants=4, b0), DescriptorTable(SRV(t0), UAV(u0))"
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);
// AURA: told by its bits (the compiler may take `isnan` for false), and held to what half floats
// hold: one such pixel stays in FSR's history and spreads.
float3 sound(float3 c) { return any((asuint(c) & 0x7f800000u) == 0x7f800000u) ? 0.0 : clamp(c, 0.0, 65504.0); }
float bright(int2 q) {
    float3 c = src.Load(int3(clamp(q, int2(0, 0), int2(width, height) - 1), 0)).rgb;
    return dot(sound(c), LUMA);
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) return;
    int2 p = int2(id.xy);
    float4 c = src.Load(int3(p, 0));
    float3 rgb = sound(c.rgb);
    float around = 0.0;
    float darkest = 1e30;
    [unroll] for (int y = -1; y <= 1; y++) {
        [unroll] for (int x = -1; x <= 1; x++) {
            if (x == 0 && y == 0) continue;
            float b = bright(p + int2(x, y));
            around = max(around, b);
            darkest = min(darkest, b);
        }
    }
    float own = dot(rgb, LUMA);
    float cap = max(around * most, 1e-5);
    if (own > cap) rgb *= cap / own;
    // And a lone dark one, the dots of a black outline: at least half its darkest neighbour. A
    // line keeps its dark (it has dark neighbours).
    if (own < 0.5 * darkest) rgb += 0.5 * darkest - own;
    dst[p] = float4(rgb, sound(c.aaa).x);
}
"#;

/// `LARP_FIREFLY=<multiple>` (unset: 2; `0`: off): a pixel keeps at most this multiple of
/// the brightness of its brightest neighbour.
pub(crate) fn most() -> f32 {
    static MOST: OnceLock<f32> = OnceLock::new();
    *MOST.get_or_init(|| {
        let v = std::env::var("LARP_FIREFLY").ok().and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(2.0);
        let v = if v.is_finite() && v > 0.0 { v.max(1.0) } else { 0.0 };
        if v > 0.0 {
            tracing::info!(most = v, "FSR's input: lone bright pixels held to a multiple of their neighbours (LARP_FIREFLY)");
        }
        v
    })
}

static GIVEN_UP: OnceLock<String> = OnceLock::new();
static PASSES: AtomicU64 = AtomicU64::new(0);

fn give_up(why: String) {
    if GIVEN_UP.set(why.clone()).is_ok() {
        tracing::warn!(%why, "FSR's input: the lone bright pixels pass is left out for the run");
    }
}

struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    copy: Mutex<Option<ID3D12Resource>>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| Pass::new(device).map_err(|e| give_up(format!("its heap or pipeline ({e})"))).ok()).as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        use windows::core::s;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let code = crate::host::compile(SOURCE, s!("main"), s!("cs_5_1"))?;
        // SAFETY: plain creations from the live code.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &code)?;
            let pipeline = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                pipeline,
                copy: Mutex::new(None),
            })
        }
    }

    /// Our texture of the colour's size, in a format shaders can store to (the colour's, or
    /// RGBA16F), made in the unordered access layout.
    fn copy(&self, device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC) -> Option<ID3D12Resource> {
        let format = if storable(device, desc.Format) { desc.Format } else { DXGI_FORMAT_R16G16B16A16_FLOAT };
        let mut copy = self.copy.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = copy.as_ref() {
            // SAFETY: a live resource.
            let d = unsafe { c.GetDesc() };
            if (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, format) {
                return Some(c.clone());
            }
        }
        let made_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: desc.Width,
            Height: desc.Height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a texture.
        let result = unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &made_desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None, &mut made)
        };
        let made = match (result, made) {
            (Ok(()), Some(t)) => t,
            (result, _) => {
                give_up(format!("its texture ({}x{}, format {}: {result:?})", desc.Width, desc.Height, format.0));
                return None;
            }
        };
        crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &made);
        tracing::info!(size = format_args!("{}x{}", desc.Width, desc.Height), format = format.0, "FSR's input: the lone bright pixels pass's texture made");
        *copy = Some(made.clone());
        Some(made)
    }
}

fn storable(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    asked.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0 != 0
        && support.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0 != 0
}

/// Whether a colour of this format can be read by our view (a typed, non-typeless format).
fn readable(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_R16G16B16A16_FLOAT
            | DXGI_FORMAT_R11G11B10_FLOAT
            | DXGI_FORMAT_R32G32B32A32_FLOAT
            | DXGI_FORMAT_R10G10B10A2_UNORM
            | DXGI_FORMAT_R8G8B8A8_UNORM
            | DXGI_FORMAT_B8G8R8A8_UNORM
            | DXGI_FORMAT_R9G9B9E5_SHAREDEXP
    )
}

/// What FSR reads in place of `color` (in a shader resource layout, kept on the list), and the
/// barrier that returns it to ours after the dispatch; `None`: FSR reads `color` as before.
/// `color` must be readable by compute shaders as it stands (as FSR needs it).
pub(crate) fn before(list: &HostList, state: &mut crate::draw::State, color: &ID3D12Resource) -> Option<(ID3D12Resource, crate::barriers::Texture)> {
    let most = most();
    if most <= 0.0 || GIVEN_UP.get().is_some() || false {
        return None;
    }
    let host = crate::host::host()?;
    let pass = pass(&host.device)?;
    // SAFETY: a live resource.
    let desc = unsafe { color.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1 {
        give_up(format!("the colour is no plain 2D texture ({desc:?})"));
        return None;
    }
    if !readable(desc.Format) {
        give_up(format!("the colour's format {} is not one the pass reads", desc.Format.0));
        return None;
    }
    let copy = pass.copy(&host.device, &desc)?;
    // SAFETY: a live resource.
    let copy_desc = unsafe { copy.GetDesc() };
    let (width, height) = (desc.Width as u32, desc.Height);
    let params = Params { width, height, most, _pad: 0 };
    let slot = pass.next.fetch_add(1, Relaxed) % (VIEWS / 2) * 2;
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((slot + at) * pass.step) as usize };
    let read = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: desc.Format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let write = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: copy_desc.Format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    };
    let [to_read, back] = crate::barriers::around(&copy, FIRST, LAYOUT_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE);
    crate::cardzones::own(list, "layer: lone bright pixels out of FSR's input");
    let l = &list.list;
    // SAFETY: an open list; slots of our heap; `copy` kept alive on the list and `color` live;
    // our heap, root signature and pipeline live for the process.
    unsafe {
        host.device.CreateShaderResourceView(color, Some(&read), cpu(0));
        crate::shows::wrote(cpu(0), Some(color), "as the lone bright pixels pass's view of FSR's colour");
        host.device.CreateUnorderedAccessView(&copy, None::<&ID3D12Resource>, Some(&write), cpu(1));
        crate::shows::wrote(cpu(1), Some(&copy), "as the lone bright pixels pass's texture");
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(&pass.pipeline);
        l.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const params).cast(), 0);
        l.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) });
        l.Dispatch(width.div_ceil(GROUP_DIM), height.div_ceil(GROUP_DIM), 1);
        crate::barriers::record_textures(l, &[to_read]);
    }
    list.keep(&copy);
    state.after_foreign(list);
    PASSES.fetch_add(1, Relaxed);
    Some((copy, back))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_pass_compiles() {
        use windows::core::s;
        let code = crate::host::compile(super::SOURCE, s!("main"), s!("cs_5_1")).expect("compiles");
        assert!(code.len() > 64);
    }
}
