// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! True host-side `AliasPool` for `hustler-pc`: render-target / depth / pass-lifetime
//! textures placed in the engine's alias-pool virtual reservation share backing
//! `ID3D12Heap` memory on the GPU wherever the engine maps them over the same
//! physical pool pages (`system::memory::pool_page`).
//!
//! Opt-in only (`LARP_ALIAS_POOL=1`, default **OFF**) when async compute
//! (`LARP_PC_BESIDE`) is off. Because `hustler-pc` replaces RAGE9's command
//! recording with per-list `COMMON` boundaries and stubs `0x247_4F80`,
//! uncommitted per-texture heaps remain the clean default until full
//! cross-segment alias tracking is visually verified.
//!
//! Safety invariants (two-sided D3D12 Enhanced Barriers contract):
//! 1. Two textures overlap in a heap tile/range ONLY if the title mapped them to
//!    a shared physical pool page, AND partially-overlapping cross-format HDR float
//!    RW pairs (`R11G11B10F` / `R16G16B16A16F` / `R32G32B32A32F`) are isolated
//!    (PR #443 / VODKA #729).
//! 2. Non-depth single-sample 2D/3D textures on Tier 2+ tiled NVIDIA GPUs use
//!    `CreateReservedResource2` (`64KB_UNDEFINED_SWIZZLE`) + `UpdateTileMappings`
//!    sent on Queue 0 ahead of submission (`send`). Depth/stencil and MSAA textures
//!    use `CreatePlacedResource2` in the same heap.
//! 3. Every pooled texture is created with `D3D12_BARRIER_LAYOUT_UNDEFINED` and
//!    receives an explicit `UNDEFINED -> layout` barrier (with `FLAG_DISCARD` ONLY
//!    on RT/DS resources, per D3D12 Enhanced Barrier spec) whenever physical page
//!    ownership changes (intra-list in `layouts::Tracker`, cross-list in
//!    `submit::Submission` Queue-0 prelude).
//! 4. `LARP_CLEAR_POOLED_RT` (default ON): non-typeless single-sample pooled render
//!    targets transitioned from `UNDEFINED + DISCARD` into Read or UAV are cleared
//!    to zero via `ClearRenderTargetView`, matching console discard semantics.
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory4};
use windows::core::Interface;

use super::layouts::Range;
use super::textures::{DEPTH, Shape, TARGET, Tex};

fn typeless(format: u32) -> bool {
    matches!(
        format,
        1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97
    )
}

const PAGE: usize = 64 << 10;

/// Private data GUID under which a placed/reserved pooled resource holds its heap alive.
// {8E0B2F64-6C1D-4E57-9A33-51D0C7A4E2B9}
const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x8e0b2f64_6c1d_4e57_9a33_51d0c7a4e2b9);

fn parse_bool_env(name: &str) -> Option<bool> {
    match std::env::var(name).ok().as_deref().map(str::trim) {
        Some("0" | "false" | "FALSE" | "off" | "OFF" | "no" | "NO") => Some(false),
        Some("1" | "true" | "TRUE" | "on" | "ON" | "yes" | "YES") => Some(true),
        _ => None,
    }
}

fn beside_active() -> bool {
    match std::env::var("LARP_PC_BESIDE").ok().as_deref().map(str::trim) {
        None | Some("" | "0" | "off" | "OFF" | "none" | "NONE" | "false" | "FALSE") => false,
        Some(_) => true,
    }
}

/// Pure policy decision for whether host-side alias-pool sharing should run.
/// Default is `false` (opt-in via `LARP_ALIAS_POOL=1`) and always disabled when
/// async compute is active.
fn resolve_enabled(env_override: Option<bool>, beside: bool, async_off: bool) -> bool {
    if beside || !async_off {
        return false;
    }
    env_override.unwrap_or(false)
}

/// Whether host-side alias-pool sharing is enabled for this run.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| resolve_enabled(parse_bool_env("LARP_ALIAS_POOL"), beside_active(), crate::engine::threads::async_compute_off()))
}

/// Whether `LARP_CLEAR_POOLED_RT` is enabled (default ON; opt out with `LARP_CLEAR_POOLED_RT=0`).
pub(crate) fn clear_pooled_rt_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_bool_env("LARP_CLEAR_POOLED_RT").unwrap_or(true))
}

/// Per D3D12 Enhanced Barriers specification, `D3D12_TEXTURE_BARRIER_FLAG_DISCARD`
/// is ONLY valid when `LayoutBefore == UNDEFINED` AND the resource has
/// `ALLOW_RENDER_TARGET` or `ALLOW_DEPTH_STENCIL`. Non-RT/DS textures must use `NONE`.
#[inline]
pub(crate) fn discard_flag_for(flags: u32) -> D3D12_TEXTURE_BARRIER_FLAGS {
    if flags & (TARGET | DEPTH) != 0 {
        D3D12_TEXTURE_BARRIER_FLAG_DISCARD
    } else {
        D3D12_TEXTURE_BARRIER_FLAG_NONE
    }
}

/// Whether a pooled texture can be cleared to zero via `ClearRenderTargetView`
/// when discarded into Read/UAV (`LARP_CLEAR_POOLED_RT`).
#[inline]
pub(crate) fn can_clear_pooled_rt(tex: &Tex) -> bool {
    tex.pooled
        && !tex.depth()
        && (tex.flags & TARGET) != 0
        && tex.title.samples <= 1
        && !typeless(tex.format)
}

/// A title texture object registered at an address inside the alias pool.
struct Member {
    object: usize,
    end: usize,
    shape: Shape,
}

/// Host placement computed for one pool member.
struct Place {
    heap: usize,
    offset: u64,
    shape: Shape,
    format: u32,
    flags: u32,
    tiles: Option<Arc<[u32]>>,
    pages: Arc<[u64]>,
}

/// Where a pooled texture's host copy goes: placed at an offset or reserved with tiled mapping.
pub(crate) enum Where {
    Placed(ID3D12Heap, u64, Arc<[u64]>),
    Tiled(ID3D12Heap, Arc<[u32]>, Arc<[u64]>),
}

struct Layout {
    range: (usize, usize),
    placement: u64,
    heaps: Vec<ID3D12Heap>,
    places: HashMap<usize, Place>,
}

#[derive(Default)]
struct State {
    members: BTreeMap<usize, Member>,
    layouts: Vec<Layout>,
    refused: Vec<(usize, usize, u64)>,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

const LAID_OUT: usize = 0;
const PLACED_TEXTURES: usize = 1;
const LATE: usize = 2;
const UNLIKE: usize = 3;
const REFUSED: usize = 4;
const MORE_TILES: usize = 5;
const NO_HEAP: usize = 6;
const CLEARED: usize = 7;
const COUNTS: usize = 8;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// Last layout stats: `[members, own_bytes, heap_bytes, guest_page_bytes]`.
static LAST: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Registers a title texture created at `address..end` if it falls inside the alias pool.
pub(crate) fn member(object: usize, address: usize, end: usize, words: &[u32; 14]) {
    if address == 0 || end <= address {
        return;
    }
    if crate::system::memory::pool_range_of(address).is_none() {
        return;
    }
    let shape = Shape::of(words);
    state().get_or_insert_with(State::default).members.insert(address, Member { object, end, shape });
}

/// Unregisters a destroyed title texture object at `address`.
pub(crate) fn gone(object: usize, address: usize) {
    if address == 0 {
        return;
    }
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    if s.members.get(&address).is_some_and(|m| m.object == object) {
        s.members.remove(&address);
    }
}

/// Whether `address` currently belongs to a registered alias-pool member.
pub(crate) fn is_member_address(address: usize) -> bool {
    if address == 0 || !enabled() {
        return false;
    }
    crate::system::memory::pool_range_of(address).is_some()
}

/// Counts a placement that D3D12 refused (caller fell back to committed resource).
pub(crate) fn refused() {
    COUNT[REFUSED].fetch_add(1, Relaxed);
}

/// Attaches a private reference to `heap` on `resource` so the heap outlives the resource.
pub(crate) fn hold(resource: &ID3D12Resource, heap: &ID3D12Heap) -> bool {
    // SAFETY: live D3D12 objects; D3D12 AddRefs `heap` until `resource` is destroyed.
    match unsafe { resource.SetPrivateDataInterface(&KEY, heap) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(error = %e, "alias pool: SetPrivateDataInterface failed; falling back to committed"));
            false
        }
    }
}

/// `D3D12_RESOURCE_DESC` adjusted for `CreateReservedResource2` (`64KB_UNDEFINED_SWIZZLE`).
pub(crate) fn reserved_desc(desc: &D3D12_RESOURCE_DESC1) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: desc.Dimension,
        Alignment: 0,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: desc.DepthOrArraySize,
        MipLevels: desc.MipLevels,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Layout: if desc.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER {
            D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE
        } else {
            desc.Layout
        },
        Flags: desc.Flags,
    }
}

fn plain_desc(shape: &Shape, format: u32, flags: u32) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION(shape.dimension as i32),
        Width: shape.width,
        Height: shape.height,
        DepthOrArraySize: shape.depth.max(1) as u16,
        MipLevels: shape.mips as u16,
        Format: DXGI_FORMAT(format as i32),
        SampleDesc: DXGI_SAMPLE_DESC { Count: shape.samples.max(1), Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAGS(flags as i32),
        ..Default::default()
    }
}

fn desc1_of(d: &D3D12_RESOURCE_DESC) -> D3D12_RESOURCE_DESC1 {
    D3D12_RESOURCE_DESC1 {
        Dimension: d.Dimension,
        Alignment: d.Alignment,
        Width: d.Width,
        Height: d.Height,
        DepthOrArraySize: d.DepthOrArraySize,
        MipLevels: d.MipLevels,
        Format: d.Format,
        SampleDesc: d.SampleDesc,
        Layout: d.Layout,
        Flags: d.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    }
}

#[derive(Default)]
struct TileRanges {
    starts: Vec<u32>,
    counts: Vec<u32>,
}

fn ranges(tiles: &[u32]) -> TileRanges {
    let mut out = TileRanges::default();
    let adjacent = |a: &u32, b: &u32| a.checked_add(1) == Some(*b);
    for run in tiles.chunk_by(adjacent) {
        out.starts.push(run[0]);
        out.counts.push(run.len() as u32);
    }
    out
}

struct Mapping {
    resource: ID3D12Resource,
    heap: ID3D12Heap,
    ranges: TileRanges,
    tiles: u32,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Mapping {}

static MAPPINGS: Mutex<Vec<Mapping>> = Mutex::new(Vec::new());
static MAPPINGS_DUE: AtomicBool = AtomicBool::new(false);

/// Queues `UpdateTileMappings` for reserved texture `resource` over `heap` tiles,
/// to be flushed on Queue 0 immediately ahead of the next `ExecuteCommandLists` (`send`).
pub(crate) fn map(device: &ID3D12Device10, resource: &ID3D12Resource, heap: &ID3D12Heap, tiles: &[u32]) -> bool {
    let mut count = 0u32;
    // SAFETY: live reserved resource query.
    unsafe { device.GetResourceTiling(resource, Some(&mut count), None, None, None, 0, std::ptr::null_mut()) };
    if count == 0 || count as usize > tiles.len() || !hold(resource, heap) {
        COUNT[MORE_TILES].fetch_add(1, Relaxed);
        return false;
    }
    let mapping = Mapping {
        resource: resource.clone(),
        heap: heap.clone(),
        ranges: ranges(&tiles[..count as usize]),
        tiles: count,
    };
    MAPPINGS.lock().unwrap_or_else(PoisonError::into_inner).push(mapping);
    MAPPINGS_DUE.store(true, Release);
    true
}

/// Flushes all pending reserved-texture tile mappings directly onto Queue 0 ahead of `ExecuteCommandLists`.
pub(crate) fn send(queue: &ID3D12CommandQueue) {
    if !MAPPINGS_DUE.swap(false, Acquire) {
        return;
    }
    let mappings = std::mem::take(&mut *MAPPINGS.lock().unwrap_or_else(PoisonError::into_inner));
    if mappings.is_empty() {
        return;
    }
    for m in &mappings {
        let first = [D3D12_TILED_RESOURCE_COORDINATE::default()];
        let size = [D3D12_TILE_REGION_SIZE { NumTiles: m.tiles, UseBox: false.into(), ..Default::default() }];
        let TileRanges { starts, counts } = &m.ranges;
        // SAFETY: live graphics queue, reserved resource, and heap; ranges verified inside heap bounds.
        unsafe {
            queue.UpdateTileMappings(
                &m.resource,
                1,
                Some(first.as_ptr()),
                Some(size.as_ptr()),
                &m.heap,
                starts.len() as u32,
                None,
                Some(starts.as_ptr()),
                Some(counts.as_ptr()),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
    }
}

/// Queries the placement of a pooled texture at `address`, building the pool layout lazily on first use.
pub(crate) fn texture(
    device: &ID3D12Device10,
    address: usize,
    shape: &Shape,
    format: u32,
    flags: u32,
    plan_fn: impl Fn(&Shape) -> (u32, Vec<u32>, u32),
) -> Option<Where> {
    texture_with_enabled(device, address, shape, format, flags, enabled(), plan_fn)
}

pub(crate) fn texture_with_enabled(
    device: &ID3D12Device10,
    address: usize,
    shape: &Shape,
    format: u32,
    flags: u32,
    on: bool,
    plan_fn: impl Fn(&Shape) -> (u32, Vec<u32>, u32),
) -> Option<Where> {
    if !on || address == 0 {
        return None;
    }
    let range = crate::system::memory::pool_range_of(address)?;
    let placement = crate::system::memory::pool_placement();
    let mut g = state();
    let s = g.as_mut()?;
    if !s.layouts.iter().any(|l| l.range == range && l.placement == placement) {
        let live = crate::system::memory::pool_ranges();
        s.layouts.retain(|l| l.placement == placement && live.contains(&l.range));
        s.refused.retain(|r| r.2 == placement && live.contains(&(r.0, r.1)));
        if s.refused.contains(&(range.0, range.1, placement)) {
            return None;
        }
        match lay_out(device, &s.members, range, placement, &plan_fn) {
            Ok(layout) => s.layouts.push(layout),
            Err(()) => {
                COUNT[NO_HEAP].fetch_add(1, Relaxed);
                s.refused.push((range.0, range.1, placement));
                return None;
            }
        }
    }
    let layout = s.layouts.iter().find(|l| l.range == range && l.placement == placement)?;
    let Some(place) = layout.places.get(&address) else {
        COUNT[LATE].fetch_add(1, Relaxed);
        return None;
    };
    if place.shape != *shape || place.format != format || place.flags != flags {
        COUNT[UNLIKE].fetch_add(1, Relaxed);
        return None;
    }
    let heap = layout.heaps[place.heap].clone();
    COUNT[PLACED_TEXTURES].fetch_add(1, Relaxed);
    Some(match &place.tiles {
        Some(tiles) => Where::Tiled(heap, tiles.clone(), place.pages.clone()),
        None => Where::Placed(heap, place.offset, place.pages.clone()),
    })
}

fn is_amd_vendor(device: &ID3D12Device10) -> bool {
    // SAFETY: plain DXGI adapter LUID lookup.
    unsafe {
        let luid = device.GetAdapterLuid();
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory4>() else { return false };
        let Ok(adapter) = factory.EnumAdapterByLuid::<windows::Win32::Graphics::Dxgi::IDXGIAdapter1>(luid) else { return false };
        adapter.GetDesc1().is_ok_and(|d| d.VendorId == 0x1002)
    }
}

fn tiled_size(device: &ID3D12Device10, desc: &D3D12_RESOURCE_DESC) -> Option<u64> {
    let mut d = *desc;
    if d.Dimension != D3D12_RESOURCE_DIMENSION_BUFFER {
        d.Layout = D3D12_TEXTURE_LAYOUT_64KB_UNDEFINED_SWIZZLE;
    }
    d.Alignment = 0;
    // SAFETY: plain device allocation query.
    let info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0).then_some(info.SizeInBytes)
}

fn castable_info(device: &ID3D12Device10, desc: &D3D12_RESOURCE_DESC, casts: &[u32]) -> Option<(u64, u64)> {
    if casts.is_empty() {
        return None;
    }
    let dev12: ID3D12Device12 = device.cast().ok()?;
    let desc1 = desc1_of(desc);
    let formats: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
    let (count, list) = (formats.len() as u32, formats.as_ptr());
    // SAFETY: one description and its matching format slice.
    let info = unsafe { dev12.GetResourceAllocationInfo3(0, 1, &desc1, Some(&count), Some(&list), None) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0).then_some((info.SizeInBytes, info.Alignment))
}

fn kind(desc: &D3D12_RESOURCE_DESC) -> usize {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        2
    } else if (desc.Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).0 != 0 {
        0
    } else {
        1
    }
}

fn lay_out(
    device: &ID3D12Device10,
    members: &BTreeMap<usize, Member>,
    range: (usize, usize),
    placement: u64,
    plan_fn: &impl Fn(&Shape) -> (u32, Vec<u32>, u32),
) -> Result<Layout, ()> {
    let pages = crate::system::memory::pool_pages(range.0, range.1);
    if pages.is_empty() {
        return Err(());
    }
    let under = |from: usize, to: usize| {
        let first = pages.partition_point(|p| p.0 < (from & !(PAGE - 1)));
        pages[first..].iter().take_while(move |p| p.0 < to).map(|p| p.1)
    };
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: plain feature support query.
    let one_heap = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS>() as u32,
        )
    }
    .is_ok()
        && options.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0;
    let tier = options.TiledResourcesTier.0;
    let tiled = one_heap && tier >= D3D12_TILED_RESOURCES_TIER_2.0 && !is_amd_vendor(device);

    struct One {
        address: usize,
        shape: Shape,
        format: u32,
        flags: u32,
        desc: D3D12_RESOURCE_DESC,
        size: u64,
        alignment: u64,
        heap: usize,
    }

    let mut ones: Vec<One> = Vec::new();
    let mut by_page: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut pages_of: Vec<Vec<u64>> = Vec::new();

    for (&address, m) in members.range(range.0..range.1) {
        let mut its: Vec<u64> = Vec::new();
        for page in under(address, m.end) {
            if !its.contains(&page) {
                its.push(page);
            }
        }
        if its.is_empty() {
            continue;
        }
        let (format, casts, flags) = plan_fn(&m.shape);
        let desc = plain_desc(&m.shape, format, flags);
        // SAFETY: plain allocation info query on live device.
        let info = unsafe { device.GetResourceAllocationInfo(0, &[desc]) };
        if info.SizeInBytes == u64::MAX || info.Alignment == 0 {
            continue;
        }
        let castable = castable_info(device, &desc, &casts);
        let in_tiles = tiled.then(|| tiled_size(device, &desc)).flatten();
        let size = info.SizeInBytes.max(castable.map_or(0, |c| c.0)).max(in_tiles.unwrap_or(0));
        let alignment = info.Alignment.max(castable.map_or(0, |c| c.1)).max(PAGE as u64);
        for &page in &its {
            by_page.entry(page).or_default().push(ones.len());
        }
        pages_of.push(its);
        ones.push(One {
            address,
            shape: m.shape,
            format,
            flags,
            desc,
            size,
            alignment,
            heap: if one_heap { 0 } else { kind(&desc) },
        });
    }

    if ones.is_empty() {
        return Err(());
    }

    let mut shares: Vec<Vec<bool>> = vec![vec![false; ones.len()]; ones.len()];
    for there in by_page.values() {
        for &i in there {
            for &j in there {
                shares[i][j] = i != j;
            }
        }
    }

    // Isolate partially overlapping cross-format HDR float RW pairs (PR #443 / VODKA #729).
    let mut isolated = 0usize;
    for i in 0..ones.len() {
        for j in (i + 1)..ones.len() {
            if !shares[i][j] {
                continue;
            }
            let common_bytes = || {
                let common_pages = pages_of[i].iter().filter(|p| pages_of[j].contains(p)).count() as u64;
                common_pages * PAGE as u64
            };
            let bytes_i = pages_of[i].len() as u64 * PAGE as u64;
            let bytes_j = pages_of[j].len() as u64 * PAGE as u64;
            let conflict = if tiled {
                incompatible_tiled_2d_pair((&ones[i].desc, bytes_i), (&ones[j].desc, bytes_j), common_bytes)
            } else {
                is_shoreline_float_pair(&ones[i].desc, &ones[j].desc)
                    && incompatible_float_alias((&ones[i].desc, bytes_i), (&ones[j].desc, bytes_j), common_bytes())
            };
            if !conflict {
                continue;
            }
            shares[i][j] = false;
            shares[j][i] = false;
            if tiled {
                let smaller = if ones[i].size <= ones[j].size { i } else { j };
                if !pages_of[smaller].is_empty() {
                    pages_of[smaller].clear();
                    isolated += 1;
                }
            }
        }
    }
    if isolated != 0 {
        tracing::info!(isolated, "alias pool: separated partially overlapping HDR textures in tiled heap");
    }

    let heaps_n = if one_heap { 1 } else { 3 };
    let mut tile_maps: Vec<Option<Arc<[u32]>>> = vec![None; ones.len()];
    let (offsets, placed) = if tiled {
        let whole: Vec<bool> = ones
            .iter()
            .map(|o| {
                (o.desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL).0 != 0
                    || o.desc.SampleDesc.Count > 1
                    || o.desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D
                    || o.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
                    || (o.desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D && tier < D3D12_TILED_RESOURCES_TIER_3.0)
            })
            .collect();
        let sizes: Vec<(u64, u64)> = ones.iter().map(|o| (o.size, o.alignment)).collect();
        let (offsets, maps, top) = tile_layout(&sizes, &whole, &pages_of, &shares);
        let mut placed: Vec<(u64, u64, usize)> =
            (0..ones.len()).filter(|&i| whole[i]).map(|i| (offsets[i], offsets[i] + ones[i].size, i)).collect();
        for (i, map) in maps.into_iter().enumerate() {
            tile_maps[i] = map.map(Into::into);
        }
        placed.push((0, top * PAGE as u64, usize::MAX));
        (offsets, vec![placed])
    } else {
        let packed: Vec<Packed> = ones
            .iter()
            .map(|o| Packed { size: o.size, alignment: o.alignment, heap: o.heap, address: o.address })
            .collect();
        pack(&packed, &shares, heaps_n)
    };

    let heap_flags: [D3D12_HEAP_FLAGS; 3] = if one_heap {
        [D3D12_HEAP_FLAG_NONE; 3]
    } else {
        [
            D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES,
            D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
            D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
        ]
    };

    let mut heaps: Vec<ID3D12Heap> = Vec::new();
    let mut heap_tile_bases: Vec<u64> = Vec::with_capacity(placed.len());
    let mut next_tile_base = 0u64;
    let mut held = 0u64;
    for (n, there) in placed.iter().enumerate() {
        let top = there.iter().map(|p| p.1).max().unwrap_or(0).max(PAGE as u64).next_multiple_of(PAGE as u64);
        let alignment = there.iter().map(|p| ones.get(p.2).map_or(PAGE as u64, |o| o.alignment)).max().unwrap_or(PAGE as u64);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: top.next_multiple_of(alignment),
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: alignment,
            Flags: heap_flags[n],
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain heap creation on live device.
        let made = unsafe { device.CreateHeap(&desc, &mut heap) };
        let Some(heap) = made.as_ref().ok().and(heap) else {
            tracing::warn!(error = ?made.err(), bytes = desc.SizeInBytes, "alias pool: CreateHeap failed; falling back to committed");
            return Err(());
        };
        heap_tile_bases.push(next_tile_base);
        next_tile_base += desc.SizeInBytes.div_ceil(PAGE as u64);
        held += desc.SizeInBytes;
        heaps.push(heap);
    }

    let own: u64 = ones.iter().map(|o| o.size).sum();
    let guest_bytes = (by_page.len() * PAGE) as u64;
    COUNT[LAID_OUT].fetch_add(1, Relaxed);
    LAST[0].store(ones.len() as u64, Relaxed);
    LAST[1].store(own, Relaxed);
    LAST[2].store(held, Relaxed);
    LAST[3].store(guest_bytes, Relaxed);
    tracing::info!(
        "PC renderer: alias pool {:#x}+{:#x}: {} members ({} MiB individual) packed into {} MiB in {} {} heap(s) (guest pages: {} MiB)",
        range.0,
        range.1 - range.0,
        ones.len(),
        own >> 20,
        held >> 20,
        heaps.len(),
        if tiled { "tiled" } else { "placed" },
        guest_bytes >> 20,
    );

    let places = ones
        .into_iter()
        .zip(tile_maps)
        .enumerate()
        .map(|(i, (o, tiles))| {
            // Track exact physical 64 KiB heap tile indices (not guest pages) so intra-list
            // and cross-list alias barriers fire whenever two textures share actual GPU tiles,
            // including `isolated` HDR textures packed onto shared tiles by `tile_layout()`.
            let pages = physical_pages_for(heap_tile_bases[o.heap], offsets[i], o.size, tiles.as_deref());
            (
                o.address,
                Place {
                    heap: o.heap,
                    offset: offsets[i],
                    shape: o.shape,
                    format: o.format,
                    flags: o.flags,
                    tiles,
                    pages,
                },
            )
        })
        .collect();
    Ok(Layout { range, placement, heaps, places })
}

/// Computes sorted, deduplicated physical 64 KiB heap tile indices occupied by a pool member.
fn physical_pages_for(heap_tile_base: u64, offset: u64, size: u64, tiles: Option<&[u32]>) -> Arc<[u64]> {
    if let Some(map) = tiles {
        let mut p: Vec<u64> = map.iter().map(|&t| heap_tile_base + u64::from(t)).collect();
        p.sort_unstable();
        p.dedup();
        p.into()
    } else {
        let first = offset / PAGE as u64;
        let count = size.div_ceil(PAGE as u64).max(1);
        (first..(first + count)).map(|t| heap_tile_base + t).collect()
    }
}

fn tile_layout(
    sizes: &[(u64, u64)],
    whole: &[bool],
    pages_of: &[Vec<u64>],
    shares: &[Vec<bool>],
) -> (Vec<u64>, Vec<Option<Vec<u32>>>, u64) {
    let tile = PAGE as u64;
    let n = sizes.len();
    let tiles_of = |i: usize| sizes[i].0.div_ceil(tile) as usize;
    let mut over: HashMap<u64, Vec<usize>> = HashMap::new();
    for i in (0..n).filter(|&i| !whole[i]) {
        for &page in pages_of[i].iter().take(tiles_of(i)) {
            over.entry(page).or_default().push(i);
        }
    }
    let mut index: HashMap<u64, u32> = HashMap::new();
    let mut on: Vec<Vec<usize>> = Vec::new();
    let fits = |there: &[usize], i: usize| there.iter().all(|&j| j == i || shares[i][j]);
    let mut offsets = vec![0u64; n];
    let mut wholes: Vec<usize> = (0..n).filter(|&i| whole[i]).collect();
    wholes.sort_by_key(|&i| (std::cmp::Reverse(sizes[i].0), i));
    let empty = Vec::new();
    for i in wholes {
        let (count, step) = (tiles_of(i), (sizes[i].1 / tile).max(1) as usize);
        let pages = &pages_of[i];
        let takes = |at: usize| {
            (0..count).all(|k| {
                let there = on.get(at + k).unwrap_or(&empty);
                let fresh = pages.get(k).filter(|p| !index.contains_key(*p));
                fits(there, i)
                    && fresh.is_none_or(|p| {
                        over.get(p).unwrap_or(&empty).iter().all(|&m| !there.contains(&m) && fits(there, m))
                    })
            })
        };
        let mut at = 0;
        while !takes(at) {
            at += step;
        }
        if on.len() < at + count {
            on.resize(at + count, Vec::new());
        }
        for k in 0..count {
            on[at + k].push(i);
            if let Some(&page) = pages.get(k)
                && !index.contains_key(&page)
            {
                index.insert(page, (at + k) as u32);
                on[at + k].extend(over.get(&page).unwrap_or(&empty));
            }
        }
        offsets[i] = at as u64 * tile;
    }
    let mut rest: Vec<u64> = over.keys().filter(|p| !index.contains_key(*p)).copied().collect();
    rest.sort_unstable();
    let whole_tiles = on.len();
    for page in rest {
        let members = &over[&page];
        let at = (0..whole_tiles)
            .find(|&t| members.iter().all(|&m| !on[t].contains(&m) && fits(&on[t], m)))
            .unwrap_or_else(|| {
                on.push(Vec::new());
                on.len() - 1
            });
        index.insert(page, at as u32);
        on[at].extend(members);
    }
    let mut maps: Vec<Option<Vec<u32>>> = vec![None; n];
    for i in (0..n).filter(|&i| !whole[i]) {
        maps[i] = Some(pages_of[i].iter().take(tiles_of(i)).map(|p| index[p]).collect());
    }
    let takes = |on: &[Vec<usize>], t: usize, i: usize| on.get(t).is_none_or(|there| fits(there, i));
    for i in 0..n {
        let Some(map) = maps[i].as_mut() else { continue };
        let mut t = 0;
        while map.len() < tiles_of(i) {
            if t == on.len() {
                on.push(Vec::new());
            }
            if !on[t].contains(&i) && takes(&on, t, i) {
                on[t].push(i);
                map.push(t as u32);
            }
            t += 1;
        }
    }
    (offsets, maps, on.len() as u64)
}

struct Packed {
    size: u64,
    alignment: u64,
    heap: usize,
    address: usize,
}

fn pack(ones: &[Packed], shares: &[Vec<bool>], heaps_n: usize) -> (Vec<u64>, Vec<Vec<(u64, u64, usize)>>) {
    let mut order: Vec<usize> = (0..ones.len()).filter(|&i| ones[i].size > 0).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(ones[i].size), ones[i].address));
    let mut placed: Vec<Vec<(u64, u64, usize)>> = vec![Vec::new(); heaps_n];
    let mut ends: Vec<Vec<u64>> = vec![vec![0]; heaps_n];
    let mut offsets = vec![0u64; ones.len()];
    for &i in &order {
        let one = &ones[i];
        let there = &mut placed[one.heap];
        let at = ends[one.heap]
            .iter()
            .map(|&end| end.next_multiple_of(one.alignment))
            .find(|&at| there.iter().all(|&(from, to, j)| to <= at || from >= at + one.size || shares[i][j]))
            .unwrap_or(0);
        offsets[i] = at;
        there.push((at, at + one.size, i));
        let end = at + one.size;
        let ends = &mut ends[one.heap];
        if let Err(spot) = ends.binary_search(&end) {
            ends.insert(spot, end);
        }
    }
    (offsets, placed)
}

fn is_shoreline_float_pair(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    let (storage, target) = match (a.Format, b.Format) {
        (DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_FORMAT_R11G11B10_FLOAT) => (a, b),
        (DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT) => (b, a),
        _ => return false,
    };
    storage.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && target.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && storage.Flags == D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        && target.Flags == (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
}

fn incompatible_float_alias(
    (a, bytes_a): (&D3D12_RESOURCE_DESC, u64),
    (b, bytes_b): (&D3D12_RESOURCE_DESC, u64),
    common: u64,
) -> bool {
    if common >= bytes_a && common >= bytes_b {
        return false;
    }
    is_shoreline_float_pair(a, b)
}

fn incompatible_tiled_2d_pair(
    (a, bytes_a): (&D3D12_RESOURCE_DESC, u64),
    (b, bytes_b): (&D3D12_RESOURCE_DESC, u64),
    common: impl FnOnce() -> u64,
) -> bool {
    if a.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || b.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
        return false;
    }
    if a.Format == b.Format {
        return false;
    }
    let rw = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    let is_hdr_float_rw = |d: &D3D12_RESOURCE_DESC| {
        (d.Flags & rw).0 != 0
            && matches!(
                d.Format,
                DXGI_FORMAT_R11G11B10_FLOAT
                    | DXGI_FORMAT_R16G16B16A16_FLOAT
                    | DXGI_FORMAT_R32G32B32A32_FLOAT
            )
    };
    is_hdr_float_rw(a) && is_hdr_float_rw(b) && (bytes_a != bytes_b || common() < bytes_a)
}

/// Clears `range` (or whole texture if `None`) of a non-typeless single-sample render target
/// (already in `D3D12_BARRIER_LAYOUT_RENDER_TARGET`) to `[0, 0, 0, 0]`.
pub(crate) fn clear_rt_on_list(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList7,
    resource: &ID3D12Resource,
    format: u32,
    range: Option<Range>,
) {
    thread_local! {
        static HEAP: RefCell<Option<(usize, ID3D12DescriptorHeap, D3D12_CPU_DESCRIPTOR_HANDLE)>> = const { RefCell::new(None) };
    }
    // SAFETY: plain GetDesc on live texture.
    let desc = unsafe { resource.GetDesc() };
    let (mips, slices) = (u32::from(desc.MipLevels).max(1), u32::from(desc.DepthOrArraySize).max(1));
    let (m0, mc, s0, sc) = match range {
        Some(r) => (r.mips[0], r.mips[1], r.slices[0], r.slices[1]),
        None => (0, mips, 0, slices),
    };
    let dev_key = device.as_raw() as usize;
    HEAP.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.as_ref().is_none_or(|(k, _, _)| *k != dev_key) {
            let hd = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            };
            // SAFETY: plain RTV descriptor heap creation.
            let Ok(heap) = (unsafe { device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&hd) }) else { return };
            // SAFETY: non-shader-visible RTV heap start handle.
            let handle = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
            *slot = Some((dev_key, heap, handle));
        }
        let Some((_, _, handle)) = slot.as_ref() else { return };
        let handle = *handle;
        let fmt = DXGI_FORMAT(format as i32);
        for m in m0..m0.saturating_add(mc).min(mips) {
            let rtv = match desc.Dimension {
                D3D12_RESOURCE_DIMENSION_TEXTURE1D if slices > 1 => D3D12_RENDER_TARGET_VIEW_DESC {
                    Format: fmt,
                    ViewDimension: D3D12_RTV_DIMENSION_TEXTURE1DARRAY,
                    Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                        Texture1DArray: D3D12_TEX1D_ARRAY_RTV { MipSlice: m, FirstArraySlice: s0, ArraySize: sc.min(slices - s0) },
                    },
                },
                D3D12_RESOURCE_DIMENSION_TEXTURE1D => D3D12_RENDER_TARGET_VIEW_DESC {
                    Format: fmt,
                    ViewDimension: D3D12_RTV_DIMENSION_TEXTURE1D,
                    Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 { Texture1D: D3D12_TEX1D_RTV { MipSlice: m } },
                },
                D3D12_RESOURCE_DIMENSION_TEXTURE3D => {
                    let depth_at_mip = (slices >> m).max(1);
                    D3D12_RENDER_TARGET_VIEW_DESC {
                        Format: fmt,
                        ViewDimension: D3D12_RTV_DIMENSION_TEXTURE3D,
                        Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                            Texture3D: D3D12_TEX3D_RTV { MipSlice: m, FirstWSlice: 0, WSize: depth_at_mip },
                        },
                    }
                }
                _ if slices > 1 => D3D12_RENDER_TARGET_VIEW_DESC {
                    Format: fmt,
                    ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2DARRAY,
                    Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                        Texture2DArray: D3D12_TEX2D_ARRAY_RTV {
                            MipSlice: m,
                            FirstArraySlice: s0,
                            ArraySize: sc.min(slices - s0),
                            PlaneSlice: 0,
                        },
                    },
                },
                _ => D3D12_RENDER_TARGET_VIEW_DESC {
                    Format: fmt,
                    ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_RTV { MipSlice: m, PlaneSlice: 0 } },
                },
            };
            // SAFETY: live device, live RT in RENDER_TARGET layout, thread-local CPU descriptor handle.
            unsafe {
                device.CreateRenderTargetView(resource, Some(&rtv), handle);
                list.ClearRenderTargetView(handle, &[0.0, 0.0, 0.0, 0.0], None);
            }
        }
        if COUNT[CLEARED].fetch_add(1, Relaxed) == 0 {
            tracing::info!("PC renderer: alias pool clearing discarded pooled render targets to zero (LARP_CLEAR_POOLED_RT=0 disables)");
        }
    });
}

/// Summary suffix for `Textures::line()`.
pub(crate) fn summary() -> Option<String> {
    let laid = COUNT[LAID_OUT].load(Relaxed);
    if laid == 0 {
        return None;
    }
    Some(format!(
        "alias pool: {} members ({} MiB individual -> {} MiB heap, {} MiB guest pages; {} placed, {} late, {} unlike, {} refused, {} cleared)",
        LAST[0].load(Relaxed),
        LAST[1].load(Relaxed) >> 20,
        LAST[2].load(Relaxed) >> 20,
        LAST[3].load(Relaxed) >> 20,
        COUNT[PLACED_TEXTURES].load(Relaxed),
        COUNT[LATE].load(Relaxed),
        COUNT[UNLIKE].load(Relaxed),
        COUNT[REFUSED].load(Relaxed),
        COUNT[CLEARED].load(Relaxed),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;
    use crate::render::textures::UNORDERED;

    #[test]
    fn tile_ranges_coalesce_contiguous_runs() {
        let r = ranges(&[4, 5, 6, 0, 1, 9]);
        assert_eq!(r.starts.as_slice(), &[4, 0, 9]);
        assert_eq!(r.counts.as_slice(), &[3, 2, 1]);
    }

    #[test]
    fn tile_layout_never_shares_non_overlapping_members() {
        const T: u64 = PAGE as u64;
        let sizes = [(2 * T, T), (3 * T, T), (T, T)];
        let whole = [true, false, false];
        let pages_of = vec![vec![1, 2], vec![1], vec![3]];
        let mut shares = vec![vec![false; 3]; 3];
        shares[0][1] = true;
        shares[1][0] = true;
        let (offsets, maps, top) = tile_layout(&sizes, &whole, &pages_of, &shares);
        assert_eq!(offsets[0], 0);
        assert!(maps[0].is_none());
        assert_eq!(top, 4);
        let mut on = vec![Vec::new(); top as usize];
        for t in 0..2 {
            on[t].push(0);
        }
        for (i, m) in maps.iter().enumerate() {
            for &t in m.iter().flatten() {
                on[t as usize].push(i);
            }
        }
        assert!(on.iter().all(|there| there.iter().all(|&i| there.iter().all(|&j| i == j || shares[i][j]))));
    }

    #[test]
    fn discard_flag_respects_d3d12_rt_ds_spec() {
        assert_eq!(discard_flag_for(TARGET), D3D12_TEXTURE_BARRIER_FLAG_DISCARD);
        assert_eq!(discard_flag_for(DEPTH), D3D12_TEXTURE_BARRIER_FLAG_DISCARD);
        assert_eq!(discard_flag_for(TARGET | UNORDERED), D3D12_TEXTURE_BARRIER_FLAG_DISCARD);
        assert_eq!(discard_flag_for(UNORDERED), D3D12_TEXTURE_BARRIER_FLAG_NONE);
        assert_eq!(discard_flag_for(0), D3D12_TEXTURE_BARRIER_FLAG_NONE);
    }

    #[test]
    fn alias_pool_defaults_off_and_respects_explicit_opt_in() {
        assert!(!resolve_enabled(None, false, true), "default must be OFF");
        assert!(resolve_enabled(Some(true), false, true), "explicit opt-in must enable when async compute is off");
        assert!(!resolve_enabled(Some(false), false, true), "explicit opt-out stays off");
        assert!(!resolve_enabled(Some(true), true, true), "beside active forces off");
        assert!(!resolve_enabled(Some(true), false, false), "async compute active forces off");
    }

    /// Real RTX 4050 D3D12 Debug Layer test: creates aliased tiled RTs + placed Depth in one heap,
    /// runs `UpdateTileMappings`, writes A, hands off via `UNDEFINED+DISCARD` + `clear_rt_on_list` to B,
    /// and verifies 0 D3D12 debug errors.
    #[test]
    fn aliased_tiled_and_placed_resources_pass_d3d12_debug_layer() {
        let Some(gpu) = Gpu::get() else { return };
        let dev10: ID3D12Device10 = gpu.device.cast().expect("ID3D12Device10");

        let base = 0x5_0000_0000usize;
        let span = 4 << 20;
        // Texture A (256x256 RGBA8 RT+UAV) at base+0, Texture B (256x256 RGBA8 RT+UAV) at base+512KiB,
        // Texture D (256x256 D32S8 Depth) at base+1MiB; all share guest physical pages 1..=8.
        let mut mappings = Vec::new();
        for p in 0..8usize {
            let phys = (p + 1) as u64;
            mappings.push((base + p * PAGE, phys));
            mappings.push((base + (512 << 10) + p * PAGE, phys));
            mappings.push((base + (1 << 20) + p * PAGE, phys));
        }
        crate::system::memory::test_set_pool((base, base + span), &mappings);

        let mk_words = |fmt: u32, flags: u32| -> [u32; 14] {
            [3, 0, 0, 0, 256, 0, 256, 1 | (1 << 16), fmt, 1, 0, 0, flags, 0]
        };
        let wa = mk_words(28, TARGET | UNORDERED);
        let wb = mk_words(28, TARGET | UNORDERED);
        let wd = mk_words(19, DEPTH);

        member(0xA0001, base, base + (512 << 10), &wa);
        member(0xA0002, base + (512 << 10), base + (1 << 20), &wb);
        member(0xA0003, base + (1 << 20), base + (2 << 20), &wd);

        let plan = |s: &Shape| -> (u32, Vec<u32>, u32) {
            if s.flags & DEPTH != 0 {
                (19, Vec::new(), DEPTH)
            } else {
                (s.format, Vec::new(), s.flags)
            }
        };

        let pa = texture_with_enabled(&dev10, base, &Shape::of(&wa), 28, TARGET | UNORDERED, true, plan).expect("place A");
        let pb = texture_with_enabled(&dev10, base + (512 << 10), &Shape::of(&wb), 28, TARGET | UNORDERED, true, plan).expect("place B");
        let pd = texture_with_enabled(&dev10, base + (1 << 20), &Shape::of(&wd), 19, DEPTH, true, plan).expect("place D");

        let make_res = |place: Where, shape: &Shape, fmt: u32, flags: u32| -> ID3D12Resource {
            let d = desc1_of(&plain_desc(shape, fmt, flags));
            let mut r: Option<ID3D12Resource> = None;
            match place {
                Where::Placed(heap, offset, _) => {
                    unsafe {
                        dev10
                            .CreatePlacedResource2(&heap, offset, &d, D3D12_BARRIER_LAYOUT_COMMON, None, None, &mut r)
                            .expect("CreatePlacedResource2");
                    }
                    let res = r.unwrap();
                    assert!(hold(&res, &heap));
                    res
                }
                Where::Tiled(heap, tiles, _) => {
                    let rd = reserved_desc(&d);
                    unsafe {
                        dev10
                            .CreateReservedResource2(&rd, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut r)
                            .expect("CreateReservedResource2");
                    }
                    let res = r.unwrap();
                    assert!(map(&dev10, &res, &heap, &tiles));
                    res
                }
            }
        };

        let ra = make_res(pa, &Shape::of(&wa), 28, TARGET | UNORDERED);
        let rb = make_res(pb, &Shape::of(&wb), 28, TARGET | UNORDERED);
        let rd = make_res(pd, &Shape::of(&wd), 19, DEPTH);

        // Flush tile mappings on the GPU queue before running commands.
        send(&gpu.queue);

        let all_sub = D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() };
        let tex_bar = |res: &ID3D12Resource, sb, sa, ab, aa, lb, la, fl| D3D12_TEXTURE_BARRIER {
            SyncBefore: sb,
            SyncAfter: sa,
            AccessBefore: ab,
            AccessAfter: aa,
            LayoutBefore: lb,
            LayoutAfter: la,
            pResource: unsafe { std::mem::transmute::<usize, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(res.as_raw() as usize) },
            Subresources: all_sub,
            Flags: fl,
        };

        gpu.run(|list| unsafe {
            // 1. Acquire A via UNDEFINED -> RENDER_TARGET (DISCARD), clear it, flush to COMMON.
            let b1 = [tex_bar(
                &ra,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_SYNC_RENDER_TARGET,
                D3D12_BARRIER_ACCESS_NO_ACCESS,
                D3D12_BARRIER_ACCESS_RENDER_TARGET,
                D3D12_BARRIER_LAYOUT_UNDEFINED,
                D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                D3D12_TEXTURE_BARRIER_FLAG_DISCARD,
            )];
            list.Barrier(&[D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b1.as_ptr() },
            }]);
            clear_rt_on_list(&gpu.device, list, &ra, 28, None);
            let b2 = [tex_bar(
                &ra,
                D3D12_BARRIER_SYNC_RENDER_TARGET,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_ACCESS_RENDER_TARGET,
                D3D12_BARRIER_ACCESS_COMMON,
                D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                D3D12_BARRIER_LAYOUT_COMMON,
                D3D12_TEXTURE_BARRIER_FLAG_NONE,
            )];
            list.Barrier(&[D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b2.as_ptr() },
            }]);

            // 2. Alias handoff A -> B: UNDEFINED -> RENDER_TARGET (DISCARD) -> clear zero -> COMMON.
            let b3 = [tex_bar(
                &rb,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_SYNC_RENDER_TARGET,
                D3D12_BARRIER_ACCESS_NO_ACCESS,
                D3D12_BARRIER_ACCESS_RENDER_TARGET,
                D3D12_BARRIER_LAYOUT_UNDEFINED,
                D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                D3D12_TEXTURE_BARRIER_FLAG_DISCARD,
            )];
            list.Barrier(&[D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b3.as_ptr() },
            }]);
            clear_rt_on_list(&gpu.device, list, &rb, 28, None);
            let b4 = [tex_bar(
                &rb,
                D3D12_BARRIER_SYNC_RENDER_TARGET,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_ACCESS_RENDER_TARGET,
                D3D12_BARRIER_ACCESS_COMMON,
                D3D12_BARRIER_LAYOUT_RENDER_TARGET,
                D3D12_BARRIER_LAYOUT_COMMON,
                D3D12_TEXTURE_BARRIER_FLAG_NONE,
            )];
            list.Barrier(&[D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b4.as_ptr() },
            }]);

            // 3. Alias handoff B -> D (placed Depth+Stencil): UNDEFINED -> COMMON (DISCARD).
            let b5 = [tex_bar(
                &rd,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_SYNC_ALL,
                D3D12_BARRIER_ACCESS_NO_ACCESS,
                D3D12_BARRIER_ACCESS_COMMON,
                D3D12_BARRIER_LAYOUT_UNDEFINED,
                D3D12_BARRIER_LAYOUT_COMMON,
                D3D12_TEXTURE_BARRIER_FLAG_DISCARD,
            )];
            list.Barrier(&[D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b5.as_ptr() },
            }]);
        });

        let said = gpu.complaints();
        assert!(said.is_empty(), "D3D12 debug complaints: {}", said.join(" | "));
        gone(0xA0001, base);
        gone(0xA0002, base + (512 << 10));
        gone(0xA0003, base + (1 << 20));
    }

    #[test]
    fn physical_pages_track_shared_tiles_for_isolated_hdr_textures() {
        // Texture 0 (big) and Texture 1 (isolated smaller, pages_of[1] cleared) cannot share with each other,
        // while Texture 2 shares with Texture 1 (`shares[1][2] = true`). `tile_layout()` packs Texture 1 onto
        // Texture 2's physical tiles; `physical_pages_for()` MUST report the intersecting physical tile indices.
        let sizes = [(256 << 10, PAGE as u64), (128 << 10, PAGE as u64), (256 << 10, PAGE as u64)];
        let whole = [false, false, false];
        let pages_of = [vec![10, 11, 12, 13], Vec::new(), vec![20, 21, 22, 23]];
        let shares = [
            vec![false, false, false],
            vec![false, false, true],
            vec![false, true, false],
        ];
        let (offsets, maps, _top) = tile_layout(&sizes, &whole, &pages_of, &shares);
        let p0 = physical_pages_for(0, offsets[0], sizes[0].0, maps[0].as_deref());
        let p1 = physical_pages_for(0, offsets[1], sizes[1].0, maps[1].as_deref());
        let p2 = physical_pages_for(0, offsets[2], sizes[2].0, maps[2].as_deref());
        assert_eq!(p1.len(), 2, "isolated texture must track all its physical tiles");
        assert!(p1.iter().all(|t| !p0.contains(t)), "isolated texture must not overlap conflicting big texture");
        assert!(p1.iter().any(|t| p2.contains(t)), "isolated texture packed on Texture 2 tiles must report overlap for alias barriers");
        // Placed resource path (tiles=None) encodes offset..offset+size in 64 KiB tiles + heap base.
        let placed = physical_pages_for(100, 3 * PAGE as u64, 130 << 10, None);
        assert_eq!(&*placed, &[103, 104, 105]);
    }
}
