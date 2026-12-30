//! Times for people: what the kinds of barriers cost on this card (a measurement, not a test of anything).
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::pipelines::tests::compiled;
use super::testgpu::{Gpu, committed};

const EACH: u32 = 400;

fn signature(device: &ID3D12Device) -> ID3D12RootSignature {
    let p = |kind, register| D3D12_ROOT_PARAMETER {
        ParameterType: kind,
        Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: register, RegisterSpace: 0 } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let all = [p(D3D12_ROOT_PARAMETER_TYPE_UAV, 0)];
    let desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: 1, pParameters: all.as_ptr(), ..Default::default() };
    let mut blob: Option<ID3DBlob> = None;
    // SAFETY: the description lives for the call; the blob is read while it is held.
    unsafe {
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
        let blob = blob.unwrap();
        device.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize())).unwrap()
    }
}

fn texture(device: &ID3D12Device, format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> ID3D12Resource {
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 2560,
        Height: 1440,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let mut r: Option<ID3D12Resource> = None;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let device: ID3D12Device10 = windows::core::Interface::cast(device).unwrap();
    // SAFETY: a plain creation.
    unsafe { device.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut r) }.unwrap();
    r.unwrap()
}

type Way = (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT);

/// Several textures in one call, with a barrier for everything or without.
fn some(list: &ID3D12GraphicsCommandList7, from: Way, to: Way, textures: &[ID3D12Resource], global: bool) {
    let g = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_ALL,
        SyncAfter: D3D12_BARRIER_SYNC_ALL,
        AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
        AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
    };
    let of = |t: &ID3D12Resource| D3D12_TEXTURE_BARRIER {
        SyncBefore: from.0,
        SyncAfter: to.0,
        AccessBefore: from.1,
        AccessAfter: to.1,
        LayoutBefore: from.2,
        LayoutAfter: to.2,
        // SAFETY: lent for the call.
        pResource: unsafe { std::mem::transmute_copy(t) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    };
    let these: Vec<_> = textures.iter().map(of).collect();
    let mut groups = Vec::new();
    if global {
        groups.push(D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &g } });
    }
    let (kind, n) = (D3D12_BARRIER_TYPE_TEXTURE, these.len() as u32);
    groups.push(D3D12_BARRIER_GROUP { Type: kind, NumBarriers: n, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: these.as_ptr() } });
    // SAFETY: the descriptions live for the call.
    unsafe { list.Barrier(&groups) };
}

fn all(list: &ID3D12GraphicsCommandList7, from: Way, to: Way, texture: Option<&ID3D12Resource>, global: bool) {
    let g = D3D12_GLOBAL_BARRIER { SyncBefore: from.0, SyncAfter: to.0, AccessBefore: from.1, AccessAfter: to.1 };
    let t = texture.map(|t| D3D12_TEXTURE_BARRIER {
        SyncBefore: from.0,
        SyncAfter: to.0,
        AccessBefore: from.1,
        AccessAfter: to.1,
        LayoutBefore: from.2,
        LayoutAfter: to.2,
        // SAFETY: lent for the call.
        pResource: unsafe { std::mem::transmute_copy(t) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    });
    let mut groups = Vec::new();
    if global {
        groups.push(D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &g } });
    }
    if let Some(t) = &t {
        groups.push(D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: t } });
    }
    // SAFETY: the descriptions live for the call.
    unsafe { list.Barrier(&groups) };
}

#[test]
#[ignore = "a measurement"]
fn what_barriers_cost() {
    let Some(gpu) = Gpu::get() else { return };
    let d = &gpu.device;
    let Some(code) = compiled(
        "cs_6_6",
        "RWStructuredBuffer<uint> o : register(u0); [numthreads(8, 8, 1)] void main(uint3 i : SV_DispatchThreadID) { uint v = i.x * 3 + i.y; [loop] for (uint n = 0; n < 24; n++) v = v * 1664525 + 1013904223; o[(i.x + i.y * 64) & 4095] = v; }",
    ) else {
        return;
    };
    let root = signature(d);
    // SAFETY: plain creations and lists of our own, run to their end; every barrier says what the texture is.
    unsafe {
        let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        let pso: ID3D12PipelineState = d.CreateComputePipelineState(&desc).unwrap();
        std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
        let buffer = committed(d, D3D12_HEAP_TYPE_DEFAULT, 65536, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let written = texture(d, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let target = texture(d, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        let depth = texture(d, DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
        let heap = |kind| -> ID3D12DescriptorHeap { d.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: 1, ..Default::default() }).unwrap() };
        let (rtv, dsv) = (heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV), heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV));
        let (rtv_at, dsv_at) = (rtv.GetCPUDescriptorHandleForHeapStart(), dsv.GetCPUDescriptorHandleForHeapStart());
        d.CreateRenderTargetView(&target, None, rtv_at);
        d.CreateDepthStencilView(&depth, None, dsv_at);
        let mut queries: Option<ID3D12QueryHeap> = None;
        d.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 }, &mut queries).unwrap();
        let queries = queries.unwrap();
        let times = committed(d, D3D12_HEAP_TYPE_DEFAULT, 16, D3D12_RESOURCE_FLAG_NONE);
        let rate = gpu.queue.GetTimestampFrequency().unwrap() as f64;

        use D3D12_BARRIER_ACCESS_COMMON as ANY;
        use D3D12_BARRIER_LAYOUT_COMMON as HOME;
        use D3D12_BARRIER_SYNC_ALL as ALL;
        const CS: D3D12_BARRIER_SYNC = D3D12_BARRIER_SYNC_COMPUTE_SHADING;
        const UAV: D3D12_BARRIER_ACCESS = D3D12_BARRIER_ACCESS_UNORDERED_ACCESS;
        const SRV: D3D12_BARRIER_ACCESS = D3D12_BARRIER_ACCESS_SHADER_RESOURCE;
        let both = D3D12_BARRIER_ACCESS(UAV.0 | SRV.0);
        let most = D3D12_BARRIER_ACCESS(UAV.0 | SRV.0 | D3D12_BARRIER_ACCESS_INDIRECT_ARGUMENT.0 | D3D12_BARRIER_ACCESS_CONSTANT_BUFFER.0);
        let shading = D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_EXECUTE_INDIRECT.0);
        const WRITTEN: D3D12_BARRIER_LAYOUT = D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS;
        const READ: D3D12_BARRIER_LAYOUT = D3D12_BARRIER_LAYOUT_SHADER_RESOURCE;
        let nothing = |_: &ID3D12GraphicsCommandList7| {};
        let six: Vec<ID3D12Resource> = (0..6).map(|_| texture(d, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)).collect();
        let clears = D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW.0);
        const ANYONE: Way = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
        const RT: Way = (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET);
        let z = D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE;
        let zs: Way = (D3D12_BARRIER_SYNC_DEPTH_STENCIL, z, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE);
        let readers: Way = (
            D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_COPY.0),
            D3D12_BARRIER_ACCESS(SRV.0 | D3D12_BARRIER_ACCESS_COPY_SOURCE.0 | D3D12_BARRIER_ACCESS_COPY_DEST.0),
            HOME,
        );
        let ways: Vec<(&str, Box<dyn Fn(&ID3D12GraphicsCommandList7)>)> = vec![
            ("nothing between", Box::new(nothing)),
            ("everything for everything (ours today)", Box::new(|l| all(l, (ALL, ANY, HOME), (ALL, ANY, HOME), None, true))),
            ("compute writes for compute", Box::new(move |l| all(l, (CS, UAV, HOME), (CS, both, HOME), None, true))),
            ("compute writes for compute, all it reads", Box::new(move |l| all(l, (CS, UAV, HOME), (CS, most, HOME), None, true))),
            ("compute writes for all shading and indirect", Box::new(move |l| all(l, (CS, UAV, HOME), (shading, most, HOME), None, true))),
            ("all shading's writes for all shading and indirect", Box::new(move |l| all(l, (D3D12_BARRIER_SYNC_ALL_SHADING, UAV, HOME), (shading, most, HOME), None, true))),
            ("all shading's writes for everything", Box::new(move |l| all(l, (D3D12_BARRIER_SYNC_ALL_SHADING, UAV, HOME), (ALL, ANY, HOME), None, true))),
            ("a legacy barrier for writes", Box::new(|l| {
                let b = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
                l.ResourceBarrier(&[b]);
            })),
            ("a texture written and home again (ours today, two)", Box::new({
                let w = written.clone();
                move |l| {
                    all(l, (ALL, ANY, HOME), (ALL, ANY, WRITTEN), Some(&w), true);
                    all(l, (ALL, ANY, WRITTEN), (ALL, ANY, HOME), Some(&w), true);
                }
            })),
            ("a texture written and read, exactly (two)", Box::new({
                let w = written.clone();
                move |l| {
                    all(l, (CS, SRV, READ), (CS, UAV, WRITTEN), Some(&w), false);
                    all(l, (CS, UAV, WRITTEN), (CS, SRV, READ), Some(&w), false);
                }
            })),
            ("  the same, home for read", Box::new({
                let w = written.clone();
                move |l| {
                    all(l, (CS, SRV, HOME), (CS, UAV, WRITTEN), Some(&w), false);
                    all(l, (CS, UAV, WRITTEN), (CS, SRV, HOME), Some(&w), false);
                }
            })),
            ("  the same, home for read, any access", Box::new({
                let w = written.clone();
                move |l| {
                    all(l, (CS, ANY, HOME), (CS, UAV, WRITTEN), Some(&w), false);
                    all(l, (CS, UAV, WRITTEN), (CS, ANY, HOME), Some(&w), false);
                }
            })),
            ("  the same, exact layouts, waits for everything", Box::new({
                let w = written.clone();
                move |l| {
                    all(l, (ALL, SRV, READ), (ALL, UAV, WRITTEN), Some(&w), false);
                    all(l, (ALL, UAV, WRITTEN), (ALL, SRV, READ), Some(&w), false);
                }
            })),
            ("  the same, exact layouts, any access, everything", Box::new({
                let w = written.clone();
                move |l| {
                    all(l, (ALL, ANY, READ), (ALL, ANY, WRITTEN), Some(&w), false);
                    all(l, (ALL, ANY, WRITTEN), (ALL, ANY, READ), Some(&w), false);
                }
            })),
            ("  the same, direct queue's layouts, all shading", Box::new({
                let w = written.clone();
                let s = D3D12_BARRIER_SYNC_ALL_SHADING;
                let (r, u) = (D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS);
                move |l| {
                    all(l, (s, SRV, r), (s, UAV, u), Some(&w), false);
                    all(l, (s, UAV, u), (s, SRV, r), Some(&w), false);
                }
            })),
            ("  the same, general read, all shading and copies", Box::new({
                let w = written.clone();
                let s = D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_COPY.0);
                let a = D3D12_BARRIER_ACCESS(SRV.0 | D3D12_BARRIER_ACCESS_COPY_SOURCE.0);
                let r = D3D12_BARRIER_LAYOUT_GENERIC_READ;
                move |l| {
                    all(l, (s, a, r), (CS, UAV, WRITTEN), Some(&w), false);
                    all(l, (CS, UAV, WRITTEN), (s, a, r), Some(&w), false);
                }
            })),
            ("a target and home again (ours today, two)", Box::new({
                let t = target.clone();
                move |l| {
                    all(l, (ALL, ANY, HOME), (ALL, ANY, D3D12_BARRIER_LAYOUT_RENDER_TARGET), Some(&t), true);
                    all(l, (ALL, ANY, D3D12_BARRIER_LAYOUT_RENDER_TARGET), (ALL, ANY, HOME), Some(&t), true);
                }
            })),
            ("a target and read, exactly (two)", Box::new({
                let t = target.clone();
                let ps = D3D12_BARRIER_SYNC_PIXEL_SHADING;
                move |l| {
                    all(l, (ps, SRV, READ), (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET), Some(&t), false);
                    all(l, (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET), (ps, SRV, READ), Some(&t), false);
                }
            })),
            ("  the same, home for read", Box::new({
                let t = target.clone();
                let ps = D3D12_BARRIER_SYNC_PIXEL_SHADING;
                const RT: Way = (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET);
                move |l| {
                    all(l, (ps, SRV, HOME), RT, Some(&t), false);
                    all(l, RT, (ps, SRV, HOME), Some(&t), false);
                }
            })),
            ("  the same, home, any access, everything", Box::new({
                let t = target.clone();
                const RT: Way = (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET);
                move |l| {
                    all(l, (ALL, ANY, HOME), RT, Some(&t), false);
                    all(l, RT, (ALL, ANY, HOME), Some(&t), false);
                }
            })),
            ("NEW written: exact there, anyone at home, with the one for everything (two)", Box::new({
                let w = [written.clone()];
                move |l| {
                    some(l, ANYONE, (clears, UAV, WRITTEN), &w, true);
                    some(l, (clears, UAV, WRITTEN), ANYONE, &w, true);
                }
            })),
            ("NEW written: the same without the one for everything", Box::new({
                let w = [written.clone()];
                move |l| {
                    some(l, ANYONE, (clears, UAV, WRITTEN), &w, false);
                    some(l, (clears, UAV, WRITTEN), ANYONE, &w, false);
                }
            })),
            ("NEW written: readers and copies at home, without", Box::new({
                let w = [written.clone()];
                move |l| {
                    some(l, readers, (clears, UAV, WRITTEN), &w, false);
                    some(l, (clears, UAV, WRITTEN), readers, &w, false);
                }
            })),
            ("six targets, ours today (two)", Box::new({
                let t = six.clone();
                move |l| {
                    some(l, ANYONE, (ALL, ANY, D3D12_BARRIER_LAYOUT_RENDER_TARGET), &t, true);
                    some(l, (ALL, ANY, D3D12_BARRIER_LAYOUT_RENDER_TARGET), ANYONE, &t, true);
                }
            })),
            ("NEW six targets, with the one for everything", Box::new({
                let t = six.clone();
                move |l| {
                    some(l, ANYONE, RT, &t, true);
                    some(l, RT, ANYONE, &t, true);
                }
            })),
            ("NEW six targets, without", Box::new({
                let t = six.clone();
                move |l| {
                    some(l, ANYONE, RT, &t, false);
                    some(l, RT, ANYONE, &t, false);
                }
            })),
            ("NEW depth, with the one for everything (two)", Box::new({
                let t = [depth.clone()];
                move |l| {
                    some(l, ANYONE, zs, &t, true);
                    some(l, zs, ANYONE, &t, true);
                }
            })),
            ("NEW depth, without", Box::new({
                let t = [depth.clone()];
                move |l| {
                    some(l, ANYONE, zs, &t, false);
                    some(l, zs, ANYONE, &t, false);
                }
            })),
            ("depth and home again (ours today, two)", Box::new({
                let t = depth.clone();
                move |l| {
                    all(l, (ALL, ANY, HOME), (ALL, ANY, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE), Some(&t), true);
                    all(l, (ALL, ANY, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE), (ALL, ANY, HOME), Some(&t), true);
                }
            })),
        ];
        // The exact ways begin and end in another layout than home.
        let around = |l: &ID3D12GraphicsCommandList7, name: &str, there: bool| {
            let (t, other) = if name.starts_with("a texture written and read") || name.contains("exact layouts") {
                (&written, READ)
            } else if name.contains("direct queue") {
                (&written, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_SHADER_RESOURCE)
            } else if name.contains("general read") {
                (&written, D3D12_BARRIER_LAYOUT_GENERIC_READ)
            } else if name.starts_with("a target and read") {
                (&target, READ)
            } else {
                return;
            };
            let (from, to) = if there { (HOME, other) } else { (other, HOME) };
            all(l, (ALL, ANY, from), (ALL, ANY, to), Some(t), false);
        };
        for (what, groups) in [("one small group each", [1u32, 1]), ("64x64 groups each", [64, 64])] {
            println!("{EACH} dispatches of {what}:");
            let mut bare = 0.0;
            for (name, way) in &ways {
                let mut least = f64::MAX;
                for _ in 0..5 {
                    gpu.run(|l| {
                        around(l, name, true);
                        l.SetComputeRootSignature(&root);
                        l.SetPipelineState(&pso);
                        l.SetComputeRootUnorderedAccessView(0, buffer.GetGPUVirtualAddress());
                        all(l, (ALL, ANY, HOME), (ALL, ANY, HOME), None, true);
                        l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                        for _ in 0..EACH {
                            way(l);
                            l.Dispatch(groups[0], groups[1], 1);
                        }
                        l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                        around(l, name, false);
                        l.ResolveQueryData(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &times, 0);
                    });
                    let t: Vec<u64> = gpu.read_buffer(&times, 0, 16).chunks(8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).collect();
                    least = least.min((t[1] - t[0]) as f64 / rate * 1e6 / f64::from(EACH));
                }
                if bare == 0.0 {
                    bare = least;
                }
                println!("  {least:7.2} us ({:+6.2})  {name}", least - bare);
            }
        }
    }
    let said = gpu.complaints();
    println!("{} complaints{}", said.len(), said.first().map_or(String::new(), |s| format!(": {s}")));
}

/// What is behind something else the card refuses in whole tiles, as long as it still knows the greatest depth of each. Whether it still does after
/// what our lists do with a depth texture: time for layers that are all behind what was drawn first.
#[test]
#[ignore = "a measurement"]
fn whether_a_new_list_still_refuses_by_tiles() {
    let Some(gpu) = Gpu::get() else { return };
    let d = &gpu.device;
    let vs = "cbuffer c : register(b0) { float z; } float4 main(uint i : SV_VertexID) : SV_Position { float2 p = float2((i << 1) & 2, i & 2); return float4(p * float2(2, -2) + float2(-1, 1), z, 1); }";
    let ps = "float4 main(float4 p : SV_Position) : SV_Target { float v = p.x; [loop] for (uint n = 0; n < 16; n++) v = sin(v) + p.y; return v; }";
    let (Some(vs), Some(ps)) = (compiled("vs_6_6", vs), compiled("ps_6_6", ps)) else { return };
    const LAYERS: u32 = 300;
    const SIZE: (u32, u32) = (1706, 960);
    const HOME: Way = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
    const WRITES: Way = (D3D12_BARRIER_SYNC_DEPTH_STENCIL, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE);
    const READS: Way = (D3D12_BARRIER_SYNC_DEPTH_STENCIL, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ, D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_READ);
    const TARGET: Way = (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET);
    /// What happens between the first draw and the layers behind it.
    #[derive(Clone, Copy, PartialEq)]
    enum Between {
        Nothing,
        Home,
        Reads,
        OtherDepth,
        List,
        ListHome,
        CallHome,
        /// Not between: the first is drawn while the test goes the other way round, which is said to switch the tiles off.
        Turned,
        /// Not between: the layers are in front, and all of them are drawn (what it costs without any refusal).
        InFront,
    }
    use Between::*;
    // SAFETY: plain creations and lists of our own, run to their end; every barrier says what the texture is.
    unsafe {
        let p = [D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 { Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 1 } },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        }];
        let desc = D3D12_ROOT_SIGNATURE_DESC { NumParameters: 1, pParameters: p.as_ptr(), ..Default::default() };
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
        let blob = blob.unwrap();
        let root: ID3D12RootSignature = d.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize())).unwrap();
        let mut state = |test: D3D12_COMPARISON_FUNC| -> ID3D12PipelineState {
            let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs.as_ptr().cast(), BytecodeLength: vs.len() },
                PS: D3D12_SHADER_BYTECODE { pShaderBytecode: ps.as_ptr().cast(), BytecodeLength: ps.len() },
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, DepthClipEnable: true.into(), ..Default::default() },
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC { DepthEnable: true.into(), DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL, DepthFunc: test, ..Default::default() },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                DSVFormat: DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            desc.RTVFormats[0] = DXGI_FORMAT_R16G16B16A16_FLOAT;
            desc.BlendState.RenderTarget[0].RenderTargetWriteMask = 15;
            let s = d.CreateGraphicsPipelineState(&desc).unwrap();
            std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
            s
        };
        let (greater, always) = (state(D3D12_COMPARISON_FUNC_GREATER), state(D3D12_COMPARISON_FUNC_LESS));
        let target = texture(d, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
        let depths = [0, 1].map(|_| texture(d, DXGI_FORMAT_R32G8X24_TYPELESS, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL));
        let heap = |kind, n| -> ID3D12DescriptorHeap { d.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: n, ..Default::default() }).unwrap() };
        let (rtv, dsv) = (heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV, 1), heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV, 2));
        let rtv_at = rtv.GetCPUDescriptorHandleForHeapStart();
        let step = d.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV) as usize;
        let dsv_at = [0, 1].map(|k| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: dsv.GetCPUDescriptorHandleForHeapStart().ptr + k * step });
        d.CreateRenderTargetView(&target, None, rtv_at);
        for (depth, at) in depths.iter().zip(dsv_at) {
            d.CreateDepthStencilView(depth, Some(&D3D12_DEPTH_STENCIL_VIEW_DESC { Format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT, ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2D, ..Default::default() }), at);
        }
        let mut queries: Option<ID3D12QueryHeap> = None;
        d.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 2, NodeMask: 0 }, &mut queries).unwrap();
        let queries = queries.unwrap();
        let times = committed(d, D3D12_HEAP_TYPE_DEFAULT, 16, D3D12_RESOURCE_FLAG_NONE);
        let rate = gpu.queue.GetTimestampFrequency().unwrap() as f64;
        let new_list = || -> (ID3D12CommandAllocator, ID3D12GraphicsCommandList7) {
            let a: ID3D12CommandAllocator = d.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let l: ID3D12GraphicsCommandList = d.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &a, None).unwrap();
            (a, windows::core::Interface::cast(&l).unwrap())
        };
        let begins = |l: &ID3D12GraphicsCommandList7, pso: &ID3D12PipelineState| {
            l.SetGraphicsRootSignature(&root);
            l.SetPipelineState(pso);
            l.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            l.RSSetViewports(&[D3D12_VIEWPORT { Width: SIZE.0 as f32, Height: SIZE.1 as f32, MaxDepth: 1.0, ..Default::default() }]);
            l.RSSetScissorRects(&[windows::Win32::Foundation::RECT { left: 0, top: 0, right: SIZE.0 as i32, bottom: SIZE.1 as i32 }]);
            l.OMSetRenderTargets(1, Some(&rtv_at), false, Some(&dsv_at[0]));
        };
        let layer = |l: &ID3D12GraphicsCommandList7, z: f32| {
            l.SetGraphicsRoot32BitConstant(0, z.to_bits(), 0);
            l.DrawInstanced(3, 1, 0, 0);
        };
        println!("{LAYERS} layers of {}x{} behind one that is there:", SIZE.0, SIZE.1);
        for (name, between) in [
            ("nothing between", Nothing),
            ("nothing between, again", Nothing),
            ("home and back in the same list", Home),
            ("only read and back in the same list", Reads),
            ("another depth texture set for a draw", OtherDepth),
            ("a new list, the texture as it was", List),
            ("a new list, home and back (ours today)", ListHome),
            ("a new call, home and back", CallHome),
            ("the first drawn with the test the other way round", Turned),
            ("nothing refused: all in front of one another", InFront),
        ] {
            let mut all_times = Vec::new();
            for _ in 0..7 {
                let (a, first) = new_list();
                let (b, second) = new_list();
                let one = matches!(between, Nothing | Home | Reads | OtherDepth | Turned | InFront);
                all(&first, HOME, TARGET, Some(&target), false);
                some(&first, HOME, WRITES, &depths, false);
                let clear = if between == Turned { 1.0 } else { 0.0 };
                for at in dsv_at {
                    first.ClearDepthStencilView(at, D3D12_CLEAR_FLAG_DEPTH | D3D12_CLEAR_FLAG_STENCIL, clear, 0, None);
                }
                begins(&first, if between == Turned { &always } else { &greater });
                layer(&first, if between == InFront { 0.001 } else { 0.9 });
                match between {
                    Home | ListHome | CallHome => some(&first, WRITES, HOME, &depths[..1], false),
                    Reads => some(&first, WRITES, READS, &depths[..1], false),
                    OtherDepth => {
                        first.OMSetRenderTargets(1, Some(&rtv_at), false, Some(&dsv_at[1]));
                        layer(&first, 0.5);
                        first.OMSetRenderTargets(1, Some(&rtv_at), false, Some(&dsv_at[0]));
                    }
                    _ => {}
                }
                let l = if one { &first } else { &second };
                match between {
                    Home | ListHome | CallHome => some(l, HOME, WRITES, &depths[..1], false),
                    Reads => some(l, READS, WRITES, &depths[..1], false),
                    _ => {}
                }
                begins(l, &greater);
                l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0);
                for k in 0..LAYERS {
                    layer(l, if between == InFront { 0.002 + k as f32 / 400.0 } else { 0.5 - k as f32 / 1000.0 });
                }
                l.EndQuery(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 1);
                some(l, WRITES, HOME, &depths, false);
                all(l, TARGET, HOME, Some(&target), false);
                l.ResolveQueryData(&queries, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &times, 0);
                first.Close().unwrap();
                second.Close().unwrap();
                let list = |l: &ID3D12GraphicsCommandList7| -> Option<ID3D12CommandList> { Some(windows::core::Interface::cast(l).unwrap()) };
                match between {
                    List | ListHome => gpu.queue.ExecuteCommandLists(&[list(&first), list(&second)]),
                    CallHome => {
                        gpu.queue.ExecuteCommandLists(&[list(&first)]);
                        gpu.queue.ExecuteCommandLists(&[list(&second)]);
                    }
                    _ => gpu.queue.ExecuteCommandLists(&[list(&first)]),
                }
                // (Waits for all of it.)
                let t: Vec<u64> = gpu.read_buffer(&times, 0, 16).chunks(8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).collect();
                all_times.push((t[1] - t[0]) as f64 / rate * 1e6 / f64::from(LAYERS));
                drop((a, b));
            }
            all_times.sort_by(f64::total_cmp);
            println!("  {:7.2} us a layer (middle {:7.2})  {name}", all_times[0], all_times[3]);
        }
    }
    let said = gpu.complaints();
    println!("{} complaints{}", said.len(), said.first().map_or(String::new(), |s| format!(": {s}")));
}
