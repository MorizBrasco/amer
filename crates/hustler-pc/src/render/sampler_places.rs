//! Samplers in programs, and the places the driver gives them (`docs/PC_RENDER.md`, "Samplers in programs").
//!
//! NVIDIA's driver has a table of all different ones, in the order it hears of them, which is when a root signature with one is made. What it compiles
//! has their places in that table in it, and what it compiled is kept from run to run ([`super::compiled`]). In a run with another order such a
//! pipeline reads through other samplers, and nobody says so: a table of colours was read without mixing, and faces had blotches. So a device hears of
//! all that the game's programs have before anything else is made with it, always in the order of [`ORDER`], and they stay ([`take`]).
//!
//! Somebody else may have been first all the same (an overlay, a mod). So programs are kept with the others that read through every sampler of the list,
//! and one of them has to read what it should before any kept pipeline is used ([`hold`]).
//!
//! Each of them is asked once. One that had read wrongly in two starts read what it should in the third, on an RTX 5080 (12-24), while those nobody had
//! touched in between still read wrongly. (Most likely the driver finishes a program in files of its own, where the places are right, and takes it from there
//! later.) So it would say yes for all, and be the only one that is right.
use std::mem::ManuallyDrop;
use std::path::Path;

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::bindings::StaticSampler;
use crate::d3d::err;

/// The parts of a [`StaticSampler`] one after the other, the decimals as their words.
type Words = [u32; 10];

/// New ones come at the end, and none ever moves: what is on players' disks was compiled with these places.
const ORDER: [Words; 27] = [
    [0x15, 3, 3, 3, 0, 1, 1, 0, 0, TWELVE],
    [0x15, 1, 1, 1, 0, 1, 1, 0, 0, TWELVE],
    [0x00, 3, 3, 3, 0, 1, 1, 0, 0, TWELVE],
    [0x14, 3, 3, 3, 0, 1, 1, 0, 0, TWELVE],
    [0x95, 4, 4, 3, 0, 1, 4, 2, 0, TWELVE],
    [0x15, 4, 4, 3, 0, 1, 1, 2, 0, TWELVE],
    [0x15, 4, 4, 4, 0, 1, 1, 0, 0, TWELVE],
    [0x00, 1, 1, 1, 0, 1, 1, 0, 0, TWELVE],
    [0x95, 3, 3, 3, 0, 1, 4, 0, 0, TWELVE],
    [0x14, 1, 1, 1, 0, 1, 1, 0, 0, TWELVE],
    [0x55, 1, 1, 1, 0, 4, 1, 0, 0, TWELVE],
    [0x00, 4, 4, 4, 0, 1, 1, 0, 0, TWELVE],
    [0x15, 3, 1, 1, 0, 1, 1, 0, 0, TWELVE],
    [0x14, 1, 1, 4, 0, 1, 1, 0, 0, TWELVE],
    [0x55, 4, 4, 4, 0, 4, 1, 0, 0, TWELVE],
    [0x14, 4, 4, 4, 0, 1, 1, 0, 0, TWELVE],
    [0x55, 3, 3, 3, 0, 4, 1, 0, 0, TWELVE],
    [0x55, 3, 3, 3, 0, 8, 1, 0, 0, TWELVE],
    [0x55, 1, 1, 1, 0xbfc0_0000, 2, 1, 0, 0, TWELVE],
    [0x15, 4, 4, 4, 0, 1, 1, 2, 0, TWELVE],
    [0x15, 1, 1, 1, 0xbf00_0000, 1, 1, 0, 0, TWELVE],
    [0x15, 3, 4, 1, 0, 1, 1, 0, 0, TWELVE],
    [0x15, 4, 4, 1, 0, 1, 1, 0, 0, TWELVE],
    [0x00, 4, 4, 1, 0, 1, 1, 0, 0, TWELVE],
    [0x15, 3, 3, 1, 0, 1, 1, 0, 0, TWELVE],
    [0x15, 2, 2, 2, 0, 1, 1, 0, 0, TWELVE],
    [0x00, 3, 3, 1, 0, 1, 1, 0, 0, TWELVE],
];
/// 12.0
const TWELVE: u32 = 0x4140_0000;
/// What each of them reads between the two texels 0 and 1 of the first row, at the upper edge, of a texture whose second row is 1 and 1. (One texel: 1.
/// Mixed: a half, and that with what is past the edge: itself, black, white or the second row.)
const READS: [f32; 27] = [
    0.5, 0.75, 1.0, 0.5, 0.75, 0.75, 0.25, 1.0, 0.5, 0.75, 0.75, 1.0, 0.75, 0.75, 0.25, 0.25, 0.5, 0.5, 0.75, 0.75, 0.75, 0.25, 0.25, 1.0, 0.5, 0.5, 1.0,
];
const PROBE: &[u8] = include_bytes!("../../shaders/sampler_places.dxil");
/// The programs that are kept and were not asked yet. (The first version kept one, without the tag and its length.)
pub(super) const FILE: &str = "places.bin";
const TAG: &[u8; 8] = b"HPCPLAC2";
/// So many of them there are after a run that had the right places. (One that had others can make none. The game asks one, and so may the process that
/// compiles before play; after the second such start of the game all begins anew.)
const READY: usize = 6;

fn words(s: &StaticSampler) -> Words {
    let [u, v, w] = s.address;
    [s.filter, u, v, w, s.lod_bias.to_bits(), s.max_anisotropy, s.comparison, s.border, s.min_lod.to_bits(), s.max_lod.to_bits()]
}

/// Whether each of these has its place in every run. What has another one is of no use on disk.
pub(super) fn lasting(samplers: &[StaticSampler]) -> bool {
    samplers.iter().all(|s| ORDER.contains(&words(s)))
}

/// A root signature with these samplers, a texture (`t0`, in a table) and a buffer to write (`u0`). (`number`: with another one it is another
/// signature to the driver.)
fn signature(device: &ID3D12Device, samplers: &[Words], number: u32) -> Result<ID3D12RootSignature, String> {
    let described: Vec<_> = samplers
        .iter()
        .zip(0..)
        .map(|(&[filter, u, v, w, bias, samples, comparison, border, least, most], register)| D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER(filter as i32),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(u as i32),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(v as i32),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(w as i32),
            MipLODBias: f32::from_bits(bias),
            MaxAnisotropy: samples,
            ComparisonFunc: D3D12_COMPARISON_FUNC(comparison as i32),
            BorderColor: D3D12_STATIC_BORDER_COLOR(border as i32),
            MinLOD: f32::from_bits(least),
            MaxLOD: f32::from_bits(most),
            ShaderRegister: register,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        })
        .collect();
    let texture = D3D12_DESCRIPTOR_RANGE1 { RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV, NumDescriptors: 1, ..Default::default() };
    let parameters = [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 1, pDescriptorRanges: &texture } },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 { ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV, ..Default::default() },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                // (The highest spaces are Windows' own.)
                Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 1, RegisterSpace: number & 0x7fff_ffff, Num32BitValues: 1 },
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
                NumStaticSamplers: described.len() as u32,
                pStaticSamplers: described.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    let what = "a root signature with samplers";
    // SAFETY: all the description points at lives through the call; the blob is read within its size.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).map_err(err(what))?;
        let blob = blob.ok_or("a root signature of no bytes")?;
        device.CreateRootSignature(0, std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())).map_err(err(what))
    }
}

/// Every sampler of the list takes its place, for a device nothing was made with yet. They have it for as long as what comes back is there.
pub(super) fn take(device: &ID3D12Device) -> Result<Vec<ID3D12RootSignature>, String> {
    ORDER.iter().map(|&w| signature(device, &[w], 0)).collect()
}

/// The program that reads through every sampler of the list, with what the driver made of it before, if that is known.
fn probe(device: &ID3D12Device, number: u32, before: &[u8]) -> Result<(ID3D12RootSignature, ID3D12PipelineState), String> {
    let signature = signature(device, &ORDER, number)?;
    let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: ManuallyDrop::new(Some(signature.clone())),
        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: PROBE.as_ptr().cast(), BytecodeLength: PROBE.len() },
        ..Default::default()
    };
    if !before.is_empty() {
        desc.CachedPSO = D3D12_CACHED_PIPELINE_STATE { pCachedBlob: before.as_ptr().cast(), CachedBlobSizeInBytes: before.len() };
    }
    // SAFETY: a description that lives for the call.
    let made = unsafe { device.CreateComputePipelineState(&desc) };
    // SAFETY: the reference taken above, given back once.
    unsafe { ManuallyDrop::drop(&mut desc.pRootSignature) };
    made.map(|state| (signature, state)).map_err(err("a pipeline that reads through samplers"))
}

/// Memory for the program: for the processor to write, for it to read, or the card's own.
fn memory(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) }.map_err(err("memory for reading through samplers"))?;
    made.ok_or_else(|| "no memory for reading through samplers".to_owned())
}

/// What the program reads.
fn read(device: &ID3D12Device, queue: &ID3D12CommandQueue, signature: &ID3D12RootSignature, state: &ID3D12PipelineState) -> Result<[f32; 27], String> {
    const PITCH: u32 = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT;
    let what = "reading through samplers";
    let bytes = |width: u64, flags| D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: width,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let plane = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 2,
        Height: 2,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_R32_FLOAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    let size = size_of_val(&READS) as u64;
    let rows = memory(device, D3D12_HEAP_TYPE_UPLOAD, &bytes(2 * u64::from(PITCH), D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_GENERIC_READ)?;
    let texture = memory(device, D3D12_HEAP_TYPE_DEFAULT, &plane, D3D12_RESOURCE_STATE_COPY_DEST)?;
    let (unordered, common) = (D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
    let written = memory(device, D3D12_HEAP_TYPE_DEFAULT, &bytes(size, unordered), common)?;
    let back = memory(device, D3D12_HEAP_TYPE_READBACK, &bytes(size, D3D12_RESOURCE_FLAG_NONE), D3D12_RESOURCE_STATE_COPY_DEST)?;
    let turned = |of: &ID3D12Resource, before, after| D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer the barrier never releases.
                pResource: unsafe { std::mem::transmute_copy(of) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
        ..Default::default()
    };
    // SAFETY: plain creations; writes and reads within the buffers; one list, run to its end before anything of it goes.
    unsafe {
        let mut at = std::ptr::null_mut();
        rows.Map(0, None, Some(&mut at)).map_err(err(what))?;
        at.cast::<[f32; 2]>().write_unaligned([0.0, 1.0]);
        at.byte_add(PITCH as usize).cast::<[f32; 2]>().write_unaligned([1.0, 1.0]);
        rows.Unmap(0, None);
        let heap = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: 1,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            ..Default::default()
        };
        let view: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&heap).map_err(err(what))?;
        device.CreateShaderResourceView(&texture, None, view.GetCPUDescriptorHandleForHeapStart());
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err(what))?;
        let l: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, state).map_err(err(what))?;
        let place = |of: &ID3D12Resource, kind, what| D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(of), Type: kind, Anonymous: what };
        let laid = D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32_FLOAT, Width: 2, Height: 2, Depth: 1, RowPitch: PITCH };
        let laid = D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: laid } };
        let whole = D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 };
        let from = place(&rows, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, laid);
        l.CopyTextureRegion(&place(&texture, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, whole), 0, 0, 0, &from, None);
        l.ResourceBarrier(&[turned(&texture, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
        l.SetDescriptorHeaps(&[Some(view.clone())]);
        l.SetComputeRootSignature(signature);
        l.SetComputeRootDescriptorTable(0, view.GetGPUDescriptorHandleForHeapStart());
        l.SetComputeRootUnorderedAccessView(1, written.GetGPUVirtualAddress());
        l.Dispatch(1, 1, 1);
        l.ResourceBarrier(&[turned(&written, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        l.CopyBufferRegion(&back, 0, &written, 0, size);
        l.Close().map_err(err(what))?;
        queue.ExecuteCommandLists(&[Some(l.cast().map_err(err(what))?)]);
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err(what))?;
        queue.Signal(&fence, 1).map_err(err(what))?;
        // (Without an event the call itself waits.)
        fence.SetEventOnCompletion(1, Default::default()).map_err(err(what))?;
        device.GetDeviceRemovedReason().map_err(err(what))?;
        back.Map(0, None, Some(&mut at)).map_err(err(what))?;
        let read = at.cast::<[f32; 27]>().read_unaligned();
        back.Unmap(0, None);
        Ok(read)
    }
}

/// A program that is kept: its number, and what the driver made of it.
type Kept = (u32, Vec<u8>);

/// Those in a file. (One that was cut short has those before that.)
fn programs(mut file: &[u8]) -> Vec<Kept> {
    let first_version = !file.starts_with(TAG);
    let mut all = Vec::new();
    if first_version {
        all.extend(file.split_first_chunk().filter(|(_, blob)| !blob.is_empty()).map(|(number, blob)| (u32::from_le_bytes(*number), blob.to_vec())));
        return all;
    }
    file = &file[TAG.len()..];
    while let Some((&[a, b, c, d, e, f, g, h], rest)) = file.split_first_chunk::<8>() {
        let Some((blob, rest)) = rest.split_at_checked(u32::from_le_bytes([e, f, g, h]) as usize) else { break };
        all.push((u32::from_le_bytes([a, b, c, d]), blob.to_vec()));
        file = rest;
    }
    all
}

fn file_of(all: &[Kept]) -> Vec<u8> {
    let each = |(number, blob): &Kept| [&number.to_le_bytes()[..], &(blob.len() as u32).to_le_bytes(), blob].concat();
    [TAG.to_vec(), all.iter().flat_map(each).collect()].concat()
}

/// Asks one of the programs in a file how many samplers would be others, and says what the file is to have then: not that one any more, and as many new ones
/// as are missing if it said none. `ask`: `None` if the driver refuses it. `make`: a new one (`true`: nothing vouches for this run but itself).
fn next(file: &[u8], ask: &mut dyn FnMut(&Kept) -> Result<Option<usize>, String>, make: &mut dyn FnMut(bool) -> Result<Kept, String>) -> Result<(usize, Vec<Kept>), String> {
    if file == TAG {
        // All of them were asked, and the last ones said no.
        return Ok((ORDER.len(), Vec::new()));
    }
    let mut left = programs(file).into_iter();
    let mut said = None;
    // (Refused: by another driver, and then the others begin anew, too.)
    while said.is_none()
        && let Some(one) = left.next()
    {
        said = ask(&one)?;
    }
    let (others, mut ready) = (said.unwrap_or(0), left.collect::<Vec<_>>());
    while others == 0 && ready.len() < READY {
        ready.push(make(said.is_none() && ready.is_empty())?);
    }
    Ok((others, ready))
}

/// How many samplers of the list would be others in this run for what was compiled in the runs before: a program in `folder` nobody has asked yet says so.
/// The first run there compiles some, and every run with the same places as many as were asked. With any, or with an error, nothing that is kept there may
/// be used now.
pub(super) fn hold(device: &ID3D12Device, queue: &ID3D12CommandQueue, folder: &Path) -> Result<usize, String> {
    let path = folder.join(FILE);
    let wrong = |(signature, state): &(ID3D12RootSignature, ID3D12PipelineState)| {
        let read = read(device, queue, signature, state)?;
        Ok::<_, String>((read.iter().zip(&READS).filter(|(a, b)| a != b).count(), read))
    };
    let mut ask = |(number, blob): &Kept| probe(device, *number, blob).ok().map(|made| wrong(&made).map(|(n, _)| n)).transpose();
    let mut make = |first: bool| {
        // (A number of its own: the driver finds this in none of its own files, unless it was compiled with these very places.)
        let number = std::time::UNIX_EPOCH.elapsed().map_or(1, |t| (t.as_nanos() / 100) as u32);
        let made = probe(device, number, &[])?;
        if first && let (n @ 1.., read) = wrong(&made)? {
            return Err(format!("{n} of {} samplers in a new program do not read what they should: {read:?}", READS.len()));
        }
        // SAFETY: a plain query, read within its size.
        let blob = unsafe {
            let blob = made.1.GetCachedBlob().map_err(err("what was compiled"))?;
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()).to_vec()
        };
        Ok((number, blob))
    };
    let (others, ready) = next(&std::fs::read(&path).unwrap_or_default(), &mut ask, &mut make)?;
    std::fs::write(&path, file_of(&ready)).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(others)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;
    use crate::render::pack::{Pack, tests::real};
    use crate::render::start::begins_anew;
    use crate::render::testgpu::Gpu;

    const ASKED: &str = "HUSTLER_TEST_PLACES";
    /// Somebody else's samplers.
    const OTHERS: [Words; 2] = [[0x15, 1, 1, 1, 0, 1, 1, 0, 0, 0x4000_0000], [0x15, 4, 4, 4, 0, 1, 1, 0, 0, 0x4000_0000]];

    #[test]
    fn no_sampler_stands_in_the_list_twice() {
        for (i, w) in ORDER.iter().enumerate() {
            assert!(!ORDER[..i].contains(w), "{i}");
        }
        // One place further, and most read something else.
        assert!(READS.windows(2).filter(|p| p[0] != p[1]).count() > 12);
        let of = |max_lod| StaticSampler { filter: 0x15, address: [3; 3], lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod };
        assert!(lasting(&[]) && lasting(&[of(12.0), of(12.0)]));
        assert!(!lasting(&[of(12.0), of(11.0)]));
    }

    #[test]
    #[ignore = "needs a pack (`HUSTLER_TEST_PACK`)"]
    fn the_games_programs_have_no_other_samplers() {
        let pack = Pack::open(&real()).unwrap();
        let mut each = [0; ORDER.len()];
        let mut others = std::collections::BTreeMap::<Words, u32>::new();
        let mut programs = 0;
        for (hash, stage) in pack.programs() {
            let Some(found) = pack.find(hash, stage) else { continue };
            programs += 1;
            for w in found.bindings.static_samplers.iter().map(words) {
                match ORDER.iter().position(|o| *o == w) {
                    Some(place) => each[place] += 1,
                    None => *others.entry(w).or_default() += 1,
                }
            }
        }
        println!("{programs} programs; each of the list in so many: {each:?}; others: {others:x?}");
        assert!(others.is_empty());
    }

    /// A process of its own for the tests below: a device's table lasts as long as its process. It looks as a start of the game does.
    #[test]
    #[ignore = "a part of another test"]
    fn one_run() {
        let Ok(asked) = std::env::var(ASKED) else { return };
        let (others, folder) = asked.split_once(';').unwrap();
        let gpu = Gpu::get().expect("a card");
        let _theirs = (others == "first").then(|| OTHERS.map(|w| signature(&gpu.device, &[w], 0).expect("another's root signature")));
        let _places = take(&gpu.device).expect("the places");
        let began = std::time::Instant::now();
        let (held, anew) = begins_anew(Path::new(folder), &mut || hold(&gpu.device, &gpu.queue, Path::new(folder))).expect("an answer");
        println!("HELD {held} others, anew {anew}, after {:.1} ms", began.elapsed().as_secs_f64() * 1000.0);
        // (Direct3D says itself that it cannot do anything with nonsense.)
        let complaints: Vec<_> = gpu.complaints().into_iter().filter(|c| others != "nonsense" || !c.contains("could not be understood")).collect();
        assert_eq!(complaints, Vec::<String>::new());
    }

    /// Runs in a folder of their own, one after the other: with `others` first, or without. What each found.
    fn runs(name: &str, does: impl FnOnce(&Path, &dyn Fn(&str) -> String)) {
        if Gpu::get().is_none() {
            return;
        }
        let folder = std::env::temp_dir().join(format!("hustler-places-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        does(&folder, &|others| {
            let out = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "render::sampler_places::tests::one_run", "--ignored", "--nocapture"])
                .env(ASKED, format!("{others};{}", folder.display()))
                .output()
                .expect("a process");
            let said = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(out.status.success(), "{said}{}", String::from_utf8_lossy(&out.stderr));
            let held = said.lines().find_map(|l| l.split_once("HELD ")).unwrap_or_else(|| panic!("{said}")).1.to_owned();
            println!("others {others}: {held}");
            held
        });
        std::fs::remove_dir_all(&folder).unwrap();
    }

    const SAME: &str = "0 others, anew false";

    #[test]
    fn what_is_kept_is_used_only_with_the_same_places() {
        runs("same", |folder, run| {
            assert!(run("none").starts_with(SAME), "compiled");
            assert!(run("none").starts_with(SAME), "kept");
            // (Other makers' cards have no such table, and it holds there, too.)
            let table = !run("first").starts_with(SAME);
            // However often somebody else was first, the next time that is seen as well.
            for n in 0..2 * READY {
                assert!(run("none").starts_with(SAME), "still good after {n}");
                let mixed = run("first");
                assert!(mixed.contains("anew false") && mixed.starts_with(SAME) != table, "{mixed} after {n}");
            }
            assert!(run("none").starts_with(SAME), "and it is still good");
            std::fs::write(folder.join(FILE), b"nonsense").unwrap();
            assert!(run("nonsense").starts_with(SAME), "refused, and made anew");
            assert!(run("none").starts_with(SAME), "kept again");
        });
    }

    /// Somebody was first when it was compiled, and is not there any more.
    #[test]
    fn what_was_compiled_behind_somebody_else_begins_anew_without_them() {
        runs("others", |_, run| {
            assert!(run("first").starts_with(SAME), "compiled with theirs");
            let without = run("none");
            assert!(without.contains("anew false"), "{without}");
            let table = !without.starts_with(SAME);
            assert!(run("none").starts_with(&format!("0 others, anew {table}")), "the second time all is compiled anew");
            assert!(run("none").starts_with(SAME), "and kept");
            assert!(run("first").starts_with(SAME) != table, "with these places");
        });
    }

    /// With a driver as the one an RTX 5080 had on 12-24: a program that read wrongly in two starts is right in the third, one nobody touched is not.
    #[test]
    fn the_answer_is_true_however_often_somebody_else_was_first() {
        let mut wrongly = std::collections::HashMap::<u32, u32>::new();
        let mut numbers = 0;
        // `run`: whether somebody else is first in it; what comes of it, and the file then. A program's bytes say how that was when it was compiled.
        let mut start = |run: bool, file: &[u8]| {
            let mut ask = |(number, blob): &Kept| {
                let times = wrongly.entry(*number).or_default();
                let wrong = blob[0] != u8::from(run);
                *times += u32::from(wrong);
                Ok(Some(if wrong && *times <= 2 { 24 } else { 0 }))
            };
            let mut make = |_: bool| {
                numbers += 1;
                Ok((numbers, vec![u8::from(run)]))
            };
            let (others, ready) = next(file, &mut ask, &mut make).unwrap();
            (others, file_of(&ready))
        };
        for began in [false, true] {
            let (others, first) = start(began, &[]);
            assert_eq!((others, programs(&first).len()), (0, READY));
            let mut file = first;
            // Never more in a row than there are programs: 1, 2, 3 ... starts with others, and one without behind each.
            for row in 1..READY {
                for n in 0..row {
                    let (others, then) = start(!began, &file);
                    assert_eq!((others, programs(&then).len()), (24, READY - 1 - n), "{row}");
                    file = then;
                }
                let (others, then) = start(began, &file);
                assert_eq!((others, programs(&then).len()), (0, READY), "{row}");
                file = then;
            }
            // When all were asked and none could be made, the answer stays no.
            for n in 0..READY + 2 {
                let (others, then) = start(!began, &file);
                assert_eq!(others, if n < READY { 24 } else { ORDER.len() });
                file = then;
            }
            assert_eq!((start(began, &file).0, &file[..]), (ORDER.len(), &TAG[..]));
        }
        // Refused by the driver, all of them: it begins anew. One that is damaged: the next one is asked.
        let made = |first: bool| if first { Ok((1, vec![1])) } else { Ok((2, vec![2])) };
        let file = file_of(&[(8, vec![8]), (9, vec![9])]);
        assert_eq!(next(&file, &mut |_| Ok(None), &mut { made }).unwrap().1[..2], [(1, vec![1]), (2, vec![2])]);
        assert_eq!(next(&file, &mut |one| Ok((one.0 == 9).then_some(3)), &mut { made }), Ok((3, vec![])));
        // Without an answer nothing changes.
        assert!(next(&file, &mut |_| Err("no card".into()), &mut { made }).is_err());
    }

    #[test]
    fn a_file_has_the_programs_that_were_not_asked_yet() {
        let all: Vec<Kept> = vec![(7, vec![1, 2, 3]), (u32::MAX, vec![4; 300]), (9, vec![5])];
        let file = file_of(&all);
        assert_eq!(programs(&file), all);
        assert_eq!(programs(&file[..file.len() - 1]), all[..2], "one that was cut short");
        assert_eq!((programs(&file_of(&[])), programs(&[]), programs(&[1, 2, 3, 4])), (vec![], vec![], vec![]));
        // The first version's has one.
        assert_eq!(programs(&[7, 0, 0, 0, 1, 2]), [(7, vec![1, 2])]);
    }
}
