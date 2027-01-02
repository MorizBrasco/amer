// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Structures rays are traced through (`docs/PC_RENDER.md`, "Structures").
//!
//! The engine describes geometry, asks how big a structure of it gets, takes memory for it, and has it built, updated and made smaller by the
//! console's builder. Here the card's own builder does that, and the engine deals in the card's own addresses: the memory it takes for
//! structures is a [`Field`] of ours. So what it writes into its lists of instances, binds, compares and gives back is right as it stands, and
//! nothing is looked up or exchanged on the way.
//!
//! Three things a PC's builder does not know are done for it here and in the recorder's part ([`super::recorder`], `structures.rs`):
//!
//! * Triangles whose corners are packed in blocks and positions in 8 bytes are unpacked just before a build ([`Geometry`]).
//! * A structure that comes finished in one of the game's files is the console's own. The geometry it was made of comes with it, and it is
//!   built from that.
//! * A program that hit something reads the triangle's corners out of the console's structure. They are kept in a pool beside ours.
use std::collections::{HashMap, VecDeque};
use std::hash::Hasher;
use std::ops::Not;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory4};
use windows::core::{Interface, w};

use super::fast::Sum;
use super::field::{ALIGN, Field};
use super::mapper::Mapper;
use super::views::Mapped;
use crate::d3d::err;
use crate::title::get;

/// Parses an opt-in boolean environment string (`1`, `on`, `true`, `yes`).
pub(super) fn enabled(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
}

/// Batch-local RT decode reuse, inline run words, PSO grouping, redundant root-bind elision, and batched counters.
/// Set `LARP_PC_RT_OPT=0` (or `off`/`false`/`no`) to restore the unoptimized path.
pub(super) fn rt_opt() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("LARP_PC_RT_OPT")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

/// Addresses for structures; and for what is kept beside them, which programs reach by 32 bits.
const SPAN: u64 = 2 << 30;
const POOL: u64 = 4 << 30;
/// "Nowhere", where a program looks for the triangles it hit.
pub(super) const NOWHERE: u32 = u32::MAX;
/// What the list of places says of a structure whose triangles are not kept. (Of memory without one it says [`NOWHERE`].)
const UNKEPT: u32 = NOWHERE - 1;
/// Frames after which the card is through with every list recorded before now (`places` GPU `WriteBufferImmediate` settle window).
const THROUGH: u64 = super::field::FRAMES;
/// A word the card writes into `places`: `(gpu_va, value)`.
pub(super) type Word = (u64, u32);

/// Kinds of structures, as the API numbers them: one of instances, one of geometry.
pub(super) const TOP: u32 = 0;
const BOTTOM: u32 = 1;
pub(super) const ALLOW_UPDATE: u32 = 1;
pub(super) const ALLOW_COMPACTION: u32 = 2;
const FAST_TRACE: u32 = 4;
const FAST_BUILD: u32 = 8;
const PERFORM_UPDATE: u32 = 0x20;
/// The flags a PC has. (The engine's others are the console's own.)
const KNOWN: u32 = 0x3f;

/// Formats the console has and a PC does not: numbers of corners packed in blocks (a PC's "16 bits of any kind"), positions in 8 bytes (a
/// PC's two floats).
const PACKED: u32 = 53;
const SMALL: u32 = 16;
const NUMBERS_16: u32 = 57;
const NUMBERS_32: u32 = 42;
const FLOATS_3: u32 = 6;
/// The bytes in front of positions in 8 bytes that say how to read them.
pub(super) const SMALL_HEAD: u64 = 32;
/// Words before a packed buffer's blocks, and the least it has behind them.
pub(super) const PACKED_HEAD: u64 = 12;

/// What a structure is made of: the API's description of it, as the engine has written it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Inputs {
    pub(super) kind: u32,
    pub(super) flags: u32,
    /// Geometries, or instances.
    pub(super) count: u32,
    /// Geometries: one behind the other (0), or an address for each.
    layout: u32,
    /// Where they are.
    pub(super) at: u64,
}

impl Inputs {
    /// A structure rays go through without hitting anything.
    pub(super) fn of_nothing() -> Inputs {
        Inputs { kind: BOTTOM, flags: FAST_TRACE, count: 0, layout: 0, at: 0 }
    }

    #[cfg(test)]
    pub(super) fn new(kind: u32, flags: u32, count: u32, at: u64) -> Inputs {
        Inputs { kind, flags, count, layout: 0, at }
    }

    /// The flags for the card's builder. Rays go through the structures of instances many times a frame, and they are small: they are built to
    /// be traced fast, not to be built fast.
    pub(super) fn wanted(&self) -> u32 {
        let flags = self.flags & KNOWN & !PERFORM_UPDATE;
        if self.kind == TOP && flags & FAST_BUILD != 0 { flags & !FAST_BUILD | FAST_TRACE } else { flags }
    }

    /// The geometries of a structure (none of one of instances).
    ///
    /// # Safety
    /// The engine's own, alive for the call.
    pub(super) unsafe fn geometries(&self) -> Vec<Geometry> {
        if self.kind == TOP || self.at == 0 {
            return Vec::new();
        }
        // SAFETY: the caller's: so many descriptions, or addresses of them, of seven words each.
        (0..self.count as usize)
            .map(|i| unsafe { Geometry(if self.layout == 0 { get(self.at as usize + 56 * i) } else { get(get::<usize>(self.at as usize + 8 * i)) }) })
            .collect()
    }

    /// A number for all that must be the same for a structure to be brought up to date and not built anew.
    pub(super) fn sum(&self, geometries: &[Geometry]) -> u64 {
        let mut sum = Sum::default();
        sum.write_u32(self.kind);
        sum.write_u32(self.wanted());
        // (Instances come and go: a structure of them is always built.)
        sum.write_u32(if self.kind == TOP { 0 } else { self.count });
        for g in geometries {
            let [kind, transform, formats, counts, ..] = g.0;
            [kind, u64::from(transform != 0), formats, counts].iter().for_each(|&w| sum.write_u64(w));
        }
        sum.finish()
    }
}

/// One geometry of a structure: the API's description with the console's formats in it. In words of 8 bytes: what it is and its flags; where
/// it is moved to (an address of 3 rows of 4 floats, or 0); the formats of the corners' numbers and of the corners; how many of each; where the
/// numbers are; where the corners are; from one to the next. Boxes have how many, where, and from one to the next from the second word on.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Geometry(pub(super) [u64; 7]);

impl Geometry {
    /// (Everything else the API knows is boxes.)
    pub(super) fn of_triangles(&self) -> bool {
        self.0[0] as u32 == 0
    }
    pub(super) fn transform(&self) -> u64 {
        if self.of_triangles() { self.0[1] } else { 0 }
    }
    /// The formats of the corners' numbers and of the corners.
    fn formats(&self) -> (u32, u32) {
        (self.0[2] as u32, (self.0[2] >> 32) as u32)
    }
    /// How many numbers of corners and how many corners there are.
    pub(super) fn counts(&self) -> (u32, u32) {
        let (numbers, corners) = (self.0[3] as u32, (self.0[3] >> 32) as u32);
        (if self.formats().0 == 0 { 0 } else { numbers }, corners)
    }
    pub(super) fn numbers_at(&self) -> u64 {
        self.0[4]
    }
    /// Where the corners (or the boxes) are.
    pub(super) fn corners_at(&self) -> u64 {
        if self.of_triangles() { self.0[5] } else { self.0[2] }
    }
    /// Bytes from one corner (or box) to the next. (The highest of the 16 bits the console has for it says something else.)
    pub(super) fn stride(&self) -> u64 {
        if self.of_triangles() { self.0[6] & 0x7fff } else { self.0[3] }
    }
    /// A packed triangle's first and last corner change places.
    pub(super) fn turned(&self) -> bool {
        self.of_triangles() && self.0[6] & 0x8000 != 0
    }
    pub(super) fn packed(&self) -> bool {
        self.of_triangles() && self.formats().0 == PACKED
    }
    pub(super) fn small(&self) -> bool {
        self.of_triangles() && self.formats().1 == SMALL
    }

    pub(super) fn triangles(&self) -> u32 {
        if !self.of_triangles() {
            return 0;
        }
        let (numbers, corners) = self.counts();
        (if self.formats().0 == 0 { corners } else { numbers }) / 3
    }

    /// The bytes its corners' numbers take when they are unpacked (two triangles at a time), and its corners.
    pub(super) fn unpacked(&self) -> [u64; 2] {
        let numbers = if self.packed() { 12 * u64::from(self.triangles().div_ceil(2)) } else { 0 };
        let corners = if self.small() { 12 * u64::from(self.counts().1) } else { 0 };
        [numbers, corners].map(|n| n.next_multiple_of(ALIGN))
    }

    /// The bytes of its corners' numbers and of its corners, as the engine has them, at least.
    pub(super) fn bytes(&self) -> [u64; 2] {
        let (numbers, corners) = self.counts();
        let of_numbers = match self.formats().0 {
            0 => 0,
            PACKED => PACKED_HEAD + 4 * u64::from(self.triangles()),
            NUMBERS_32 => 4 * u64::from(numbers),
            _ => 2 * u64::from(numbers),
        };
        let all = if self.of_triangles() { u64::from(corners) } else { self.0[1] };
        [of_numbers, all * self.stride()]
    }

    /// For the card: `places` are where it is moved to, its corners' numbers and its corners (or boxes), the way the card takes them.
    pub(super) fn for_card(&self, places: [u64; 3]) -> D3D12_RAYTRACING_GEOMETRY_DESC {
        let [transform, numbers_at, corners_at] = places;
        let flags = D3D12_RAYTRACING_GEOMETRY_FLAGS((self.0[0] >> 32) as i32 & 3);
        if !self.of_triangles() {
            let boxes = D3D12_RAYTRACING_GEOMETRY_AABBS_DESC {
                AABBCount: self.0[1],
                AABBs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: corners_at, StrideInBytes: self.stride() },
            };
            return D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
                Flags: flags,
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 { AABBs: boxes },
            };
        }
        let (numbers, corners) = self.counts();
        let (of_numbers, of_corners) = self.formats();
        let triangles = D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
            Transform3x4: transform,
            IndexFormat: DXGI_FORMAT(if self.packed() { NUMBERS_16 } else { of_numbers } as i32),
            VertexFormat: DXGI_FORMAT(self.corners_format() as i32),
            IndexCount: if self.packed() { 3 * self.triangles() } else { numbers },
            VertexCount: corners,
            IndexBuffer: numbers_at,
            VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: corners_at, StrideInBytes: if of_corners == SMALL { 12 } else { self.stride() } },
        };
        D3D12_RAYTRACING_GEOMETRY_DESC { Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES, Flags: flags, Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 { Triangles: triangles } }
    }

    /// The format of its corners on the card.
    pub(super) fn corners_format(&self) -> u32 {
        if self.small() { FLOATS_3 } else { self.formats().1 }
    }
    /// The bytes of one of its corners' numbers on the card.
    pub(super) fn number_bytes(&self) -> u32 {
        match self.formats().0 {
            0 => 0,
            NUMBERS_32 => 4,
            _ => 2,
        }
    }
}

/// What a structure was built as.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Built {
    pub(super) flags: u32,
    /// See [`Inputs::sum`].
    pub(super) sum: u64,
    /// Made smaller since.
    pub(super) small: bool,
}

/// Memory of one structure.
#[derive(Clone, Copy, Debug, Default)]
struct Taken {
    len: u64,
    /// It lies in the stretch the engine deals out by itself.
    dealt: bool,
    /// It lies among all others in place of a piece of the stretch beginning here ([`bvh_mem_eh`]), and goes with it at the latest.
    instead: Option<u64>,
    built: Option<Built>,
    /// What is kept beside it, in the pool: where, and how much.
    beside: Option<(u64, u64)>,
    /// What the card is to write into `places` behind its build, and in which frame that was recorded.
    says: Option<u32>,
    since: u64,
}

/// Programs of ours that run for builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Program {
    Triangles,
    Corners,
    Positions,
    Instances,
}

const CODE: [&[u8]; 4] = [
    include_bytes!("../../shaders/rays_triangles.dxil"),
    include_bytes!("../../shaders/rays_corners.dxil"),
    include_bytes!("../../shaders/rays_positions.dxil"),
    include_bytes!("../../shaders/rays_instances.dxil"),
];

/// Shared graphics-queue RTAS scratch bench (`LARP_PC_SHARED_BENCH=0` reverts to per-recorder benches).
pub(super) fn shared_bench_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("LARP_PC_SHARED_BENCH").ok().as_deref().map(str::trim).map(str::to_ascii_lowercase).as_deref(),
            Some("0" | "off" | "false" | "no")
        )
    })
}

/// Whether new file RTAS structures wait their turn when the engine's RTAS budget is full on tight cards
/// (`LARP_PC_RAYS_TURNS=0` disables).
pub(super) fn new_ones_wait() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let off = |name: &str| {
            std::env::var(name)
                .ok()
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .is_some_and(|v| matches!(v.as_str(), "0" | "off" | "false" | "no"))
        };
        !off("LARP_PC_RAYS_TURNS") && !off("CLANCY_NATIVE_RAYS_TURNS")
    })
}

/// Shared scratch buffer for graphics-queue RTAS builds (cloned by COM handle per open command list).
#[derive(Clone)]
pub(super) struct SharedBench {
    pub(super) buffer: ID3D12Resource,
    pub(super) va: u64,
    pub(super) bytes: u64,
}

/// Since the start.
#[derive(Default)]
pub(crate) struct Counts {
    pub(super) built: AtomicU64,
    pub(super) updated: AtomicU64,
    /// Those the engine wanted brought up to date, but there was nothing the same to start from.
    pub(super) anew: AtomicU64,
    pub(super) of_files: AtomicU64,
    /// File builds whose geometry metadata matched the previously built BLAS at the same VA.
    pub(super) repeated_files: AtomicU64,
    /// Packed-index decode dispatches reused within the same batch (`[builds, refits]`).
    pub(super) indices_reused: [AtomicU64; 2],
    pub(super) of_instances: AtomicU64,
    pub(super) instances: AtomicU64,
    pub(super) made_small: AtomicU64,
    pub(super) unpacked: AtomicU64,
    pub(super) triangles: AtomicU64,
    /// Static BLASes promoted from `FAST_BUILD` to `FAST_TRACE` without growing result size.
    pub(super) fast_trace_blas: AtomicU64,
    /// Scratch bench buffers currently live (1 shared for graphics + any private compute benches) and their total bytes.
    pub(super) benches: AtomicU64,
    pub(super) bench_bytes: AtomicU64,
    /// File structures deferred to a later frame while the engine's RTAS budget was full, and max per frame.
    waited: AtomicU64,
    waited_most: AtomicU64,
    /// Peak bytes counted by the engine's RTAS budget and its current cap.
    counted: AtomicU64,
    allowed: AtomicU64,
    /// Sizes the engine asked for; memory it took and gave back; what there was none for.
    asked: AtomicU64,
    taken: AtomicU64,
    given_back: AtomicU64,
    refused: AtomicU64,
}

/// See the module.
pub(crate) struct Rays {
    device: ID3D12Device5,
    structures: Field,
    /// Where the triangles of a structure's geometry are kept, and for one of instances where each instance's are.
    pool: Field,
    /// For every [`ALIGN`] bytes of the structures' memory: where in the pool the triangles of the one that begins there are.
    /// Written by the card via `WriteBufferImmediate` behind each build so no TLAS ever references an unbuilt BLAS.
    places: Mapped,
    /// Entries of `places` scheduled for GPU `WriteBufferImmediate`: settled on CPU once the card is through with those lists.
    placed: Mutex<VecDeque<(u64, u32)>>,
    /// By their places. Each belongs to whoever took it, until it is given back.
    taken: Mutex<HashMap<u64, Taken>>,
    /// Those that were given back, and still stay in the list of places until the card is through with them (`since`, `at`, `len`).
    fading: Mutex<Vec<(u64, u64, u64)>>,
    /// The stretch the engine deals out by itself.
    dealt: Mutex<Vec<(u64, u64)>>,
    /// Single shared scratch bench for all graphics-queue RTAS builds (Darner `4cc5eefa`, starts at `8 MiB` on `<=6 GB`).
    bench: Mutex<Option<SharedBench>>,
    /// Turns gate for new file structures when the engine's RTAS room is full on tight cards (Clancy `v3.1.14`).
    turns: Turns,
    pub(super) signature: ID3D12RootSignature,
    programs: [ID3D12PipelineState; 4],
    /// A structure with no instances, for programs whose own is not there.
    pub(super) nothing: u64,
    /// The bytes a structure without geometry takes.
    pub(super) least: u64,
    /// Structures are built (else rays hit nothing, for a comparison).
    on: bool,
    /// Static BLASes (`!ALLOW_UPDATE`) are promoted to `FAST_TRACE` when result size fits (`LARP_PC_RENDER_RAYS_FAST=0` disables).
    fast: bool,
    /// NVIDIA NVAPI op98 triangle-vertex fetch active: BLASes are built with `ALLOW_DATA_ACCESS_EX` and `pool` position copies are elided.
    elide_positions: AtomicBool,
    /// Flags a structure is not brought up to date with, though it was built with them.
    not_again: u32,
    frame: AtomicU64,
    old: Mutex<Vec<(u64, ID3D12Resource)>>,
    /// What became of each structure, if somebody looks at them ([`super::listing::follows_rays`]): when, what, its address, and a number.
    past: Mutex<Vec<(u64, &'static str, u64, u64)>>,
    pub(super) counts: Counts,
}

// SAFETY: D3D12 objects are free-threaded; the rest is atomics and mutexes.
unsafe impl Send for Rays {}
// SAFETY: as above.
unsafe impl Sync for Rays {}

/// Emits one or more `D3D12_GLOBAL_BARRIER` entries in a single `Barrier()` call.
fn emit_globals(list: &ID3D12GraphicsCommandList7, barriers: &[D3D12_GLOBAL_BARRIER]) {
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: barriers.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: barriers.as_ptr() },
    };
    // SAFETY: a list of the caller's; the barriers live for the call.
    unsafe { list.Barrier(&[group]) };
}

/// Unpack compute UAV writes (`triangles`/`corners`/`instances`) -> `BuildRaytracingAccelerationStructure` inputs
/// (and `batch.beside` compute reads when `had_beside` is true).
pub(super) fn barrier_unpack_to_build(list: &ID3D12GraphicsCommandList7, had_beside: bool) {
    let mut sync_after = D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE;
    if had_beside {
        sync_after |= D3D12_BARRIER_SYNC_COMPUTE_SHADING;
    }
    emit_globals(
        list,
        &[D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            SyncAfter: sync_after,
            AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
        }],
    );
}

/// `BuildRaytracingAccelerationStructure` (+ optional `unpacking`/`beside` compute writes) -> subsequent builds,
/// compactions, shader ray queries, bench reuse, and optional post-build compacted-size copy.
/// Each global barrier keeps `Sync`/`Access` strictly compatible on both Direct and Compute command lists.
pub(super) fn barrier_after_build(list: &ID3D12GraphicsCommandList7, compute_queue: bool, had_compute: bool, for_copy: bool) {
    let shading = if compute_queue { D3D12_BARRIER_SYNC_COMPUTE_SHADING } else { D3D12_BARRIER_SYNC_ALL_SHADING };
    let mut buf = [D3D12_GLOBAL_BARRIER::default(); 5];
    let mut n = 0;
    // 1. Built AS -> subsequent TLAS/BLAS builds & compactions.
    buf[n] = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
        SyncAfter: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE,
        AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
        AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
    };
    n += 1;
    // 2. Built AS -> inline RayQuery reads in shaders (never pairs RTAS_WRITE with shading stages).
    buf[n] = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
        SyncAfter: shading,
        AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
        AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
    };
    n += 1;
    // 3. Scratch/input bench buffers -> safe reuse by a subsequent batch's unpack compute or RTAS build on the same list.
    buf[n] = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
        SyncAfter: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE | D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
    };
    n += 1;
    // 4. Optional `unpacking` (`Step::Instances` -> `all.pool()`/`b.instances`) or `beside` (`Step::Positions`) UAV writes -> shader SRV reads.
    if had_compute {
        buf[n] = D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            SyncAfter: shading,
            AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
        };
        n += 1;
    }
    // 5. Optional post-build compacted-size UAV write -> CopyBufferRegion read.
    if for_copy {
        buf[n] = D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
            SyncAfter: D3D12_BARRIER_SYNC_COPY,
            AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
        };
        n += 1;
    }
    emit_globals(list, &buf[..n]);
}

/// `CopyRaytracingAccelerationStructure` (compaction) -> subsequent builds/compactions and shader ray queries.
pub(super) fn barrier_after_compact(list: &ID3D12GraphicsCommandList7, compute_queue: bool) {
    let shading = if compute_queue { D3D12_BARRIER_SYNC_COMPUTE_SHADING } else { D3D12_BARRIER_SYNC_ALL_SHADING };
    emit_globals(
        list,
        &[
            D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE,
                SyncAfter: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE,
                AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
                AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
            },
            D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE,
                SyncAfter: shading,
                AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
                AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
            },
        ],
    );
}

/// 8-byte compacted-size `CopyBufferRegion` -> subsequent title reads.
pub(super) fn barrier_after_size_copy(list: &ID3D12GraphicsCommandList7) {
    emit_globals(
        list,
        &[D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_COPY,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
            AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
        }],
    );
}

/// GPU `WriteBufferImmediate` to `places` -> subsequent `Step::Instances` compute SRV reads.
pub(super) fn barrier_after_places(list: &ID3D12GraphicsCommandList7) {
    emit_globals(
        list,
        &[D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_COPY,
            SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
            AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
        }],
    );
}

/// The API's description of a build's inputs. (`descriptions` has to live as long as it is used.)
pub(super) fn inputs(kind: u32, flags: u32, count: u32, instances: u64, descriptions: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE(kind as i32),
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(flags as i32),
        NumDescs: count,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: if kind == TOP {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: instances }
        } else {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: descriptions.as_ptr() }
        },
    }
}

/// Raw prebuild sizes `[result, scratch, update_scratch]` reported by D3D12 (0 on failure).
fn says(device: &ID3D12Device5, inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS) -> [u64; 3] {
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: a description that lives for the call, and our own answer.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut info) };
    [info.ResultDataMaxSizeInBytes, info.ScratchDataSizeInBytes, info.UpdateScratchDataSizeInBytes]
}

fn rounded(sizes: [u64; 3]) -> [u64; 3] {
    sizes.map(|n| n.max(1).next_multiple_of(ALIGN))
}

/// How much a structure takes, a build's own notes, and an update's (aligned).
fn ask(device: &ID3D12Device5, inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS) -> [u64; 3] {
    rounded(says(device, inputs))
}

/// Promotes a static BLAS (`!ALLOW_UPDATE`) from `FAST_BUILD` to `FAST_TRACE` iff its result size does not exceed
/// what the engine already queried and allocated for (`own[0]`). (LarpSandwich-FPS Wave 1 / `larp-more-better` `rt.rs`.)
fn chosen_flags(flags: u32, takes: impl Fn(u32) -> [u64; 3]) -> (u32, [u64; 3]) {
    let own = takes(flags);
    let fast = flags & !FAST_BUILD | FAST_TRACE;
    if flags & ALLOW_UPDATE != 0 || fast == flags || own[0] == 0 {
        return (flags, own);
    }
    let other = takes(fast);
    if other[0] == 0 || other[0] > own[0] { (flags, own) } else { (fast, other) }
}

/// A buffer of the card's own memory that builds work in: programs of ours and the builder read some of it and write some at the same time.
/// (It is made without a state for the whole of it, which would be one or the other.)
pub(super) fn own_buffer(device: &ID3D12Device, bytes: u64) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let properties = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let device: ID3D12Device10 = device.cast().map_err(err("the device is no ID3D12Device10"))?;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation.
    unsafe { device.CreateCommittedResource3(&properties, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_UNDEFINED, None, None, None, &mut made) }
        .map_err(err("a buffer for builds"))?;
    let made = made.ok_or("no buffer for builds")?;
    // SAFETY: a name for whoever looks at a capture.
    let _ = unsafe { made.SetName(w!("the builds' bench")) };
    Ok(made)
}

impl Rays {
    /// `mapper`: who puts memory behind the structures' addresses.
    pub(crate) fn new(device: &ID3D12Device, mapper: &Arc<Mapper>) -> Result<Rays, String> {
        let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: a plain query into our own structure.
        unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut options).cast(), size_of_val(&options) as u32) }.map_err(err("options 5"))?;
        if options.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_1.0 {
            return Err("this card traces no rays out of ordinary programs (DXR 1.1), which the game's light needs".into());
        }
        let own: ID3D12Device5 = device.cast().map_err(err("the device's ray tracing"))?;
        // SAFETY: plain creations; programs of ours, whose root signature stands in each of them.
        let (queue, signature, programs) = unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(err("the structures' queue"))?;
            let signature: ID3D12RootSignature = device.CreateRootSignature(0, CODE[0]).map_err(err("the builds' root signature"))?;
            let make = |code: &[u8]| {
                let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                };
                let made = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
                std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
                made.map_err(err("a program for builds"))
            };
            (queue, signature.clone(), [make(CODE[0])?, make(CODE[1])?, make(CODE[2])?, make(CODE[3])?])
        };
        let structures = Field::new(device, mapper, SPAN, true)?;
        let pool = Field::new(device, mapper, POOL, false)?;
        let places = Mapped::new(device, SPAN / ALIGN * 4)?;
        // SAFETY: the whole mapping, which is ours.
        unsafe { std::ptr::write_bytes(places.cpu as *mut u8, 0xff, places.bytes as usize) };
        let least = ask(&own, &inputs(BOTTOM, FAST_TRACE, 0, 0, &[]))[0];
        let nothing = empty(device, &own, &queue, &structures, mapper)?;
        // (The first of the pool is nobody's and stays noughts: where a program is led there, no triangle is found.)
        pool.take(ALIGN)?;
        Ok(Rays {
            device: own,
            nothing,
            least,
            on: std::env::var("LARP_PC_RENDER_RAYS").is_ok_and(|v| v.trim() == "0").not(),
            fast: std::env::var("LARP_PC_RENDER_RAYS_FAST").is_ok_and(|v| v.trim() == "0").not(),
            elide_positions: AtomicBool::new(false),
            not_again: if of_nvidia(device) { ALLOW_COMPACTION } else { 0 },
            structures,
            pool,
            places,
            placed: Mutex::default(),
            taken: Mutex::default(),
            fading: Mutex::default(),
            dealt: Mutex::default(),
            bench: Mutex::default(),
            turns: Turns::new(new_ones_wait()),
            signature,
            programs,
            frame: AtomicU64::new(0),
            old: Mutex::default(),
            past: Mutex::default(),
            counts: Counts::default(),
        })
    }

    /// Structures are built.
    pub(super) fn on(&self) -> bool {
        self.on
    }

    /// Enables or disables NVIDIA NVAPI op98 BLAS position-pool elision.
    pub(crate) fn set_elide_positions(&self, on: bool) {
        self.elide_positions.store(on, Relaxed);
    }

    /// Whether NVIDIA NVAPI op98 BLAS position-pool elision is active.
    pub(super) fn elide_positions(&self) -> bool {
        self.elide_positions.load(Relaxed)
    }

    /// The flags a structure built with `flags` is brought up to date with.
    pub(super) fn again(&self, flags: u32) -> u32 {
        flags & !self.not_again | PERFORM_UPDATE
    }

    pub(super) fn program(&self, which: Program) -> &ID3D12PipelineState {
        &self.programs[which as usize]
    }

    fn taken(&self) -> MutexGuard<'_, HashMap<u64, Taken>> {
        self.taken.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn fading(&self) -> MutexGuard<'_, Vec<(u64, u64, u64)>> {
        self.fading.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The card's address of the pool, and what programs that look instances up in it want to know of the structures' memory.
    pub(super) fn pool(&self) -> u64 {
        self.pool.va
    }
    pub(super) fn places(&self) -> (u64, [u32; 3]) {
        (self.places.va, [self.structures.va as u32, (self.structures.va >> 32) as u32, (SPAN / ALIGN) as u32])
    }

    /// An address lies in the structures' memory.
    pub(crate) fn holds(&self, at: u64) -> bool {
        at.wrapping_sub(self.structures.va) < SPAN
    }

    // -----------------------------------------------------------------------
    // What the engine asks.
    // -----------------------------------------------------------------------

    /// Raw prebuild sizes `[result, scratch, update_scratch]` for explicit build `flags` (respecting NVAPI op98 `elide_positions`).
    fn says(&self, of: &Inputs, flags: u32, geometries: &[Geometry]) -> [u64; 3] {
        // (The builder looks whether an address is there, not where it is.)
        let there = |address: u64| if address != 0 { ALIGN } else { 0 };
        let all: Vec<_> = geometries.iter().map(|g| g.for_card([there(g.transform()), if g.counts().0 != 0 { ALIGN } else { 0 }, ALIGN])).collect();
        if self.elide_positions() && of.kind == BOTTOM && !all.is_empty() {
            let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            if super::nvapi_rt::prebuild_blas_ex(&self.device, flags, &all, &mut info) && info.ResultDataMaxSizeInBytes > 0 {
                return [info.ResultDataMaxSizeInBytes, info.ScratchDataSizeInBytes, info.UpdateScratchDataSizeInBytes];
            }
        }
        says(&self.device, &inputs(of.kind, flags, if of.kind == TOP { of.count } else { all.len() as u32 }, ALIGN, &all))
    }

    /// How big a structure gets.
    pub(super) fn sizes(&self, of: &Inputs, geometries: &[Geometry]) -> [u64; 3] {
        self.counts.asked.fetch_add(1, Relaxed);
        rounded(self.says(of, of.wanted(), geometries))
    }

    /// The flags a structure is built with, and how big it gets: never bigger than [`Self::sizes`] says.
    pub(super) fn chosen(&self, of: &Inputs, geometries: &[Geometry]) -> (u32, [u64; 3]) {
        let flags = of.wanted();
        if !self.fast || of.kind == TOP || geometries.is_empty() || of.flags & PERFORM_UPDATE != 0 {
            return (flags, self.sizes(of, geometries));
        }
        self.counts.asked.fetch_add(1, Relaxed);
        let (picked, sizes) = chosen_flags(flags, |f| self.says(of, f, geometries));
        if picked != flags {
            self.counts.fast_trace_blas.fetch_add(1, Relaxed);
        }
        (picked, rounded(sizes))
    }

    /// The same for a description of the engine's.
    ///
    /// # Safety
    /// It and its geometries are alive for the call.
    pub(crate) unsafe fn sizes_of(&self, description: usize) -> [u64; 3] {
        // SAFETY: the caller's.
        unsafe {
            let of = get::<Inputs>(description);
            self.sizes(&of, &of.geometries())
        }
    }

    /// Memory for a structure: its address.
    pub(crate) fn take(&self, bytes: u64) -> Option<u64> {
        match self.structures.take(bytes) {
            Ok(at) => {
                self.counts.taken.fetch_add(1, Relaxed);
                self.notes("taken", at, bytes);
                self.taken().insert(at, Taken { len: bytes, ..Default::default() });
                Some(self.structures.va + at)
            }
            Err(_) => {
                self.counts.refused.fetch_add(1, Relaxed);
                None
            }
        }
    }

    /// A stretch the engine deals out by itself: memory comes behind the pieces.
    pub(crate) fn take_stretch(&self, bytes: u64) -> Option<u64> {
        let at = self.structures.take_bare(bytes)?;
        self.dealt.lock().unwrap_or_else(|e| e.into_inner()).push((at, bytes));
        Some(self.structures.va + at)
    }

    /// The engine dealt out a piece of its stretch. `false`: there is no memory for it.
    pub(crate) fn piece(&self, address: u64, bytes: u64) -> bool {
        if !self.holds(address) || bytes == 0 {
            return false;
        }
        let at = address - self.structures.va;
        if self.structures.back(at, bytes).is_err() {
            self.counts.refused.fetch_add(1, Relaxed);
            return false;
        }
        self.counts.taken.fetch_add(1, Relaxed);
        self.notes("dealt out", at, bytes);
        // (What lay there and began elsewhere is overwritten soon. One that begins at the same place gets a new entry when it is built.)
        self.fading().retain(|&(_, from, len)| {
            let over = from != at && from < at + bytes && at < from + len;
            if over {
                self.places.put((from / ALIGN) as u32, NOWHERE);
            }
            !over
        });
        let before = self.taken().insert(at, Taken { len: bytes, dealt: true, ..Default::default() });
        // (One that began there and that nobody told us the end of.)
        if let Some(t) = before {
            self.leaves(at, &t, self.frame.load(Relaxed));
        }
        true
    }

    /// The engine gives an address back (`why`: for whoever looks at it later). `true`: it was ours to deal out, and nobody else has to hear
    /// of it.
    pub(crate) fn given_back(&self, address: u64, why: &'static str) -> bool {
        if !self.holds(address) {
            return false;
        }
        let at = address - self.structures.va;
        self.notes(why, at, 0);
        let now = self.frame.load(Relaxed);
        // (The first piece of a stretch begins where the stretch does. The engine gives the stretch back when nothing of it is used.)
        let gone = self.taken().remove(&at);
        if let Some(t) = gone {
            self.leaves(at, &t, now);
            return !t.dealt;
        }
        let mut stretches = self.dealt.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = stretches.iter().position(|s| s.0 == at) {
            let (at, bytes) = stretches.swap_remove(i);
            let left: Vec<_> = self.taken().extract_if(|a, t| (at..at + bytes).contains(a) || t.instead == Some(at)).collect();
            left.iter().for_each(|(at, t)| self.leaves(*at, t, now));
            self.structures.leave_bare(at, bytes, now);
            return true;
        }
        // (A piece nobody told us of is the engine's own to give back.)
        !stretches.iter().any(|&(from, bytes)| (from..from + bytes).contains(&at))
    }

    fn notes(&self, what: &'static str, at: u64, number: u64) {
        if super::listing::follows_rays() {
            self.past.lock().unwrap_or_else(|e| e.into_inner()).push((self.frame.load(Relaxed), what, at, number));
        }
    }

    /// What became of each structure, a line each: the frame, what, its address, and a number (bytes, an entry, flags, or another address).
    pub(super) fn past(&self) -> String {
        let all = self.past.lock().unwrap_or_else(|e| e.into_inner());
        let mut text = format!("now {}\n", self.frame.load(Relaxed));
        all.iter().for_each(|(frame, what, at, number)| text.push_str(&format!("{frame} {what} {:#x} {number:#x}\n", self.structures.va + at)));
        text
    }

    fn leaves(&self, at: u64, t: &Taken, now: u64) {
        self.counts.given_back.fetch_add(1, Relaxed);
        // The list of places keeps it until its memory goes ([`Rays::frame`]): the card reads that list when it builds, and may be two frames behind.
        // The engine gives a structure back a frame or two after its last use.
        let mut fading = self.fading();
        fading.retain(|f| f.1 != at);
        fading.push((now, at, t.len));
        drop(fading);
        if let Some((place, bytes)) = t.beside {
            self.pool.leave(place, bytes, now);
        }
        if t.dealt {
            self.structures.leave_memory(at, t.len, now);
        } else {
            self.structures.leave(at, t.len, now);
        }
    }

    // -----------------------------------------------------------------------
    // What the recorder does.
    // -----------------------------------------------------------------------

    /// How much memory a structure's address has, and what was built there.
    pub(super) fn at(&self, address: u64) -> Option<(u64, Option<Built>)> {
        if !self.holds(address) {
            return None;
        }
        self.taken().get(&(address - self.structures.va)).map(|t| (t.len, t.built))
    }

    /// For diagnostics: what lies at an address where no structure's memory begins.
    pub(super) fn whereabouts(&self, address: u64) -> String {
        if !self.holds(address) {
            return format!("{address:#x}, not among the structures");
        }
        let at = address - self.structures.va;
        if let Some((from, len)) = self.taken().iter().map(|(from, t)| (*from, t.len)).find(|&(from, len)| (from..from + len).contains(&at)) {
            return format!("{address:#x}, {} bytes into one of {len}", at - from);
        }
        let dealt = self.dealt.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(from, len)| (from..from + len).contains(&at));
        format!("{address:#x}, {}", if dealt { "in a stretch of the engine's, dealt out to nobody" } else { "given back or never dealt out" })
    }

    /// Where a view of the structure at `address` leads: there if one is built, else to one with nothing in it.
    pub(super) fn shown(&self, address: u64) -> u64 {
        if self.at(address).is_some_and(|(_, built)| built.is_some()) { address } else { self.nothing }
    }

    /// A structure is built at an address from here on. `beside`: the bytes that are kept beside it; `top`: it is one of instances, of which there may be
    /// some more next time. Returns `(pool_offset_or_NOWHERE, optional_gpu_places_word)`.
    pub(super) fn built(&self, address: u64, built: Built, beside: u64, top: bool) -> (u32, Option<Word>) {
        let at = address.wrapping_sub(self.structures.va);
        let now = self.frame.load(Relaxed);
        self.notes("built", at, built.flags.into());
        let mut taken = self.taken();
        let Some(t) = taken.get_mut(&at) else { return (NOWHERE, None) };
        let serves = |have: u64| have >= beside && have <= 2 * beside.next_multiple_of(4096);
        if let Some((place, bytes)) = t.beside.filter(|&(_, bytes)| beside == 0 || !serves(bytes)) {
            self.pool.leave(place, bytes, now);
            t.beside = None;
        }
        if t.beside.is_none() && beside != 0 {
            let bytes = if top { beside + beside / 4 } else { beside };
            t.beside = self.pool.take(bytes).ok().map(|place| (place, bytes));
        }
        t.built = Some(built);
        let place = t.beside.map(|(place, _)| place as u32);
        // Nobody is an instance of a TLAS; for a BLAS, publish `places` via GPU WriteBufferImmediate behind its build.
        let word = self.word(at, t, (!top).then(|| place.unwrap_or(UNKEPT)), now);
        (place.unwrap_or(NOWHERE), word)
    }

    /// Computes the `(va, word)` for GPU `WriteBufferImmediate` behind a BLAS build/compaction so a TLAS recorded earlier
    /// never references a BLAS the GPU has not yet built (Polka / Hustler `590d540`).
    fn word(&self, at: u64, t: &mut Taken, says: Option<u32>, now: u64) -> Option<Word> {
        let entry = (at / ALIGN) as u32;
        let Some(word) = says else {
            t.says = None;
            self.places.put(entry, NOWHERE);
            return None;
        };
        if t.says == says {
            return None;
        }
        (t.says, t.since) = (says, now);
        self.placed.lock().unwrap_or_else(|e| e.into_inner()).push_back((now, entry));
        Some((self.places.va + 4 * u64::from(entry), word))
    }

    /// Reconciles `places` on CPU once all command lists that wrote these entries have completed on the GPU.
    fn settle(&self, now: u64) {
        let due: Vec<u32> = {
            let mut placed = self.placed.lock().unwrap_or_else(|e| e.into_inner());
            let many = placed.iter().take_while(|(since, _)| since + THROUGH <= now).count();
            placed.drain(..many).map(|e| e.1).collect()
        };
        if due.is_empty() {
            return;
        }
        let taken = self.taken();
        let fading = self.fading();
        for entry in due {
            let at = u64::from(entry) * ALIGN;
            match taken.get(&at) {
                Some(t) if t.says.is_some() && t.since + THROUGH > now => {}
                Some(Taken { says: Some(says), .. }) => self.places.put(entry, *says),
                _ if fading.iter().any(|f| f.1 == at) => {}
                _ => self.places.put(entry, NOWHERE),
            }
        }
    }

    /// A structure was made smaller: what is kept beside it goes along. Returns the GPU `WriteBufferImmediate` word to publish behind compaction.
    pub(super) fn made_small(&self, from: u64, to: u64) -> Option<Word> {
        let [from, to] = [from, to].map(|a| a.wrapping_sub(self.structures.va));
        self.notes("made smaller at", from, self.structures.va + to);
        let mut taken = self.taken();
        let &source = taken.get(&from)?;
        if !taken.contains_key(&to) {
            return None;
        }
        if let Some(t) = taken.get_mut(&from) {
            t.beside = None;
        }
        let now = self.frame.load(Relaxed);
        let t = taken.get_mut(&to)?;
        if let Some((place, bytes)) = t.beside.take() {
            self.pool.leave(place, bytes, now);
        }
        (t.built, t.beside) = (source.built.map(|b| Built { small: true, ..b }), source.beside);
        self.word(to, t, Some(source.beside.map_or(UNKEPT, |(place, _)| place as u32)), now)
    }

    /// For a structure of instances: where in the pool it is said where each one's triangles are.
    pub(super) fn beside(&self, address: u64) -> Option<u64> {
        self.taken().get(&address.wrapping_sub(self.structures.va))?.beside.map(|(place, _)| place)
    }

    /// Returns the shared graphics-queue RTAS scratch bench with at least `bytes` capacity,
    /// growing cleanly by power-of-two (starting at `min_bytes`) and retiring any smaller buffer.
    pub(super) fn shared_bench(&self, bytes: u64, min_bytes: u64) -> Result<SharedBench, String> {
        let mut shared = self.bench.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = shared.as_ref().filter(|b| bytes <= b.bytes) {
            return Ok(existing.clone());
        }
        let target = bytes.next_power_of_two().max(min_bytes);
        let device: ID3D12Device = self.device.cast().map_err(err("the device for a shared bench"))?;
        let buffer = own_buffer(&device, target)?;
        // SAFETY: plain virtual-address query on a live committed buffer.
        let va = unsafe { buffer.GetGPUVirtualAddress() };
        let made = SharedBench { buffer, va, bytes: target };
        self.counts.bench_bytes.fetch_add(target, Relaxed);
        if let Some(old) = shared.replace(made.clone()) {
            self.counts.bench_bytes.fetch_sub(old.bytes, Relaxed);
            self.no_longer(old.buffer);
        } else {
            self.counts.benches.fetch_add(1, Relaxed);
        }
        Ok(made)
    }

    /// Accounts for a private per-recorder bench (compute queue or `LARP_PC_SHARED_BENCH=0`).
    pub(super) fn record_private_bench(&self, added: u64, replaced: Option<u64>) {
        self.counts.bench_bytes.fetch_add(added, Relaxed);
        if let Some(prev) = replaced {
            self.counts.bench_bytes.fetch_sub(prev, Relaxed);
        } else {
            self.counts.benches.fetch_add(1, Relaxed);
        }
    }

    /// Whether a new structure of a file waits for a later frame while the engine's RTAS room is full on tight cards.
    pub(super) fn waits(&self, file: usize, most: u64) -> bool {
        self.on && self.turns.waits(file, most, super::card::is_tight())
    }

    /// One that did not wait was counted with so many bytes.
    pub(super) fn came(&self, bytes: u64) {
        self.turns.came(bytes);
    }

    /// Updates end-of-frame RTAS budget fullness and advances [`Turns`].
    pub(super) fn full(&self, bytes: [u64; 2]) {
        let c = &self.counts;
        c.counted.fetch_max(bytes[0], Relaxed);
        c.allowed.store(bytes[1], Relaxed);
        let waited = self.turns.ended(bytes[0], bytes[1], super::card::is_tight(), std::time::Instant::now());
        c.waited.fetch_add(waited, Relaxed);
        c.waited_most.fetch_max(waited, Relaxed);
    }

    /// A buffer the lists recorded so far still use.
    pub(super) fn no_longer(&self, buffer: ID3D12Resource) {
        self.old.lock().unwrap_or_else(|e| e.into_inner()).push((self.frame.load(Relaxed), buffer));
    }

    pub(super) fn frame(&self) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        // (Before the memory is anybody's again. Where something was built since, the entry is that one's.)
        {
            let taken = self.taken();
            self.fading().retain(|&(since, at, _)| {
                let stays = since + super::field::FRAMES > now;
                if !stays && taken.get(&at).is_none_or(|t| t.says.is_none()) {
                    self.places.put((at / ALIGN) as u32, NOWHERE);
                }
                stays
            });
        }
        self.settle(now);
        self.structures.frame(now);
        self.pool.frame(now);
        self.old.lock().unwrap_or_else(|e| e.into_inner()).retain(|(since, _)| since + super::field::FRAMES > now);
    }

    /// The buffers programs look a hit's triangle up in, for files: what their names end in, and the bytes that are used.
    pub(super) fn all(&self) -> [(&'static str, &ID3D12Resource, u64); 2] {
        [("-corners.bin", self.pool.resource(), self.pool.end()), ("-places.bin", &self.places.resource, self.places.bytes)]
    }

    /// Every structure in a line: its address, how much memory it has, what it was built as, and what is kept beside it.
    pub(super) fn text(&self) -> String {
        let mut lines: Vec<(u64, Taken)> = self.taken().iter().map(|(&at, &t)| (at, t)).collect();
        lines.sort_unstable_by_key(|(at, _)| *at);
        let mut text = format!("from {:#x}\n", self.structures.va);
        for (at, t) in lines {
            let built = t.built.map_or("not built".into(), |b| format!("flags {:#x}{}", b.flags, if b.small { " made smaller" } else { "" }));
            let beside = t.beside.map_or("nothing beside".into(), |(place, bytes)| format!("beside {place:#x}+{bytes:#x}"));
            text.push_str(&format!("{:#x} {:#x} {built} {beside}\n", self.structures.va + at, t.len));
        }
        text
    }

    /// The counters in one line.
    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let (mut alive, mut pieces, mut instead, mut built) = (0u64, 0u64, 0u64, 0u64);
        for t in self.taken().values() {
            alive += 1;
            pieces += if t.dealt { t.len } else { 0 };
            instead += if t.instead.is_some() { t.len } else { 0 };
            built += u64::from(t.built.is_some());
        }
        let stretch: u64 = self.dealt.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|s| s.1).sum();
        let ((taken, memory), (kept, pool)) = (self.structures.bytes(), self.pool.bytes());
        let instead_note = if instead != 0 { format!("; {} MiB among all others in place of pieces", instead >> 20) } else { String::new() };
        format!(
            "structures: {} built ({} of the game's files, {} in place of an update), {} brought up to date, {} of instances ({} instances), {} made smaller; {} buffers unpacked, \
             {} triangles kept; {alive} there ({built} built), {} MiB in pieces of the engine's {} MiB, {} MiB in all with {} MiB of memory, triangles beside them {} of {} MiB; \
             {} sizes asked, {} taken, {} given back, {} without memory, {} fast-trace BLAS; \
             {} file builds with matching metadata, packed indices reused {} on builds and {} on refits; {} benches ({} MiB); {} file waits (most {}/frame, peak {} of {} MiB){instead_note}",
            n(&c.built),
            n(&c.of_files),
            n(&c.anew),
            n(&c.updated),
            n(&c.of_instances),
            n(&c.instances),
            n(&c.made_small),
            n(&c.unpacked),
            n(&c.triangles),
            pieces >> 20,
            stretch >> 20,
            taken >> 20,
            memory >> 20,
            kept >> 20,
            pool >> 20,
            n(&c.asked),
            n(&c.taken),
            n(&c.given_back),
            n(&c.refused),
            n(&c.fast_trace_blas),
            n(&c.repeated_files),
            n(&c.indices_reused[0]),
            n(&c.indices_reused[1]),
            n(&c.benches),
            n(&c.bench_bytes) >> 20,
            n(&c.waited),
            n(&c.waited_most),
            n(&c.counted) >> 20,
            n(&c.allowed) >> 20,
        )
    }
}

/// Whether the card is one of NVIDIA's. (Its driver may stop for good where a structure that can be made smaller is brought up to date as one.)
fn of_nvidia(device: &ID3D12Device) -> bool {
    // SAFETY: plain queries.
    unsafe {
        let of = |f: IDXGIFactory4| f.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid())?.GetDesc1();
        CreateDXGIFactory1().and_then(of).is_ok_and(|d| d.VendorId == 0x10DE)
    }
}

/// Builds a structure without instances, and waits for it: its address.
fn empty(device: &ID3D12Device, own: &ID3D12Device5, queue: &ID3D12CommandQueue, structures: &Field, mapper: &Mapper) -> Result<u64, String> {
    let of = inputs(TOP, FAST_TRACE, 0, 0, &[]);
    let [bytes, notes, _] = ask(own, &of);
    let at = structures.va + structures.take(bytes)?;
    let scratch = own_buffer(device, notes)?;
    // SAFETY: a list of our own with one build into memory of ours, run to its end before anything of it goes.
    unsafe {
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err("an allocator"))?;
        let list: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(err("a list"))?;
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: at,
            Inputs: of,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
        };
        list.BuildRaytracingAccelerationStructure(&desc, None);
        list.Close().map_err(err("the empty structure's list"))?;
        mapper.before(queue)?;
        queue.ExecuteCommandLists(&[Some(list.cast().map_err(err("a list"))?)]);
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("a fence"))?;
        queue.Signal(&fence, 1).map_err(err("a signal"))?;
        fence.SetEventOnCompletion(1, Default::default()).map_err(err("a wait"))?;
        device.GetDeviceRemovedReason().map_err(err("the card, after an empty structure"))?;
    }
    Ok(at)
}

#[path = "rays_bvh_mem.rs"]
pub(super) mod bvh_mem_eh;
#[path = "rays_turns.rs"]
mod turns;
use turns::Turns;

#[cfg(test)]
#[path = "rays_tests.rs"]
mod tests;
