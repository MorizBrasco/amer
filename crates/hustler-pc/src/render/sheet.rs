// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The contact sheet: every texture we draw into, small, on a few pictures with a list beside them (`docs/PC_RENDER.md`, "Looking at it").
//!
//! It answers the first question about a picture that is not right: which pass is the first whose result is not. [`ask`] wants one; the next frame
//! is written down ([`super::listing`]), its end records the pictures, and some frames later, when the card is through, a thread of its own writes the files.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use super::files::FileTexture;
use super::listing::{self, Listing};
use super::recorder::Recorder;
use super::resources::{self, What};
use super::textures::{DEPTH, Rows, TARGET, Tex, UNORDERED, as_desc};
use crate::d3d::err;

const TILE: [u32; 2] = [320, 180];
/// Tiles across and down on one picture, and pictures at most.
const GRID: [u32; 2] = [8, 8];
const SHEETS: u32 = 5;
/// Textures with a tile; more of them, smaller ones, are only measured.
const TILED: u32 = SHEETS * GRID[0] * GRID[1];
const MEASURED: usize = 4096;
const WIDTH: u32 = TILE[0] * GRID[0];
const HEIGHT: u32 = TILE[1] * GRID[1];
/// Bytes of a picture, and of what is said of one texture.
const PICTURE: u64 = 4 * (WIDTH * HEIGHT) as u64;
pub(super) const RANGE: u64 = 64;
/// Frames until the card is through with one for certain.
const FRAMES: u32 = 8;
const RANGES: &[u8] = include_bytes!("../../shaders/sheet_range.dxil");
const TILES: &[u8] = include_bytes!("../../shaders/sheet_tile.dxil");

static ASKED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static ANY: AtomicBool = AtomicBool::new(false);

/// Wants a contact sheet: files whose names begin with `path`.
pub(super) fn ask(path: &Path) {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).push(path.to_owned());
    ANY.store(true, Relaxed);
}

/// How the shader loads a texture's texels, how many of their channels there are, and whether they are colours to show as they are.
fn how(format: u32, volume: bool, samples: u32) -> (u32, u32, bool) {
    let whole = matches!(format, 3 | 7 | 12 | 17 | 22 | 25 | 30 | 36 | 42 | 47 | 50 | 57 | 62);
    let signed = matches!(format, 4 | 8 | 14 | 18 | 32 | 38 | 43 | 52 | 59 | 64);
    let kind = match (samples > 1, volume, whole, signed) {
        (true, ..) => 5,
        (_, true, true, _) => 4,
        (_, true, ..) => 3,
        (_, _, true, _) => 1,
        (_, _, _, true) => 2,
        _ => 0,
    };
    let channels = match format {
        19..=22 | 39..=47 | 53..=66 => 1,
        15..=18 | 33..=38 | 48..=52 => 2,
        5..=8 | 26 | 67 | 85 => 3,
        _ => 4,
    };
    (kind, channels, matches!(format, 11 | 24 | 28 | 29 | 35 | 49 | 61 | 65 | 85..=93))
}

/// A picture on its way.
struct Job {
    path: PathBuf,
    frames: u32,
    /// What the card writes into, and its copy the processor reads.
    _keep: (ID3D12Resource, ID3D12DescriptorHeap),
    back: ID3D12Resource,
    tiles: Vec<String>,
    /// Textures that are kept whole, if there are any: the copy the processor reads.
    whole: Option<(ID3D12Resource, Vec<Whole>)>,
    listing: Option<Listing>,
    /// Of each texture: where the title's processor reads it.
    in_place: Vec<Option<Rows>>,
}

/// A texture that is kept whole (its first level and slice): what it is, and where it lies in the copy.
struct Whole {
    texture: Arc<Tex>,
    place: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    rows: u32,
    row: u64,
}

impl Whole {
    /// Those of the textures that are wanted, one behind the other; the bytes in all.
    fn of(device: &ID3D12Device, textures: &[Arc<Tex>], wanted: impl Fn(u32) -> bool) -> (Vec<Whole>, u64) {
        let (mut all, mut end) = (Vec::new(), 0u64);
        for texture in textures.iter().filter(|t| t.title.samples <= 1 && wanted(t.id)) {
            let (mut place, mut rows, mut row, mut bytes) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0, 0, 0);
            let from = end.next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT));
            // SAFETY: plain queries of a live texture.
            unsafe {
                let desc = texture.resource.GetDesc();
                device.GetCopyableFootprints(&desc, 0, 1, from, Some(&mut place), Some(&mut rows), Some(&mut row), Some(&mut bytes));
            }
            if bytes != u64::MAX {
                end = from + bytes;
                all.push(Whole { texture: texture.clone(), place, rows, row });
            }
        }
        (all, end)
    }

    /// # Safety
    /// `list` is open, the texture is at home in it, `to` takes what [`Self::of`] said.
    unsafe fn copy(&self, list: &ID3D12GraphicsCommandList7, to: &ID3D12Resource) {
        let end = |resource: &ID3D12Resource, kind, anonymous| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: the copy borrows the resource for the call; nothing is counted or let go.
            pResource: unsafe { std::mem::transmute_copy(resource) },
            Type: kind,
            Anonymous: anonymous,
        };
        let to = end(to, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: self.place });
        let from = end(&self.texture.resource, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 });
        // SAFETY: the caller's.
        unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Job {}

pub(super) struct Programs {
    pub(super) signature: ID3D12RootSignature,
    pub(super) range: ID3D12PipelineState,
    tile: ID3D12PipelineState,
}

// SAFETY: as above.
unsafe impl Send for Programs {}

#[derive(Default)]
pub(super) struct Sheets {
    programs: Option<Programs>,
    /// A frame is being written down for the sheet of this name.
    listed: Option<PathBuf>,
    job: Option<Job>,
}

pub(super) fn buffer(device: &ID3D12Device, bytes: u64, kind: D3D12_HEAP_TYPE) -> Result<ID3D12Resource, String> {
    let (flags, state) = if kind == D3D12_HEAP_TYPE_READBACK {
        (D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST)
    } else {
        (D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON)
    };
    let mut r: Option<ID3D12Resource> = None;
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    // SAFETY: a plain creation.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &super::space::buffer_desc(bytes, flags), state, None, &mut r) }
        .map_err(err("a buffer for a contact sheet"))?;
    r.ok_or_else(|| "no buffer for a contact sheet".into())
}

/// Puts a view of a whole texture (the first level, slice and plane) at a place of a heap: how the programs load from it, its size, the slice
/// they look at, its channels, and whether they are colours. (None of a texture with one dimension: they load from others only.)
pub(super) fn look_at(device: &ID3D12Device, t: &Tex, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<[u32; 6]> {
    let s = &t.title;
    if s.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D.0 as u32 {
        return None;
    }
    let mut words = [0, 5, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, 0, 0, 1, 0, 1, 0, 0];
    if s.volume() {
        (words[1], words[7]) = (8, 0);
    } else if s.samples > 1 {
        words[1] = 7;
    }
    let (d, _) = t.view(Some(&words), false)?;
    // SAFETY: a texture of ours, a description the card takes, a place the caller has.
    unsafe { device.CreateShaderResourceView(&t.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&d)), at) };
    let (kind, channels, plain) = how(d[0], s.volume(), s.samples);
    Some([kind, s.width as u32, s.height, s.depth / 2, channels, u32::from(plain)])
}

/// [`look_at`] for a texture of the game's files, as the view that was asked for reads it: its greatest level that is there, in its format.
pub(super) fn look_at_file(device: &ID3D12Device, t: &FileTexture, at: D3D12_CPU_DESCRIPTOR_HANDLE) -> Option<[u32; 6]> {
    // SAFETY: a plain query of a live resource.
    let d = unsafe { t.resource().GetDesc() };
    let volume = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    if !volume && d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || d.SampleDesc.Count != 1 {
        return None;
    }
    let format = if t.words[0] != 0 { t.words[0] } else { d.Format.0 as u32 };
    let words = [format, if volume { 8 } else { 5 }, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, 0, 0, 1, 0, u32::from(!volume), 0, 0];
    // SAFETY: as there.
    unsafe { device.CreateShaderResourceView(t.resource(), Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&words)), at) };
    let (kind, channels, plain) = how(format, volume, 1);
    Some([kind, d.Width as u32, d.Height, u32::from(d.DepthOrArraySize) / 2, channels, u32::from(plain)])
}

/// The same three numbers of the rows the title's processor reads ([`super::textures::InPlace`]), out of its memory as it is now.
fn found_by_the_processor(p: &Rows) -> String {
    let mut bytes = vec![0u8; p.bytes as usize];
    if !super::files::copied(p.address, &mut bytes) {
        return "memory that cannot be read".into();
    }
    let f = &p.footprint;
    let half = |b: &[u8]| {
        let h = u32::from(u16::from_le_bytes([b[0], b[1]]));
        let (e, m, sign) = (h >> 10 & 31, h & 0x3ff, if h >> 15 != 0 { -1f32 } else { 1.0 });
        sign * match e {
            0 => m as f32 * 2f32.powi(-24),
            31 => if m == 0 { f32::INFINITY } else { f32::NAN },
            _ => (1024 + m) as f32 * 2f32.powi(e as i32 - 25),
        }
    };
    let word = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let number = |b: &[u8]| f32::from_bits(word(b));
    // (Bytes of a channel, how many of them, what they say.)
    let (size, channels, says): (usize, usize, &dyn Fn(&[u8]) -> f32) = match f.Format.0 {
        1 | 2 => (4, 4, &number),
        15 | 16 => (4, 2, &number),
        39..=41 => (4, 1, &number),
        3 => (4, 4, &|b| word(b) as f32),
        42 => (4, 1, &|b| word(b) as f32),
        9 | 10 => (2, 4, &half),
        33 | 34 => (2, 2, &half),
        53 | 54 => (2, 1, &half),
        27..=29 => (1, 4, &|b| f32::from(b[0]) / 255.0),
        48 | 49 => (1, 2, &|b| f32::from(b[0]) / 255.0),
        60 | 61 => (1, 1, &|b| f32::from(b[0]) / 255.0),
        _ => (1, 1, &|b| f32::from(b[0])),
    };
    let (mut least, mut greatest, mut all, mut n) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3], [0f64; 3], 0u32);
    for y in 0..f.Height as usize {
        for x in 0..f.Width as usize {
            let at = y * f.RowPitch as usize + x * size * channels;
            for c in 0..channels.min(3) {
                let Some(v) = bytes.get(at + c * size..at + (c + 1) * size).map(says) else { continue };
                (least[c], greatest[c], all[c]) = (least[c].min(v), greatest[c].max(v), all[c] + f64::from(v));
            }
            n += 1;
        }
    }
    let told = channels.min(3);
    let mean: Vec<f32> = all[..told].iter().map(|a| (a / f64::from(n.max(1))) as f32).collect();
    format!("least {:?} greatest {:?} mean {mean:?}", &least[..told], &greatest[..told])
}

/// What the program found in a texture, for people.
pub(super) fn found(of: &[u8]) -> String {
    let word = |at: usize| u32::from_le_bytes(of[at..at + 4].try_into().expect("four bytes"));
    let three = |at: usize| [0, 4, 8].map(|o| f32::from_bits(word(at + o)));
    format!("least {:?} greatest {:?} mean {:?}, {} of {} no numbers", three(0), three(16), three(32), word(28), word(12) + word(28))
}

impl Programs {
    pub(super) fn new(device: &ID3D12Device) -> Result<Programs, String> {
        let root = |kind, register| D3D12_ROOT_PARAMETER1 {
            ParameterType: kind,
            Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1 { ShaderRegister: register, ..Default::default() } },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let mut parameters = [root(D3D12_ROOT_PARAMETER_TYPE_UAV, 0), root(D3D12_ROOT_PARAMETER_TYPE_UAV, 1), root(D3D12_ROOT_PARAMETER_TYPE_CBV, 0)];
        parameters[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        parameters[2].Anonymous.Constants = D3D12_ROOT_CONSTANTS { Num32BitValues: 10, ..Default::default() };
        let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
            Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
            Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
                Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                    NumParameters: 3,
                    pParameters: parameters.as_ptr(),
                    Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
                    ..Default::default()
                },
            },
        };
        // SAFETY: descriptions that live for the calls, programs of ours.
        unsafe {
            let mut blob = None;
            D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).map_err(err("the contact sheet's root signature"))?;
            let blob = blob.ok_or("no root signature")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let signature: ID3D12RootSignature = device.CreateRootSignature(0, bytes).map_err(err("the contact sheet's root signature"))?;
            let make = |code: &[u8]| -> Result<ID3D12PipelineState, String> {
                let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                };
                let made = device.CreateComputePipelineState(&desc);
                std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
                made.map_err(err("the contact sheet's program"))
            };
            Ok(Programs { range: make(RANGES)?, tile: make(TILES)?, signature })
        }
    }
}

impl Sheets {
    /// A frame ended: records a sheet if one is wanted, writes one the card is through with.
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(super) unsafe fn frame(&mut self, r: &mut Recorder) {
        if let Some(job) = &mut self.job {
            job.frames += 1;
            if job.frames >= FRAMES
                && let Some(job) = self.job.take()
            {
                let name = job.path.display().to_string();
                let write = move || match job.write() {
                    Ok(n) => tracing::info!("PC renderer: contact sheet {name}: {n} textures"),
                    Err(why) => tracing::warn!("PC renderer: contact sheet {name}: {why}"),
                };
                let _ = std::thread::Builder::new().name("pc-sheet".into()).spawn(write);
            }
            return;
        }
        if let Some(path) = self.listed.take() {
            // SAFETY: the caller's.
            unsafe { r.keep_rays() };
            let listing = listing::end();
            // SAFETY: the caller's.
            match unsafe { self.record(r, path, listing.as_ref()) } {
                Ok(job) => self.job = Some(Job { listing, ..job }),
                Err(why) => tracing::warn!("PC renderer: no contact sheet: {why}"),
            }
            return;
        }
        if !ANY.load(Relaxed) {
            return;
        }
        let path = {
            let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
            let path = (!asked.is_empty()).then(|| asked.remove(0));
            ANY.store(!asked.is_empty(), Relaxed);
            path
        };
        let Some(path) = path else { return };
        let device = r.renderer().device.clone();
        if self.programs.is_none() {
            self.programs = Programs::new(&device).inspect_err(|why| tracing::warn!("PC renderer: {why}")).ok();
        }
        if let Some(programs) = &self.programs
            && let Err(why) = listing::begin(&device, programs)
        {
            tracing::warn!("PC renderer: no list of the frame: {why}");
        }
        self.listed = Some(path);
    }

    unsafe fn record(&mut self, r: &mut Recorder, path: PathBuf, listing: Option<&Listing>) -> Result<Job, String> {
        let renderer = r.renderer();
        let device = &renderer.device;
        if self.programs.is_none() {
            self.programs = Some(Programs::new(device)?);
        }
        let programs = self.programs.as_ref().expect("just made");
        let mut all = renderer.textures.all();
        all.retain(|(_, t)| t.flags & (TARGET | DEPTH | UNORDERED) != 0 && t.title.dimension != D3D12_RESOURCE_DIMENSION_TEXTURE1D.0 as u32);
        // The large ones first, those of a size in the order they were made in.
        all.sort_by_key(|(_, t)| (std::cmp::Reverse(t.title.width * u64::from(t.title.height)), t.id));
        let left_out = all.len().saturating_sub(MEASURED);
        all.truncate(MEASURED);
        let desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: all.len().max(1) as u32,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        // SAFETY: plain creations and queries.
        let (heap, start, step) = unsafe {
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&desc).map_err(err("the contact sheet's views"))?;
            let start = heap.GetCPUDescriptorHandleForHeapStart();
            (heap, start, device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize)
        };
        let mut tiles: Vec<String> = Vec::new();
        let mut constants: Vec<[u32; 10]> = Vec::new();
        for (object, t) in &all {
            let number = tiles.len() as u32;
            let s = &t.title;
            // (No memory lies this low: a test's texture, which stands for no object.)
            let at = match (*object >= 0x1_0000).then(|| resources::what(*object)).flatten() {
                Some(What::Texture { address, .. }) if address != 0 => format!(" at {address:#x}"),
                _ => String::new(),
            };
            let at = if t.laid != 0 { format!("{at} laid {:#x}", t.laid) } else { at };
            tiles.push(format!(
                "{object:#x} id {} {}x{}x{} mips {} samples {} format {} (the engine's {}) flags {:#x}{at}",
                t.id, s.width, s.height, s.depth, s.mips, s.samples, t.format, s.format, t.flags
            ));
            let Some([kind, width, height, slice, channels, plain]) = look_at(device, t, D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + step * number as usize }) else {
                tiles.last_mut().expect("just pushed").push_str(" (no view)");
                continue;
            };
            let (sheet, on) = (number / (GRID[0] * GRID[1]), number % (GRID[0] * GRID[1]));
            // (Of one without a tile this is never used.)
            let first = if number < TILED { sheet * WIDTH * HEIGHT + on / GRID[0] * TILE[1] * WIDTH + on % GRID[0] * TILE[0] } else { 0 };
            constants.push([number, kind, width, height, slice, channels, plain, first, WIDTH, number]);
        }
        if constants.is_empty() {
            return Err("there is nothing to show".into());
        }
        if left_out != 0 {
            tiles.push(format!("({left_out} smaller ones left out)"));
        }
        let sheets = all.len().min(TILED as usize).div_ceil((GRID[0] * GRID[1]) as usize) as u64;
        let bytes = sheets * PICTURE + RANGE * all.len() as u64;
        let (on_card, back) = (buffer(device, bytes, D3D12_HEAP_TYPE_DEFAULT)?, buffer(device, bytes, D3D12_HEAP_TYPE_READBACK)?);
        let textures: Vec<Arc<Tex>> = all.into_iter().map(|(_, t)| t).collect();
        let (whole, bytes_whole) = Whole::of(device, &textures, |id| listing.is_some_and(|l| l.whole(id)));
        let whole = if whole.is_empty() { None } else { Some((buffer(device, bytes_whole, D3D12_HEAP_TYPE_READBACK)?, whole)) };
        let draw = |list: &ID3D12GraphicsCommandList7| {
            let wait = D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                SyncAfter: D3D12_BARRIER_SYNC_ALL,
                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
            };
            let wait = || {
                let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &wait } };
                // SAFETY: the barrier lives for the call.
                unsafe { list.Barrier(&[group]) };
            };
            // SAFETY: a list of ours; what it names is kept by the job until the card is through.
            unsafe {
                if let Some(listing) = listing {
                    listing.resolve(list, device);
                }
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetComputeRootSignature(&programs.signature);
                let at = on_card.GetGPUVirtualAddress();
                list.SetComputeRootUnorderedAccessView(0, at);
                list.SetComputeRootUnorderedAccessView(1, at + sheets * PICTURE);
                for (program, groups, last) in [(&programs.range, [1, 1], u32::MAX), (&programs.tile, TILE.map(|n| n.div_ceil(8)), TILED)] {
                    list.SetPipelineState(program);
                    for c in constants.iter().filter(|c| c[0] < last) {
                        list.SetComputeRoot32BitConstants(2, 10, c.as_ptr().cast(), 0);
                        list.Dispatch(groups[0], groups[1], 1);
                    }
                    wait();
                }
                list.CopyBufferRegion(&back, 0, &on_card, 0, bytes);
                if let Some((to, whole)) = &whole {
                    whole.iter().for_each(|w| w.copy(list, to));
                }
            }
        };
        // SAFETY: the caller's.
        if !unsafe { r.looks_at(&textures, draw) } {
            return Err("no list for it".into());
        }
        let in_place = textures.iter().map(|t| t.in_place.as_ref().map(|p| p.rows)).collect();
        Ok(Job { path, frames: 0, _keep: (on_card, heap), back, tiles, whole, listing: None, in_place })
    }
}

impl Job {
    /// Writes the pictures and the list; how many textures there are.
    fn write(mut self) -> Result<usize, String> {
        let mut p = std::ptr::null_mut();
        // SAFETY: a readback buffer the card is through with, mapped until it goes.
        let all = unsafe {
            self.back.Map(0, None, Some(&mut p)).map_err(err("reading the contact sheet"))?;
            std::slice::from_raw_parts(p.cast::<u8>().cast_const(), self.back.GetDesc().Width as usize)
        };
        let count = self.tiles.iter().filter(|t| !t.starts_with('(')).count();
        let tiled = count.min(TILED as usize);
        let sheets = tiled.div_ceil((GRID[0] * GRID[1]) as usize);
        let name = |end: &str| {
            let mut name = self.path.file_name().unwrap_or_default().to_owned();
            name.push(end);
            self.path.with_file_name(name)
        };
        for sheet in 0..sheets {
            let from = sheet * PICTURE as usize;
            let mut pixels = all[from..from + PICTURE as usize].to_vec();
            let first = sheet * (GRID[0] * GRID[1]) as usize;
            for on in 0..(tiled - first).min((GRID[0] * GRID[1]) as usize) {
                number(&mut pixels, on as u32 % GRID[0] * TILE[0] + 2, on as u32 / GRID[0] * TILE[1] + 2, first + on);
            }
            let file = name(&format!("-targets{}.bmp", sheet + 1));
            std::fs::write(&file, bitmap(&pixels)).map_err(|e| format!("{}: {e}", file.display()))?;
        }
        if let Some((back, whole)) = self.whole.take() {
            let mut p = std::ptr::null_mut();
            // SAFETY: as above.
            let bytes = unsafe {
                back.Map(0, None, Some(&mut p)).map_err(err("reading whole textures"))?;
                std::slice::from_raw_parts(p.cast::<u8>().cast_const(), back.GetDesc().Width as usize)
            };
            for w in &whole {
                // Its size, its format and the bytes of a row; then the rows, slice behind slice, without what the copy has between them.
                let f = &w.place.Footprint;
                let mut file = Vec::from(*b"HTEX");
                file.extend([f.Width, f.Height, f.Depth, w.texture.format, w.row as u32, w.rows].iter().flat_map(|n| n.to_le_bytes()));
                for n in 0..(w.rows * f.Depth) as usize {
                    let from = w.place.Offset as usize + n * f.RowPitch as usize;
                    file.extend(&bytes[from..from + w.row as usize]);
                }
                let to = name(&format!("-tex{}.bin", w.texture.id));
                std::fs::write(&to, file).map_err(|e| format!("{}: {e}", to.display()))?;
            }
            // SAFETY: mapped above; nothing looks at it any more.
            unsafe { back.Unmap(0, None) };
        }
        if let Some(listing) = self.listing.take() {
            if let Some(looked) = listing.looked() {
                let file = name("-look.txt");
                std::fs::write(&file, looked).map_err(|e| format!("{}: {e}", file.display()))?;
            }
            listing.files(|end, bytes| {
                let file = name(end);
                std::fs::write(&file, bytes).map_err(|e| format!("{}: {e}", file.display()))
            })?;
            let file = name("-list.txt");
            std::fs::write(&file, listing.text()?).map_err(|e| format!("{}: {e}", file.display()))?;
        }
        let mut text = String::new();
        for (i, tile) in self.tiles.iter().enumerate() {
            text.push_str(&format!("{i:3} {tile}"));
            if i < count {
                let at = sheets * PICTURE as usize + i * RANGE as usize;
                text.push_str(&format!(" {}", found(&all[at..at + RANGE as usize])));
                if let Some(Some(p)) = self.in_place.get(i) {
                    text.push_str(&format!("; the processor has {}", found_by_the_processor(p)));
                }
            }
            text.push('\n');
        }
        let file = name("-targets.txt");
        std::fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))?;
        // SAFETY: mapped above; nothing looks at it any more.
        unsafe { self.back.Unmap(0, None) };
        Ok(count)
    }
}

/// A picture file of a sheet's pixels.
fn bitmap(pixels: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(54 + pixels.len());
    b.extend(b"BM");
    b.extend((54 + pixels.len() as u32).to_le_bytes());
    b.extend([0, 54, 40, WIDTH, HEIGHT.wrapping_neg()].iter().flat_map(|w| w.to_le_bytes()));
    b.extend([1u16, 32].iter().flat_map(|w| w.to_le_bytes()));
    b.extend([0u8; 24]);
    b.extend(pixels);
    b
}

/// Writes a number at a place of a sheet, white on black.
fn number(pixels: &mut [u8], x: u32, y: u32, n: usize) {
    /// Three across, five down, from the top left on.
    const DIGITS: [u16; 10] = [0x7b6f, 0x2c97, 0x73e7, 0x73cf, 0x5bc9, 0x79cf, 0x79ef, 0x7249, 0x7bef, 0x7bcf];
    const SCALE: u32 = 3;
    for (i, digit) in n.to_string().bytes().enumerate() {
        let bits = DIGITS[usize::from(digit - b'0')];
        for (py, px) in (0..7 * SCALE).flat_map(|py| (0..5 * SCALE).map(move |px| (py, px))) {
            let (cx, cy) = ((px / SCALE).wrapping_sub(1), (py / SCALE).wrapping_sub(1));
            let lit = cx < 3 && cy < 5 && bits >> (14 - (cy * 3 + cx)) & 1 != 0;
            let at = 4 * ((y + py) * WIDTH + x + i as u32 * 4 * SCALE + px) as usize;
            pixels[at..at + 4].copy_from_slice(&[if lit { 255 } else { 0 }; 4]);
        }
    }
}
