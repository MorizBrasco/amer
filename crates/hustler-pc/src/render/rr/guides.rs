//! The pass that puts the engine's surfaces into the form Ray Reconstruction wants (`shaders/rr_guides.hlsl`). It is recorded into the list of the
//! upscaler's call, right before the model runs.
//!
//! What it writes is made once for a size: the guides, and two histories of its own that it writes in turn. Its views are written when it is
//! recorded and stay until the card is through with the list: every call takes a bank of a heap of ours for that long.
//!
//! From Fidelity (`larp-gpu`'s `rr/convert.rs`, GPL-3.0-or-later).
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::super::hooks::through;
use super::super::textures::{Tex, as_desc};
use super::alignment::{self, Alignment, Last, Sample};
use super::camera::Camera;
use super::gbuffer::Surfaces;
use super::{Now, Tries, objects};
use crate::d3d::err;

const CODE: &[u8] = include_bytes!("../../../shaders/rr_guides.dxil");
/// Words of `b0`.
const WORDS: usize = 55;
/// Its views: what it reads (`t0` on), then what it writes (`u0` on).
const READ: usize = 19;
const VIEWS: usize = READ + 10;
const GROUP: u32 = 16;
/// Calls whose lists the card may not be through with.
const BANKS: usize = 16;

/// The bits of word 2.
mod flag {
    pub(super) const HIT: u32 = 1;
    pub(super) const DEPTH: u32 = 2;
    pub(super) const DEPTH_INVERTED: u32 = 4;
    pub(super) const ALBEDO_DECODE: u32 = 8;
    pub(super) const CAMERA: u32 = 16;
    /// Two bits: which formula makes what is reflected.
    pub(super) const SPECULAR: u32 = 5;
    pub(super) const MOTION: u32 = 128;
    pub(super) const HISTORY: u32 = 256;
    pub(super) const RESPONSIVITY: u32 = 512;
    pub(super) const PREV_DEPTH: u32 = 2048;
    pub(super) const SPECULAR_MOTION: u32 = 4096;
    pub(super) const HIT_MIRROR: u32 = 8192;
}
/// The bits of word 48.
mod layer {
    pub(super) const WATER: u32 = 1;
    pub(super) const WATER_RAYS: u32 = 2;
    pub(super) const GLASS: u32 = 4;
    pub(super) const GLASS_RAYS: u32 = 8;
    pub(super) const WATER_FOOTPRINT: u32 = 16;
}

/// How far the rays of the reflections went, in a copy of ours. Whether it was written before the pass runs the card says: the marker's first word
/// is the ticket then.
pub(crate) struct Hit<'a> {
    pub(crate) texture: &'a ID3D12Resource,
    pub(crate) format: u32,
    pub(crate) marker: u32,
    pub(crate) ticket: u32,
    /// A pixel's texel is `pixel >> shift`.
    pub(crate) shift: u32,
    /// It has the depth of the mirror's picture instead: the surface's and the ray's length together.
    pub(crate) mirror: bool,
}

/// The water in front of the surfaces.
pub(crate) struct Water<'a> {
    pub(crate) surface: &'a Tex,
    pub(crate) depth: &'a Tex,
    pub(crate) distance: &'a Tex,
    pub(crate) rays: Option<&'a Tex>,
    /// What the frame adds to its roughness, as the processor saw it; and the marker with the card's own number, with its ticket.
    pub(crate) bias: f32,
    pub(crate) marker: Option<(u32, u32)>,
    /// Its rays were spread over the frames by our seed.
    pub(crate) seeded: bool,
}

/// The glass in front of the surfaces.
pub(crate) struct Glass<'a> {
    pub(crate) layer: &'a Tex,
    pub(crate) distance: &'a Tex,
    pub(crate) rays: Option<&'a Tex>,
}

/// How wet and lacquered surfaces are finished, in a copy of ours.
pub(crate) struct Finish<'a> {
    pub(crate) normals: &'a ID3D12Resource,
    pub(crate) format: u32,
    pub(crate) flags: &'a ID3D12Resource,
    pub(crate) marker: u32,
    pub(crate) ticket: u32,
}

/// What moves by itself and is only in reflections: where it was and is; and what the rays of this frame met, if that is known, with so many texels in a
/// row and a point's texel its place shifted right by so much.
pub(crate) struct Objects<'a> {
    pub(crate) store: &'a objects::Store,
    pub(crate) words: Option<(&'a objects::Words, u32)>,
    pub(crate) shift: u32,
}

/// What it reads besides the surfaces, where there is any.
#[derive(Default)]
pub(crate) struct More<'a> {
    /// The buffer with everybody's markers, two words each.
    pub(crate) markers: Option<&'a ID3D12Resource>,
    pub(crate) hit: Option<Hit<'a>>,
    pub(crate) water: Option<Water<'a>>,
    pub(crate) glass: Option<Glass<'a>>,
    pub(crate) finish: Option<Finish<'a>>,
    pub(crate) objects: Option<Objects<'a>>,
}

/// The call it is made for.
pub(crate) struct Call {
    pub(crate) now: Now,
    pub(crate) render: [u32; 2],
    pub(crate) output: [u32; 2],
    pub(crate) motion_scale: [f32; 2],
    pub(crate) motion_at_output: bool,
    pub(crate) inverted: bool,
    pub(crate) sample: Sample,
    pub(crate) camera: Option<Camera>,
    pub(crate) reset: bool,
}

/// What a pass has, as its words say it.
#[derive(Default)]
struct Present {
    depth: bool,
    decode: bool,
    motion: Option<[[f32; 2]; 2]>,
    history: bool,
    alignment: Alignment,
    specular_motion: bool,
    /// What the rays met is read: texels in a row, and the shift.
    met: Option<[u32; 2]>,
}

/// What one made besides the guides that every one makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Made {
    /// Depth and motion could be read, and the place within the pixel was one.
    pub(crate) readable: bool,
    pub(crate) specular_motion: bool,
}

/// From the call's motion to the pass's: its values to drawn pixels, and a drawn pixel's place to its motion's texel. The engine's scale takes a value
/// to pixels of the motion's own size.
fn mapping(call: &Call) -> [[f32; 2]; 2] {
    if !call.motion_at_output || call.output.contains(&0) || call.render.contains(&0) {
        return [call.motion_scale, [1.0, 1.0]];
    }
    let part = [0, 1].map(|i| call.render[i] as f32 / call.output[i] as f32);
    [[0, 1].map(|i| call.motion_scale[i] * part[i]), part.map(|p| 1.0 / p)]
}

fn words(call: &Call, tries: &Tries, p: &Present, more: &More) -> [u32; WORDS] {
    let mut w = [0u32; WORDS];
    fn put<const N: usize>(w: &mut [u32; WORDS], at: usize, v: [f32; N]) {
        w[at..at + N].copy_from_slice(&v.map(f32::to_bits));
    }
    let mut flags = tries.specular.code(call.camera.is_some()) << flag::SPECULAR;
    let on = |on: bool, bit: u32| if on { bit } else { 0 };
    flags |= on(p.depth, flag::DEPTH) | on(p.depth && call.inverted, flag::DEPTH_INVERTED) | on(p.decode, flag::ALBEDO_DECODE);
    flags |= on(p.history, flag::HISTORY) | on(p.specular_motion, flag::SPECULAR_MOTION);
    flags |= on(tries.responsivity && call.camera.is_some(), flag::RESPONSIVITY);
    w[..2].copy_from_slice(&call.render);
    if let Some(h) = &more.hit {
        flags |= flag::HIT | on(h.mirror, flag::HIT_MIRROR);
        (w[3], w[24]) = (h.shift, h.ticket);
    }
    if let Some(c) = &call.camera {
        flags |= flag::CAMERA;
        put(&mut w, 4, c.tan_half);
        put(&mut w, 6, c.planes);
        put(&mut w, 8, c.right);
        put(&mut w, 12, c.up);
        put(&mut w, 16, c.back);
    }
    if let Some([scale, texel]) = p.motion {
        flags |= flag::MOTION;
        put(&mut w, 20, scale);
        put(&mut w, 22, texel);
    }
    // (25 to 27 are only for finding faults.)
    let a = &p.alignment;
    put(&mut w, 28, a.current);
    put(&mut w, 30, a.delta);
    if let Some(rows) = a.projection {
        flags |= on(tries.prev_depth, flag::PREV_DEPTH);
        (0..3).for_each(|i| put(&mut w, 32 + 4 * i, rows[i]));
        put(&mut w, 44, a.tan_half);
        put(&mut w, 46, a.previous);
    }
    w[2] = flags;
    if let Some(water) = &more.water {
        w[48] |= layer::WATER | on(water.rays.is_some(), layer::WATER_RAYS) | on(water.seeded, layer::WATER_FOOTPRINT);
        w[49] = water.bias.to_bits();
        w[53] = water.marker.map_or(0, |m| m.1);
    }
    if let Some(glass) = &more.glass {
        w[48] |= layer::GLASS | on(glass.rays.is_some(), layer::GLASS_RAYS);
    }
    w[50..52].copy_from_slice(&p.met.unwrap_or_default());
    w[52] = more.finish.as_ref().map_or(0, |f| f.ticket);
    w[54] = tries.toksvig.to_bits();
    w
}

/// The guides for one size.
pub(crate) struct Outputs {
    size: [u32; 2],
    pub(crate) colours: ID3D12Resource,
    pub(crate) reflected: ID3D12Resource,
    pub(crate) normals: ID3D12Resource,
    pub(crate) hit: ID3D12Resource,
    pub(crate) responsivity: ID3D12Resource,
    pub(crate) specular_motion: ID3D12Resource,
    histories: [ID3D12Resource; 2],
    last: Mutex<Option<Last>>,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Outputs {}
// SAFETY: as above.
unsafe impl Sync for Outputs {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Bank {
    Free,
    Taken,
    /// Free once the card is through with what was begun before.
    Since(Instant),
}

/// The program, its views, and what it writes.
pub(crate) struct Pass {
    device: ID3D12Device,
    signature: ID3D12RootSignature,
    state: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: usize,
    banks: Mutex<[Bank; BANKS]>,
    outputs: Mutex<Option<Arc<Outputs>>>,
    /// Those of other sizes, until the card is through with them.
    left: Mutex<Vec<(Instant, Arc<Outputs>)>>,
}

// SAFETY: D3D12 objects are free-threaded; a bank's views are written by the one who has it.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// A bank of views, for one call. Dropped behind the call's list.
pub(crate) struct Place<'a> {
    pass: &'a Pass,
    bank: usize,
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        lock(&self.pass.banks)[self.bank] = Bank::Since(Instant::now());
    }
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A texture of ours that shaders write, at home.
pub(in crate::render) fn texture(device: &ID3D12Device, [width, height]: [u32; 2], format: u32, flags: D3D12_RESOURCE_FLAGS, what: &str) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: width.into(),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT(format as i32),
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation; the descriptions live for the call.
    unsafe {
        let device: ID3D12Device10 = device.cast().map_err(err(what))?;
        device.CreateCommittedResource3(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut made).map_err(err(what))?;
    }
    made.ok_or_else(|| format!("no {what}"))
}

/// Takes textures of ours from home to where shaders write them (`there`), or back.
pub(in crate::render) fn turn(list: &ID3D12GraphicsCommandList7, all: &[&ID3D12Resource], there: bool) {
    let home = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
    let away = (D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS);
    let (before, after) = if there { (home, away) } else { (away, home) };
    let barriers: Vec<_> = all
        .iter()
        .map(|&t| D3D12_TEXTURE_BARRIER {
            SyncBefore: before.0,
            SyncAfter: after.0,
            AccessBefore: before.1,
            AccessAfter: after.1,
            LayoutBefore: before.2,
            LayoutAfter: after.2,
            // SAFETY: the barrier is gone before the texture, and does not count it.
            pResource: unsafe { std::mem::transmute_copy(t) },
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
        })
        .collect();
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: barriers.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: barriers.as_ptr() },
    };
    // SAFETY: an open list, and barriers that live for the call.
    unsafe { list.Barrier(&[group]) };
}

fn covers(t: &Tex, [width, height]: [u32; 2]) -> bool {
    let s = &t.title;
    s.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32 && s.depth <= 1 && s.samples == 1 && s.width >= width.into() && s.height >= height
}

/// The format motion is read in, if it is decimals.
fn motion_format(format: u32) -> Option<u32> {
    match format {
        33 | 34 => Some(34),
        15 | 16 => Some(16),
        9 | 10 => Some(10),
        1 | 2 => Some(2),
        _ => None,
    }
}

impl Pass {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Pass, String> {
        let range = |kind, count: usize, from: usize| D3D12_DESCRIPTOR_RANGE1 {
            RangeType: kind,
            NumDescriptors: count as u32,
            Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
            OffsetInDescriptorsFromTableStart: from as u32,
            ..Default::default()
        };
        let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, READ, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, VIEWS - READ, READ)];
        let parameters = [
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS { Num32BitValues: WORDS as u32, ..Default::default() } },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            D3D12_ROOT_PARAMETER1 {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER1_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 2, pDescriptorRanges: ranges.as_ptr() } },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        let what = "Ray Reconstruction's guides";
        let signature = signature(device, &parameters, what)?;
        let state = state(device, &signature, CODE, what)?;
        let desc = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: (BANKS * VIEWS) as u32,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        // SAFETY: plain creations and queries.
        unsafe {
            let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&desc).map_err(err("the views of Ray Reconstruction's guides"))?;
            Ok(Pass {
                cpu: heap.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: heap.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(desc.Type) as usize,
                device: device.clone(),
                signature,
                state,
                heap,
                banks: Mutex::new([Bank::Free; BANKS]),
                outputs: Mutex::default(),
                left: Mutex::default(),
            })
        }
    }

    /// A bank no list of the card's reads any more.
    pub(crate) fn place(&self) -> Result<Place<'_>, String> {
        let mut banks = lock(&self.banks);
        let free = |b: &Bank| match b {
            Bank::Free => true,
            Bank::Taken => false,
            Bank::Since(when) => through(*when),
        };
        let bank = banks.iter().position(free).ok_or("the card is not through with any of the views yet")?;
        banks[bank] = Bank::Taken;
        Ok(Place { pass: self, bank })
    }

    /// The guides for a size: those there are, or new ones.
    pub(crate) fn outputs(&self, size: [u32; 2]) -> Result<Arc<Outputs>, String> {
        lock(&self.left).retain(|(when, _)| !through(*when));
        let mut all = lock(&self.outputs);
        if let Some(o) = all.as_ref().filter(|o| o.size == size) {
            return Ok(o.clone());
        }
        let make = |format, what| texture(&self.device, size, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, what);
        let made = Arc::new(Outputs {
            size,
            colours: make(10, "guide with the surfaces' colours")?,
            reflected: make(10, "guide with what surfaces reflect")?,
            normals: make(10, "guide with the surfaces' normals")?,
            hit: make(54, "guide with the reflections' distances")?,
            responsivity: make(54, "guide with what changed")?,
            specular_motion: make(34, "guide with the reflections' motion")?,
            histories: [make(10, "history of the guides")?, make(10, "history of the guides")?],
            last: Mutex::default(),
        });
        tracing::info!("Ray Reconstruction: guides made for {}x{}, {} MiB", size[0], size[1], u64::from(size[0]) * u64::from(size[1]) * 48 >> 20);
        if let Some(old) = all.replace(made.clone()) {
            lock(&self.left).push((Instant::now(), old));
        }
        Ok(made)
    }

    fn at(&self, place: &Place, n: usize) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: self.cpu + (place.bank * VIEWS + n) * self.step }
    }

    /// A texture's view for reading at `t<n>`; of none, one that reads as nought.
    fn read(&self, place: &Place, n: usize, of: Option<&ID3D12Resource>, format: u32) {
        let words = [format, 4, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, 0, 0, 1, 0, 0, 0, 0];
        // SAFETY: a texture that lives, or none; a place of ours nobody reads now.
        unsafe { self.device.CreateShaderResourceView(of, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&words)), self.at(place, n)) };
    }

    /// The same of one of the engine's (`format` 0: as it is). `None`: the card cannot show it so.
    fn read_tex(&self, place: &Place, n: usize, tex: &Tex, format: u32) -> Option<()> {
        let words = [format, 4, D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, 0, 0, 1, 0, 0, 0, 0];
        let (words, _) = tex.view(Some(&words), false)?;
        // SAFETY: a texture of ours and a description it was asked about; the place as above.
        unsafe { self.device.CreateShaderResourceView(&tex.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&words)), self.at(place, n)) };
        Some(())
    }

    /// Marker `m` of `of` at `t<n>`: two words.
    fn read_marker(&self, place: &Place, n: usize, of: Option<&ID3D12Resource>, m: u32) {
        let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_UINT,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Buffer: D3D12_BUFFER_SRV { FirstElement: 2 * u64::from(m), NumElements: 2, ..Default::default() } },
        };
        // SAFETY: as in `read`.
        unsafe { self.device.CreateShaderResourceView(of, Some(&desc), self.at(place, n)) };
    }

    fn write(&self, place: &Place, n: usize, of: &ID3D12Resource, format: u32) {
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: DXGI_FORMAT(format as i32), ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D, ..Default::default() };
        // SAFETY: as in `read`.
        unsafe { self.device.CreateUnorderedAccessView(of, None, Some(&desc), self.at(place, READ + n)) };
    }

    /// Words of a buffer (buffer, first word, words) at `u<n>`; of none, one that reads as nought. `raw`: as plain bytes.
    fn write_words(&self, place: &Place, n: usize, of: Option<(&ID3D12Resource, u64, u32)>, raw: bool) {
        let (first, count) = of.map_or((0, 1), |(_, first, count)| (first, count));
        let (format, stride, flags) = if raw { (DXGI_FORMAT_R32_TYPELESS, 0, D3D12_BUFFER_UAV_FLAG_RAW) } else { (DXGI_FORMAT_UNKNOWN, 4, D3D12_BUFFER_UAV_FLAG_NONE) };
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV { FirstElement: first, NumElements: count, StructureByteStride: stride, CounterOffsetInBytes: 0, Flags: flags },
            },
        };
        // SAFETY: as in `read`.
        unsafe { self.device.CreateUnorderedAccessView(of.map(|o| o.0), None, Some(&desc), self.at(place, READ + n)) };
    }

    /// Records the pass. The surfaces, depth, motion and what else it reads are at home. What it writes is at home before and after it. The list's state
    /// is ours afterwards.
    #[expect(clippy::too_many_arguments, reason = "all of it is the call's")]
    pub(crate) fn record(
        &self,
        list: &ID3D12GraphicsCommandList7,
        place: &Place,
        outputs: &Outputs,
        call: &Call,
        tries: &Tries,
        surfaces: &Surfaces,
        [depth, motion]: [&Tex; 2],
        more: &More,
    ) -> Result<Made, String> {
        let mut p = Present::default();
        for (n, tex, format) in [(0, &surfaces.colours, 29), (1, &surfaces.normals, 28), (2, &surfaces.reflected, 28)] {
            if !covers(tex, call.render) {
                return Err("the surfaces are smaller than what is drawn".into());
            }
            if self.read_tex(place, n, tex, format).is_none() {
                // (Colours the card does not show as sRGB the pass makes linear itself.)
                p.decode = n == 0 && self.read_tex(place, n, tex, 28).is_some();
                if !p.decode {
                    return Err(format!("texture {n} of the surfaces is of format {}", tex.format));
                }
            }
        }
        p.depth = covers(depth, call.render) && self.read_tex(place, 3, depth, 0).is_some();
        if !p.depth {
            self.read(place, 3, None, 41);
        }
        let extent = if call.motion_at_output { call.output } else { call.render };
        let format = motion_format(motion.format).filter(|_| covers(motion, extent) && call.motion_scale.iter().all(|v| v.is_finite()));
        p.motion = format.and_then(|f| self.read_tex(place, 6, motion, f)).map(|()| mapping(call));
        if p.motion.is_none() {
            self.read(place, 6, None, 34);
        }

        // Which history it reads and writes. From here on nothing fails: the next frame goes on from this one.
        let readable = p.depth && p.motion.is_some() && call.sample.usable();
        let valid = readable && call.camera.is_some();
        let (read, write) = {
            let mut last = lock(&outputs.last);
            let (candidate, write) = alignment::history(last.as_ref(), call.now, call.reset);
            let twice = last.as_ref().is_some_and(|l| l.now == call.now);
            let previous = last.filter(|l| candidate.is_some() && valid && l.matches(call.sample));
            p.alignment = alignment::align(call.sample, call.camera.as_ref(), previous.as_ref(), tries.jitter);
            *last = Some(Last { now: call.now, wrote: write, sample: call.sample, camera: call.camera, usable: valid && !twice });
            (previous.map(|l| l.wrote), write)
        };
        p.history = read.is_some();
        // (It wants the distances, depth, both frames' cameras, and motion of the size that is drawn: DLSS-RR guide, 3.4.8.)
        p.specular_motion = more.hit.is_some() && p.depth && p.motion.is_some() && !call.motion_at_output && call.camera.is_some() && p.alignment.projection.is_some();

        let marker = |on: bool| more.markers.filter(|_| on);
        self.read(place, 4, more.hit.as_ref().map(|h| h.texture), more.hit.as_ref().map_or(10, |h| h.format));
        self.read_marker(place, 5, marker(more.hit.is_some()), more.hit.as_ref().map_or(0, |h| h.marker));
        self.read(place, 7, read.map(|i| &outputs.histories[i]), 10);
        let tex = |n: usize, t: Option<&Tex>, format: u32, nothing: u32| {
            if t.and_then(|t| self.read_tex(place, n, t, format)).is_none() {
                self.read(place, n, None, nothing);
            }
        };
        let (water, glass) = (more.water.as_ref(), more.glass.as_ref());
        tex(8, water.map(|w| w.surface), 28, 28);
        tex(9, water.map(|w| w.depth), 0, 41);
        tex(10, water.map(|w| w.distance), 34, 34);
        tex(11, water.and_then(|w| w.rays), 42, 42);
        tex(12, glass.map(|g| g.layer), 17, 17);
        tex(13, glass.map(|g| g.distance), 34, 34);
        tex(14, glass.and_then(|g| g.rays), 42, 42);
        let finish = more.finish.as_ref();
        self.read(place, 15, finish.map(|f| f.normals), finish.map_or(28, |f| f.format));
        self.read(place, 16, finish.map(|f| f.flags), 62);
        self.read_marker(place, 17, marker(finish.is_some()), finish.map_or(0, |f| f.marker));
        let bias = water.and_then(|w| w.marker);
        self.read_marker(place, 18, marker(bias.is_some()), bias.map_or(0, |b| b.0));

        let written = [
            (&outputs.colours, 10),
            (&outputs.reflected, 10),
            (&outputs.normals, 10),
            (&outputs.hit, 54),
            (&outputs.histories[write], 10),
            (&outputs.responsivity, 54),
            (&outputs.specular_motion, 34),
        ];
        written.iter().enumerate().for_each(|(n, &(t, format))| self.write(place, n, t, format));
        self.write_words(place, 7, None, true);
        // (Whoever moved is put beside itself in the last frame first. That is kept up also while nobody asks: the next frame may.)
        let step = p.alignment.projection.as_ref().filter(|_| p.specular_motion).map(objects::eye_step);
        let moved = step.zip(more.objects.as_ref()).filter(|(step, o)| o.store.prepare(list, call.now, *step, o.words.is_some()));
        let met = moved.and_then(|(_, o)| o.words.map(|(words, row)| (o, words, row)));
        p.met = met.map(|(o, _, row)| [row, o.shift]);
        self.write_words(place, 8, met.map(|(_, words, _)| words.view()), false);
        self.write_words(place, 9, met.map(|(o, ..)| o.store.pairs()).map(|(pairs, words)| (pairs, 0, words)), false);

        let words = words(call, tries, &p, more);
        let all = written.map(|(t, _)| t);
        turn(list, &all, true);
        // SAFETY: an open list; objects of ours that live as long as the program, textures the caller keeps until the card is through.
        unsafe {
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetComputeRootSignature(&self.signature);
            list.SetPipelineState(&self.state);
            list.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: self.gpu + (place.bank * VIEWS * self.step) as u64 });
            list.Dispatch(call.render[0].div_ceil(GROUP), call.render[1].div_ceil(GROUP), 1);
        }
        turn(list, &all, false);
        Ok(Made { readable, specular_motion: p.specular_motion })
    }
}

/// A root signature with these parameters.
pub(super) fn signature(device: &ID3D12Device, parameters: &[D3D12_ROOT_PARAMETER1], what: &str) -> Result<ID3D12RootSignature, String> {
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumParameters: parameters.len() as u32, pParameters: parameters.as_ptr(), ..Default::default() },
        },
    };
    // SAFETY: a description that lives for the calls.
    unsafe {
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).map_err(err(what))?;
        let blob = blob.ok_or("no root signature")?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes).map_err(err(what))
    }
}

/// A pipeline of the program in `code`.
pub(super) fn state(device: &ID3D12Device, signature: &ID3D12RootSignature, code: &[u8], what: &str) -> Result<ID3D12PipelineState, String> {
    let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
        ..Default::default()
    };
    // SAFETY: a description that lives for the call, a program of ours; the signature is given back once.
    unsafe {
        let state = device.CreateComputePipelineState(&desc);
        std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
        state.map_err(err(what))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    fn call() -> Call {
        Call {
            now: Now { frame: 5, generation: 1 },
            render: [2656, 1104],
            output: [3440, 1440],
            motion_scale: [-2656.0, 1104.0],
            motion_at_output: false,
            inverted: true,
            sample: Sample { native: [0.25, -0.125], ..Default::default() },
            camera: Some(Camera {
                eye: [0.0; 3],
                world_to_view: [[0.0; 4]; 4],
                view_to_clip: [[0.0; 4]; 4],
                right: [1.0, 2.0, 3.0],
                up: [4.0, 5.0, 6.0],
                back: [7.0, 8.0, 9.0],
                tan_half: [1.5, 0.5],
                planes: [0.1, 5000.0],
            }),
            reset: false,
        }
    }

    #[test]
    fn the_words_are_where_the_program_has_them() {
        let (call, tries) = (call(), Tries::default());
        let p = Present {
            depth: true,
            motion: Some(mapping(&call)),
            history: true,
            alignment: Alignment { current: [0.25, -0.125], previous: [0.5, 0.0], delta: [0.25, 0.125], projection: Some([[10.0; 4], [11.0; 4], [12.0; 4]]), tan_half: [1.25, 0.75] },
            ..Default::default()
        };
        let w = words(&call, &tries, &p, &More::default());
        let f = |i: usize| f32::from_bits(w[i]);
        assert_eq!(&w[..2], &[2656, 1104]);
        // Depth (2), inverted (4), camera (16), the third formula (2 << 5), motion (128), history (256), the last frame's depth (2048).
        assert_eq!(w[2], 2 | 4 | 16 | 2 << 5 | 128 | 256 | 2048);
        assert_eq!([4, 5, 6, 7].map(f), [1.5, 0.5, 0.1, 5000.0]);
        assert_eq!([8, 9, 10, 12, 13, 14, 16, 17, 18].map(f), [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]);
        assert_eq!([20, 21, 22, 23].map(f), [-2656.0, 1104.0, 1.0, 1.0]);
        assert_eq!([28, 29, 30, 31].map(f), [0.25, -0.125, 0.25, 0.125]);
        assert_eq!([32, 36, 40, 44, 45, 46, 47].map(f), [10.0, 11.0, 12.0, 1.25, 0.75, 0.5, 0.0]);
        assert_eq!((w[3], w[24], w[48], w[52], w[53], f(54)), (0, 0, 0, 0, 0, 1.0));
        // Without a camera what is reflected is what the surface has.
        let blind = Call { camera: None, ..call };
        assert_eq!(words(&blind, &tries, &p, &More::default())[2] & (3 << 5 | flag::CAMERA), 0);
    }

    #[test]
    fn motion_of_the_outputs_size_is_brought_to_the_drawn_one() {
        let of = Call { render: [100, 50], output: [200, 200], motion_scale: [2.0, 4.0], motion_at_output: true, ..call() };
        assert_eq!(mapping(&of), [[1.0, 1.0], [2.0, 4.0]]);
        assert_eq!(mapping(&Call { motion_at_output: false, ..of }), [[2.0, 4.0], [1.0, 1.0]]);
    }

    #[test]
    fn a_call_has_its_views_until_the_card_is_through() {
        let Some(gpu) = Gpu::get() else { return };
        let pass = Pass::new(&gpu.device).unwrap();
        let held: Vec<_> = (0..BANKS).map(|_| pass.place().unwrap()).collect();
        assert!(pass.place().is_err());
        drop(held);
        // (Without a renderer the card is through with everything.)
        assert!(pass.place().is_ok());
        assert!(gpu.complaints().is_empty());
    }
}
