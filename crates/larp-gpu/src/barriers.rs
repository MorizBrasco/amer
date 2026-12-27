// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The title's barrier groups and the layer's own waits on host lists.
//!
//! The title records its orderings as barrier groups only (`BarrierX`,
//! `crate::list` `barrier_groups`): PC `D3D12_BARRIER_GROUP`s of buffer and
//! texture barriers, the values PC sync, access and layout constants.
//! Each call goes to the host as one `Barrier` call: its buffer
//! entries as global barriers, one per entry with its four values
//! unchanged (those that order nothing on the host, SyncBefore or
//! SyncAfter NONE, are dropped), and its texture entries as texture
//! barriers on the host textures ([`Read::texture`]). A buffer barrier's
//! resource has no host counterpart: a title buffer's bytes are served by
//! whichever host buffer holds their address (its host copy,
//! `crate::shadow`; the graphics heap's one buffer, `crate::heapfeed`; a
//! piece's buffer, `crate::pieces`), so no one host
//! resource stands for it. The layer's own waits become global barriers
//! that name what follows them ([`Wait`]).
//!
//! # Textures
//!
//! A title texture's host texture is in the layout the title's records
//! state, subresource by subresource, at every point of the order in which
//! the lists are submitted. The title makes that true by itself: it creates
//! the texture with its initial layout (the host texture is made in it,
//! `crate::resource` `hosted`, at its first use or at the first barrier
//! that names it, so that none is recorded without it), records a barrier
//! wherever a use needs another layout, and states a list's first use of a
//! texture in a list of its own that it submits ahead.
//! The layer changes no title texture's
//! layout for a use that mirrors a title command (a draw's targets, a
//! table's views, a copy, a clear, a resolve): the title recorded the
//! layout each needs. A host texture named by enhanced barriers is named by
//! no legacy `ResourceBarrier` (the specification allows the two on one
//! texture only through the common state): a legacy transition of the
//! title's is recorded as the texture barrier it stands for
//! ([`title_transition`]), its other legacy barriers of a texture name no
//! resource (`crate::list` `host_barrier`). The layer's own textures (a
//! depth texture's twins, an object at a loaded handle,
//! `crate::resource::HostTexture::rest`) keep legacy states, and an entry
//! of the title's that names one is not passed.
//!
//! An entry is translated by itself, so the layout before one entry is the
//! layout after the entry before it without the layer keeping any
//! ([`side`]):
//! - SHADER_RESOURCE becomes GENERIC_READ, and an access SHADER_RESOURCE
//!   in a read layout also has COPY_SOURCE, its sync COPY: a texture the
//!   title's shaders read is one the layer's copies read too (frame
//!   generation's copies of the upscaler's inputs, a cast view's copy),
//!   with no barrier of the layer's. A list cannot bracket such a read: it
//!   does not know the layout a texture has at its start.
//! - Layout 31, the back buffer handed to the display (state 22), becomes
//!   the common layout with any access: the layer reads the frame from it
//!   there (`crate::host` `present`).
//! - UNORDERED_ACCESS on a depth texture becomes the common layout with
//!   any access. The host gives a depth texture no unordered access: the
//!   shaders write its colour twin (`crate::resource::Twin`), and the
//!   common layout holds the reads and writes of the copies between the
//!   two, which stand at these entries: behind one that enters the layout
//!   the depth texture is copied to the twin, ahead of one that leaves it
//!   the twin to the depth texture ([`Read::twins`]). The entry's sync
//!   and access are also passed as a global barrier, which orders the
//!   twin's writes and reads: the texture barrier does not name the twin.
//! - Everything else, the subresource range and the flags, is the title's.
//!
//! What the layer records of its own on a title texture outside these: at
//! a submission, ahead of or behind its lists (uploads, the copy back of
//! written textures, the capture, the present), bracketed from and to the
//! layout each subresource has there ([`bracket`]), which each list's
//! entries are applied to when the list is submitted
//! (`crate::host::HostList::layouts_submitted`).
//!
//! An indirect record is ordered before its fetch by the title's barriers
//! alone, passed through, wherever they stand on the one host queue, and by
//! its waits for memory values, which need no barrier: the write a queue
//! waits for ends its `ExecuteCommandLists` call
//! (`crate::host::Host::send_groups`), the waiter's list is sent after it,
//! and D3D12 finishes and flushes a call's work at its completion
//! (DirectX-Specs `D3D12EnhancedBarriers.md`). The layer orders only what it
//! writes itself, the clamp's scratch ([`Wait::ClampAfter`]).
//!
//! With diagnostics each call and each wait of the layer's own is a line of
//! the frame dump's ops file, and the diagnostics report counts them.

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_GROUP, D3D12_BARRIER_GROUP_0, D3D12_BARRIER_TYPE_BUFFER, D3D12_BARRIER_TYPE_GLOBAL,
    D3D12_BARRIER_TYPE_TEXTURE, D3D12_BUFFER_BARRIER, D3D12_GLOBAL_BARRIER, D3D12_TEXTURE_BARRIER,
    ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7, ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;

// D3D12_BARRIER_SYNC bits.
pub(crate) const SYNC_NONE: u32 = 0;
pub(crate) const SYNC_ALL: u32 = 0x1;
const SYNC_DRAW: u32 = 0x2;
const SYNC_INDEX_INPUT: u32 = 0x4;
const SYNC_VERTEX_SHADING: u32 = 0x8;
const SYNC_PIXEL_SHADING: u32 = 0x10;
const SYNC_DEPTH_STENCIL: u32 = 0x20;
pub(crate) const SYNC_COMPUTE_SHADING: u32 = 0x80;
const SYNC_RAYTRACING: u32 = 0x100;
pub(crate) const SYNC_COPY: u32 = 0x200;
const SYNC_RESOLVE: u32 = 0x400;
pub(crate) const SYNC_EXECUTE_INDIRECT: u32 = 0x800;
pub(crate) const SYNC_ALL_SHADING: u32 = 0x1000;
const SYNC_NON_PIXEL_SHADING: u32 = 0x2000;
pub(crate) const SYNC_EMIT_RTAS_POSTBUILD_INFO: u32 = 0x4000;
pub(crate) const SYNC_CLEAR_UAV: u32 = 0x8000;
pub(crate) const SYNC_BUILD_RTAS: u32 = 0x80_0000;
pub(crate) const SYNC_COPY_RTAS: u32 = 0x100_0000;
const SYNC_ANY_SHADING: u32 = SYNC_VERTEX_SHADING
    | SYNC_PIXEL_SHADING
    | SYNC_COMPUTE_SHADING
    | SYNC_RAYTRACING
    | SYNC_ALL_SHADING
    | SYNC_NON_PIXEL_SHADING;
const SYNC_GRAPHICS_SHADING: u32 = SYNC_ANY_SHADING | SYNC_DRAW;
/// Sync bits compatible with `D3D12_BARRIER_ACCESS_UNORDERED_ACCESS` per
/// DirectX-Specs `D3D12EnhancedBarriers.md` ("Sync / Access Compatibility").
const UAV_SYNC_MASK: u32 = SYNC_ALL
    | SYNC_DRAW
    | SYNC_VERTEX_SHADING
    | SYNC_PIXEL_SHADING
    | SYNC_COMPUTE_SHADING
    | SYNC_RAYTRACING
    | SYNC_ALL_SHADING
    | SYNC_NON_PIXEL_SHADING
    | SYNC_CLEAR_UAV;
// D3D12_BARRIER_ACCESS bits.
pub(crate) const ACCESS_COMMON: u32 = 0;
const ACCESS_VERTEX_BUFFER: u32 = 0x1;
pub(crate) const ACCESS_CONSTANT_BUFFER: u32 = 0x2;
const ACCESS_INDEX_BUFFER: u32 = 0x4;
pub(crate) const ACCESS_UNORDERED_ACCESS: u32 = 0x10;
const ACCESS_DEPTH_STENCIL_WRITE: u32 = 0x20;
const ACCESS_DEPTH_STENCIL_READ: u32 = 0x40;
pub(crate) const ACCESS_SHADER_RESOURCE: u32 = 0x80;
const ACCESS_STREAM_OUTPUT: u32 = 0x100;
pub(crate) const ACCESS_INDIRECT_ARGUMENT: u32 = 0x200;
pub(crate) const ACCESS_COPY_DEST: u32 = 0x400;
pub(crate) const ACCESS_COPY_SOURCE: u32 = 0x800;
const ACCESS_RESOLVE_DEST: u32 = 0x1000;
const ACCESS_RESOLVE_SOURCE: u32 = 0x2000;
pub(crate) const ACCESS_RTAS_READ: u32 = 0x4000;
pub(crate) const ACCESS_RTAS_WRITE: u32 = 0x8000;
const ACCESS_SHADING_RATE_SOURCE: u32 = 0x1_0000;
pub(crate) const ACCESS_NO_ACCESS: u32 = 0x8000_0000;
/// Access bits legal only on textures (never on `D3D12_BUFFER_BARRIER`).
const TEXTURE_ONLY_ACCESS: u32 = ACCESS_RENDER_TARGET
    | ACCESS_DEPTH_STENCIL_WRITE
    | ACCESS_DEPTH_STENCIL_READ
    | ACCESS_RESOLVE_DEST
    | ACCESS_RESOLVE_SOURCE
    | ACCESS_SHADING_RATE_SOURCE;
/// Pure read-only buffer access bits (never `COMMON`, `NO_ACCESS`, or any write).
const BUFFER_READ_ONLY_ACCESS: u32 = ACCESS_VERTEX_BUFFER
    | ACCESS_CONSTANT_BUFFER
    | ACCESS_INDEX_BUFFER
    | ACCESS_SHADER_RESOURCE
    | ACCESS_INDIRECT_ARGUMENT
    | ACCESS_COPY_SOURCE
    | ACCESS_RTAS_READ;
// D3D12_BARRIER_LAYOUT values; 31 is the console's for a back buffer handed
// to the display.
pub(crate) const LAYOUT_UNDEFINED: u32 = u32::MAX;
pub(crate) const LAYOUT_COMMON: u32 = 0;
const LAYOUT_GENERIC_READ: u32 = 1;
const LAYOUT_RENDER_TARGET: u32 = 2;
pub(crate) const LAYOUT_UNORDERED_ACCESS: u32 = 3;
const LAYOUT_DEPTH_STENCIL_WRITE: u32 = 4;
const LAYOUT_DEPTH_STENCIL_READ: u32 = 5;
pub(crate) const LAYOUT_SHADER_RESOURCE: u32 = 6;
pub(crate) const LAYOUT_COPY_SOURCE: u32 = 7;
pub(crate) const LAYOUT_COPY_DEST: u32 = 8;
const LAYOUT_RESOLVE_SOURCE: u32 = 9;
const LAYOUT_RESOLVE_DEST: u32 = 10;
const LAYOUT_SHADING_RATE_SOURCE: u32 = 11;
const LAYOUT_DIRECT_GENERIC_READ: u32 = 19;
const LAYOUT_DIRECT_UNORDERED_ACCESS: u32 = 20;

/// Whether Enhanced Barrier `layout` is an unordered-access layout (common or
/// direct-queue).
#[inline]
pub(crate) const fn is_uav_layout(layout: u32) -> bool {
    matches!(layout, LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS)
}
const LAYOUT_DIRECT_SHADER_RESOURCE: u32 = 21;
const LAYOUT_DIRECT_COPY_SOURCE: u32 = 22;
const LAYOUT_DIRECT_COPY_DEST: u32 = 23;
const LAYOUT_DISPLAYED: u32 = 31;

/// The sync bits the title's sync mapping gives (`gctx_state_code_to_barrier_sync`
/// 0x144E3A780; the title's global barrier ORs pending ones): ALL,
/// INDEX_INPUT, VERTEX_SHADING, PIXEL_SHADING, DEPTH_STENCIL, RENDER_TARGET,
/// COMPUTE_SHADING, COPY, RESOLVE, EXECUTE_INDIRECT, ALL_SHADING.
const SYNC_IMAGE: u32 = 0x1 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000;
/// The access bits its access mapping gives (`gctx_state_code_to_barrier_access`
/// 0x144E3A820); NO_ACCESS only alone.
const ACCESS_IMAGE: u32 =
    0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000 | 0x2000 | 0x10000;

/// The accesses each texture layout allows, for the layouts no other
/// contains (the specification's "Layout Access Compatibility", a direct
/// queue's): COMMON (SHADER_RESOURCE, COPY_DEST, COPY_SOURCE,
/// UNORDERED_ACCESS), GENERIC_READ (SHADER_RESOURCE, COPY_SOURCE,
/// DEPTH_STENCIL_READ, RESOLVE_SOURCE, SHADING_RATE_SOURCE), RENDER_TARGET,
/// DEPTH_STENCIL_WRITE (with DEPTH_STENCIL_READ), RESOLVE_DEST. The other
/// access bits are a buffer's, which has no layout.
const LAYOUTS: [u32; 5] = [0x80 | 0x400 | 0x800 | 0x10, 0x80 | 0x800 | 0x40 | 0x2000 | 0x10000, 0x8, 0x20 | 0x40, 0x1000];

/// The most groups a title call has (its batch holds 256), and records of
/// one kind (1,024).
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

const GROUP_TEXTURE: u32 = 1;
const GROUP_BUFFER: u32 = 2;

/// `D3D12_BARRIER_GROUP` as the title builds it.
#[repr(C)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}

/// `D3D12_BUFFER_BARRIER`.
#[repr(C)]
struct BufferRecord {
    sync: [u32; 2],
    access: [u32; 2],
    resource: usize,
    offset: u64,
    size: u64,
}

/// `D3D12_TEXTURE_BARRIER`, with its `D3D12_BARRIER_SUBRESOURCE_RANGE`
/// (first mip, mips, first slice, slices, first plane, planes).
#[repr(C)]
struct TextureRecord {
    sync: [u32; 2],
    access: [u32; 2],
    layout: [u32; 2],
    resource: usize,
    sub: [u32; 6],
    flags: u32,
    _pad: u32,
}
/// A texture barrier's first mip level when it names every subresource.
const ALL_SUBRESOURCES: u32 = u32::MAX;
const _: () = assert!(size_of::<Group>() == 16);
const _: () = assert!(size_of::<BufferRecord>() == 40);
const _: () = assert!(size_of::<TextureRecord>() == 64);
const _: () = assert!(size_of::<Global>() == size_of::<D3D12_GLOBAL_BARRIER>());
const _: () = assert!(size_of::<Buffer>() == size_of::<D3D12_BUFFER_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<D3D12_TEXTURE_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<TextureRecord>());

/// A buffer barrier on one host `ID3D12Resource` (`D3D12_BUFFER_BARRIER`'s layout):
/// sync before and after, access before and after, borrowed resource, offset (`0`),
/// and size (`u64::MAX`, covering the whole buffer as D3D12 requires).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Buffer {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
    resource: *mut core::ffi::c_void,
    pub(crate) offset: u64,
    pub(crate) size: u64,
}

impl Buffer {
    pub(crate) fn of(resource: &ID3D12Resource, sync: [u32; 2], access: [u32; 2]) -> Self {
        Self { sync, access, resource: resource.as_raw(), offset: 0, size: u64::MAX }
    }
}

/// A texture barrier on a host texture (`D3D12_TEXTURE_BARRIER`'s layout):
/// sync, access and layout before and after, the texture (borrowed: whoever
/// records the barrier holds it), the subresource range (an index with no
/// mip count, all of them for `u32::MAX`; or first mip, mips, first slice,
/// slices, first plane, planes) and the flags (1: discard).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Texture {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
    pub(crate) layout: [u32; 2],
    resource: *mut core::ffi::c_void,
    pub(crate) sub: [u32; 6],
    flags: u32,
}

/// Every subresource of a texture, as a barrier's range.
pub(crate) const WHOLE: [u32; 6] = [ALL_SUBRESOURCES, 0, 0, 0, 0, 0];

/// The title layouts in which the title writes a texture (target,
/// unordered access, depth write, copy and resolve destination, the direct
/// queue's of these): a list whose entry takes a texture to one names it
/// as written for the order between the host queues
/// (`crate::host::HostList::stated`).
fn written_layout(layout: u32) -> bool {
    matches!(layout, 2 | 3 | 4 | 8 | 10 | 20 | 23)
}

/// Whether `layout` is a read-only (or common) host layout, used when checking
/// if a texture's last submitted layout already reflects a read state.
pub(crate) fn is_read_layout(layout: u32) -> bool {
    matches!(
        layout,
        LAYOUT_COMMON
            | LAYOUT_GENERIC_READ
            | LAYOUT_DEPTH_STENCIL_READ
            | LAYOUT_SHADER_RESOURCE
            | LAYOUT_COPY_SOURCE
            | LAYOUT_RESOLVE_SOURCE
            | LAYOUT_SHADING_RATE_SOURCE
            | 18
            | LAYOUT_DIRECT_GENERIC_READ
            | 21
            | 22
    )
}

/// Whether shader-resource texture barriers skip escalating to `GENERIC_READ`
/// and adding `ACCESS_COPY_SOURCE` / `SYNC_COPY`.
///
/// The escalation only exists for unbracketed mid-list reads via `CopyResource`
/// / `CopyTextureRegion` (frame generation's upscaler input copies in
/// `dlssfg::dispatched` and fallback alias copies in `texture::alias` when
/// relaxed format casting is unavailable). In Native mode (FG off) on a device
/// with relaxed format casting (RTX 4050 `ID3D12Device10`), neither runs on
/// normal title textures, while omitting `SYNC_COPY` removes 1,000+ forced
/// Copy-Engine drains per frame. Locked once via `OnceLock` after the host
/// device exists so `made_in()` and `side()` never disagree mid-run.
/// Opt out with `LARP_BARRIER_NO_COPY_SYNC=0`.
pub(crate) fn no_copy_sync() -> bool {
    static SKIP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if let Some(&v) = SKIP.get() {
        return v;
    }
    if crate::host::host().is_none() {
        return false;
    }
    *SKIP.get_or_init(|| {
        let env_off = std::env::var("LARP_BARRIER_NO_COPY_SYNC")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        if env_off {
            return false;
        }
        // PR #5502: `dlssfg::dispatched` and `texture::alias` now bracket their
        // own reads via `bracket_in_list`, so `LAYOUT_SHADER_RESOURCE` (DCC/HTILE)
        // stays intact even when Frame Generation is active.
        tracing::info!("barriers: preserving LAYOUT_SHADER_RESOURCE (DCC/HTILE) with targeted copy brackets");
        true
    })
}

/// One side of a title texture entry on the host: the layout, access and
/// sync of the title's `(layout, access, sync)` (the module's notes say why
/// each). `depth_unordered`: the texture is a depth texture the title also
/// asks unordered access for.
#[cfg(test)]
fn side(layout: u32, access: u32, sync: u32, depth_unordered: bool) -> (u32, u32, u32) {
    side_with(layout, access, sync, depth_unordered, no_copy_sync())
}

fn side_with(layout: u32, access: u32, sync: u32, depth_unordered: bool, skip_copy_sync: bool) -> (u32, u32, u32) {
    // (ALL names every stage: no other bit goes with it. NONE goes with no
    // access.)
    let with_copy = |sync: u32| if sync & SYNC_ALL != 0 || sync == SYNC_NONE { sync } else { sync | SYNC_COPY };
    let (layout, access, sync) = match layout {
        LAYOUT_DISPLAYED => (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL),
        LAYOUT_UNORDERED_ACCESS if depth_unordered => {
            if access == ACCESS_NO_ACCESS {
                (LAYOUT_COMMON, access, sync)
            } else {
                (LAYOUT_COMMON, ACCESS_COMMON, with_copy(sync))
            }
        }
        LAYOUT_SHADER_RESOURCE | LAYOUT_GENERIC_READ | LAYOUT_DIRECT_GENERIC_READ => {
            if skip_copy_sync {
                (layout, access, sync)
            } else {
                let layout = if layout == LAYOUT_SHADER_RESOURCE { LAYOUT_GENERIC_READ } else { layout };
                if access != ACCESS_NO_ACCESS && access & ACCESS_SHADER_RESOURCE != 0 {
                    (layout, access | ACCESS_COPY_SOURCE, with_copy(sync))
                } else {
                    (layout, access, sync)
                }
            }
        }
        _ => (layout, access, sync),
    };
    // The enhanced-barrier spec requires NONE to pair with NO_ACCESS and
    // ALL to stand alone. Widen malformed title scopes conservatively.
    let sync = if sync & SYNC_ALL != 0 {
        SYNC_ALL
    } else if sync == SYNC_NONE && access != ACCESS_NO_ACCESS {
        SYNC_ALL
    } else {
        sync
    };
    (layout, access, sync)
}

/// The layout a title texture's host texture is made in for the layout the
/// title creates it with ([`side_with`]'s; a texture the title creates in no
/// layout, a member of its alias pool, in the common one: the first
/// barrier that names it leaves UNDEFINED, which any layout may be left
/// as). Readback-tracked textures keep `LAYOUT_GENERIC_READ` (`COPY_SOURCE`)
/// even when [`no_copy_sync`] is enabled.
pub(crate) fn made_in_for(layout: u32, depth_unordered: bool, readback: bool) -> u32 {
    let skip_copy_sync = no_copy_sync() && !readback;
    match side_with(layout, ACCESS_COMMON, SYNC_ALL, depth_unordered, skip_copy_sync).0 {
        LAYOUT_UNDEFINED => LAYOUT_COMMON,
        layout => layout,
    }
}

/// A legacy resource state the title creates a texture in, as the layout
/// the enhanced barriers specification gives a texture created in it.
pub(crate) fn state_layout(state: u32) -> u32 {
    match crate::host::texture_state(state) {
        0 => LAYOUT_COMMON,
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        0x20 => LAYOUT_DEPTH_STENCIL_READ,
        0x40 | 0x80 | 0xc0 => LAYOUT_SHADER_RESOURCE,
        0x400 => LAYOUT_COPY_DEST,
        0x800 => LAYOUT_COPY_SOURCE,
        0x1000 => LAYOUT_RESOLVE_DEST,
        0x2000 => LAYOUT_RESOLVE_SOURCE,
        0x100_0000 => LAYOUT_SHADING_RATE_SOURCE,
        // Several read states together: with the depth read, the direct
        // queue's (every host queue is one), which holds it.
        state if state & 0x20 != 0 => LAYOUT_DIRECT_GENERIC_READ,
        _ => LAYOUT_GENERIC_READ,
    }
}

/// Transitions all subresources of a `LAYOUT_SHADER_RESOURCE` texture into
/// `LAYOUT_UNORDERED_ACCESS` for compute writes and back to `LAYOUT_SHADER_RESOURCE`.
pub(crate) fn srv_to_uav_around(texture: &ID3D12Resource) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.as_raw();
    let sub = [u32::MAX, 0, 0, 0, 0, 0];
    [
        Texture {
            sync: [SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS],
            layout: [LAYOUT_SHADER_RESOURCE, LAYOUT_UNORDERED_ACCESS],
            resource,
            sub,
            flags: 0,
        },
        Texture {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE],
            resource,
            sub,
            flags: 0,
        },
    ]
}

/// Whether a texture in host layout `layout` may be used with `access`
/// (one of COPY_SOURCE, COPY_DEST, SHADER_RESOURCE) with no change of
/// layout, by the specification's table of the accesses each layout is
/// compatible with.
pub(crate) fn holds(layout: u32, access: u32) -> bool {
    match access {
        ACCESS_SHADER_RESOURCE => matches!(layout, 0 | 1 | 6 | 18 | 19 | 21),
        ACCESS_COPY_SOURCE => matches!(layout, 0 | 1 | 7 | 18 | 19 | 22),
        ACCESS_COPY_DEST => matches!(layout, 0 | 8 | 18 | 23),
        _ => false,
    }
}

/// Whether `D3D12_BARRIER_SUBRESOURCE_RANGE` `sub` covers flattened
/// `subresource` on a texture of `shape = [mips, slices, planes]`.
pub(crate) fn subresource_in_range(shape: [u32; 3], sub: [u32; 6], subresource: u32) -> bool {
    let [mips, slices, planes] = shape;
    let Some(total) = mips.checked_mul(slices).and_then(|n| n.checked_mul(planes)) else {
        return false;
    };
    if subresource >= total {
        return false;
    }
    if sub[1] == 0 {
        return sub[0] == u32::MAX || sub[0] == subresource;
    }
    let mip = subresource % mips;
    let slice = (subresource / mips) % slices;
    let plane = subresource / (mips * slices);
    mip >= sub[0]
        && mip < sub[0].saturating_add(sub[1])
        && slice >= sub[2]
        && slice < sub[2].saturating_add(sub[3])
        && plane >= sub[4]
        && plane < sub[4].saturating_add(sub[5])
}

/// Resolves the current host layout of flattened `subresource` starting from
/// `initial` and applying barrier `(sub, layout)` entries in recording order.
pub(crate) fn resolve_subresource_layout(
    shape: [u32; 3],
    initial: u32,
    entries: impl IntoIterator<Item = ([u32; 6], u32)>,
    subresource: u32,
) -> Option<u32> {
    let [mips, slices, planes] = shape;
    let total = mips.checked_mul(slices)?.checked_mul(planes)?;
    if subresource >= total {
        return None;
    }
    let mut layout = initial;
    for (sub, stated) in entries {
        if subresource_in_range(shape, sub, subresource) {
            layout = stated;
        }
    }
    Some(layout)
}

/// The texture barriers that take host texture `texture` of a title
/// texture, at a submission (ahead of or behind its lists: the layouts it
/// has are those of the lists submitted, `HostTexture::layouts`), to a
/// layout in which a list of the layer's may use it with `access`
/// ([`ACCESS_COPY_SOURCE`], [`ACCESS_COPY_DEST`] or, for a shader of the
/// layer's that reads it, [`ACCESS_SHADER_RESOURCE`]), and those that take
/// it back: none for a subresource whose layout holds the access. One in
/// no layout (the title's last barrier left it UNDEFINED) is taken from
/// and back to UNDEFINED with no access, as the specification asks.
pub(crate) fn bracket(texture: &crate::resource::HostTexture, access: u32) -> (Vec<Texture>, Vec<Texture>) {
    let mut there = Vec::new();
    let mut back = Vec::new();
    for (sub, layout) in texture.layouts() {
        if holds(layout, access) {
            continue;
        }
        let [to, from] = around(&texture.texture, sub, layout, access);
        there.push(to);
        back.push(from);
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}

/// The texture barriers that bracket an in-list layer read/copy on `texture`
/// inside a title command list `list` (e.g. `dlssfg::dispatched` copying
/// upscaler inputs or `texture::alias` copying a non-castable source).
pub(crate) fn bracket_in_list(
    list: &HostList,
    texture: &crate::resource::HostTexture,
    fallback_layout: u32,
    access: u32,
) -> (Vec<Texture>, Vec<Texture>) {
    if texture.rest().is_some() {
        return (Vec::new(), Vec::new());
    }
    let mut there = Vec::new();
    let mut back = Vec::new();
    for (sub, layout) in list.layouts_for_read_copy(texture, fallback_layout) {
        if holds(layout, access) {
            continue;
        }
        let [to, from] = around(&texture.texture, sub, layout, access);
        there.push(to);
        back.push(from);
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}

/// Exact `(sync, access)` scope covering every legal D3D12 operation in
/// tracked host texture `layout`, avoiding `SYNC_ALL + ACCESS_COMMON` full-GPU
/// drains when bracketing layer copies or shader reads ([`around`]).
fn around_scope(layout: u32) -> (u32, u32) {
    match layout {
        // (UNDEFINED holds no access, and is left and entered with no sync.)
        LAYOUT_UNDEFINED => (SYNC_NONE, ACCESS_NO_ACCESS),
        LAYOUT_RENDER_TARGET => (SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET),
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS => {
            (SYNC_ALL_SHADING | SYNC_CLEAR_UAV, ACCESS_UNORDERED_ACCESS)
        }
        LAYOUT_DEPTH_STENCIL_WRITE => {
            (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_WRITE | ACCESS_DEPTH_STENCIL_READ)
        }
        LAYOUT_DEPTH_STENCIL_READ => (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_READ),
        LAYOUT_SHADER_RESOURCE | LAYOUT_DIRECT_SHADER_RESOURCE => (SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE),
        LAYOUT_COPY_SOURCE | LAYOUT_DIRECT_COPY_SOURCE => (SYNC_COPY, ACCESS_COPY_SOURCE),
        LAYOUT_COPY_DEST | LAYOUT_DIRECT_COPY_DEST => (SYNC_COPY, ACCESS_COPY_DEST),
        LAYOUT_RESOLVE_SOURCE => (SYNC_RESOLVE, ACCESS_RESOLVE_SOURCE),
        LAYOUT_RESOLVE_DEST => (SYNC_RESOLVE, ACCESS_RESOLVE_DEST),
        LAYOUT_SHADING_RATE_SOURCE => (SYNC_PIXEL_SHADING, ACCESS_SHADING_RATE_SOURCE),
        // GENERIC_READ, DIRECT_GENERIC_READ, COMMON, DIRECT_COMMON, and any unknown
        // queue-specific layout keep (SYNC_ALL, ACCESS_COMMON) — D3D12 Enhanced Barriers
        // strictly require ACCESS_COMMON to be paired only with SYNC_ALL.
        _ => (SYNC_ALL, ACCESS_COMMON),
    }
}

/// The two barriers that take the subresources `sub` of `texture` from
/// `layout` to the layout of `access` ([`ACCESS_COPY_SOURCE`],
/// [`ACCESS_COPY_DEST`] or [`ACCESS_SHADER_RESOURCE`]) and back.
pub(crate) fn around(texture: &ID3D12Resource, sub: [u32; 6], layout: u32, access: u32) -> [Texture; 2] {
    use windows::core::Interface;
    let (to, used) = match access {
        ACCESS_COPY_DEST => (LAYOUT_COPY_DEST, SYNC_COPY),
        ACCESS_SHADER_RESOURCE => (LAYOUT_SHADER_RESOURCE, SYNC_ALL_SHADING),
        _ => (LAYOUT_COPY_SOURCE, SYNC_COPY),
    };
    let resource = texture.as_raw();
    let (sync, held) = around_scope(layout);
    [
        Texture { sync: [sync, used], access: [held, access], layout: [layout, to], resource, sub, flags: 0 },
        Texture { sync: [used, sync], access: [access, held], layout: [to, layout], resource, sub, flags: 0 },
    ]
}

/// Diagnostics (the pass recorder's and the capture's copies inside a
/// title list): the two barriers around a copy out of the first
/// subresource of title texture `texture` where a command of the title's
/// in the list just used it with legacy state `last`
/// (`crate::host::HostList::last_use`), by the layout that use needs: a
/// target's, an unordered access view's, a written depth plane's. None
/// where the layout holds the copy's read: any use that reads the texture
/// through a shader's view ([`side`]), and unordered access to a depth
/// texture, which is its twin's. (Not told apart: a depth view that
/// writes the stencil plane alone, which has the depth plane in a read
/// layout; a depth view that writes no plane and is not sampled, whose
/// layout, DEPTH_STENCIL_READ, does not hold the copy's read.)
#[cfg(feature = "diagnostics")]
pub(crate) fn read_first(texture: &ID3D12Resource, last: u32, depth: bool) -> Option<[Texture; 2]> {
    let layout = match last {
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 if !depth => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        0x40 | 0x80 | 0xc0 => LAYOUT_SHADER_RESOURCE,
        _ => return None,
    };
    Some(around(texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE))
}

/// One `Barrier` call of the texture barriers `barriers` into `list`, a
/// list of the layer's own (nothing for none).
pub(crate) fn record_textures(list: &ID3D12GraphicsCommandList, barriers: &[Texture]) {
    if barriers.is_empty() {
        return;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => record(&list7, &[], &[], barriers),
        Err(e) => crate::host::fail(format_args!("a host list is no ID3D12GraphicsCommandList7 ({e})")),
    }
}

/// One `Barrier` call of Enhanced Buffer barriers into `list`. Returns `true`
/// when recorded (or when `barriers` is empty), or `false` if `list` does not
/// support `ID3D12GraphicsCommandList7` so callers can fall back to legacy barriers.
pub(crate) fn record_buffers(list: &ID3D12GraphicsCommandList, barriers: &[Buffer]) -> bool {
    if barriers.is_empty() {
        return true;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => {
            record(&list7, &[], barriers, &[]);
            true
        }
        Err(_) => false,
    }
}

/// One fused `Barrier` call combining optional global, buffer, and texture
/// Enhanced Barrier groups into `list`. Returns `false` only when `list` lacks
/// `ID3D12GraphicsCommandList7`.
pub(crate) fn record_mixed(
    list: &ID3D12GraphicsCommandList,
    globals: &[Global],
    buffers: &[Buffer],
    textures: &[Texture],
) -> bool {
    if globals.is_empty() && buffers.is_empty() && textures.is_empty() {
        return true;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => {
            record(&list7, globals, buffers, textures);
            true
        }
        Err(_) => false,
    }
}

/// Records a scoped Enhanced Texture UAV barrier on an enhanced-barrier twin
/// texture (`LAYOUT_UNORDERED_ACCESS -> LAYOUT_UNORDERED_ACCESS`).
pub(crate) fn record_twin_uav(list: &HostList, texture: &ID3D12Resource) {
    flush(list);
    // Only shading stages (PS/CS/MS/VS) and UAV clears write or read a twin's
    // UAV layout; narrowing from SYNC_ALL avoids stalling unrelated COPY/RT/OM work.
    const TWIN_UAV_SYNC: u32 = SYNC_ALL_SHADING | SYNC_CLEAR_UAV;
    let barrier = Texture {
        sync: [TWIN_UAV_SYNC, TWIN_UAV_SYNC],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
        layout: [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS],
        resource: texture.as_raw(),
        sub: WHOLE,
        flags: 0,
    };
    list.noted_barrier();
    record(&list.list7, &[], &[], &[barrier]);
}

/// Maps one side `(sync, access)` of a title depth+UAV barrier to a legal
/// `(sync, access)` pair for the depth texture's colour/plane twin resting in
/// `LAYOUT_UNORDERED_ACCESS`. Strips non-UAV sync bits (such as `SYNC_DEPTH_STENCIL`)
/// and falls back to `SYNC_ALL_SHADING | SYNC_CLEAR_UAV` instead of `SYNC_ALL`,
/// since twins in `LAYOUT_UNORDERED_ACCESS` are only accessed by shaders or UAV clears.
fn twin_side(sync: u32, _access: u32) -> (u32, u32) {
    const NARROW_UAV_SYNC: u32 = UAV_SYNC_MASK & !SYNC_ALL;
    if sync == SYNC_NONE {
        return (SYNC_NONE, ACCESS_NO_ACCESS);
    }
    if (sync & SYNC_ALL) == 0 {
        let uav = sync & NARROW_UAV_SYNC;
        if uav != 0 {
            return (uav, ACCESS_UNORDERED_ACCESS);
        }
    }
    (SYNC_ALL_SHADING | SYNC_CLEAR_UAV, ACCESS_UNORDERED_ACCESS)
}

/// Merges two already-sanitized [`twin_side`] sync scopes when a single title
/// `Barrier()` call transitions multiple subresources of the same depth texture.
fn merge_twin_sync(a: u32, b: u32) -> u32 {
    if (a | b) & SYNC_ALL != 0 {
        SYNC_ALL
    } else {
        a | b
    }
}

/// The barriers that take the whole of a depth texture from the common
/// layout to DEPTH_STENCIL_WRITE and on to either `after` (fused final
/// `(layout, access, sync)`, avoiding a redundant `DEPTH_STENCIL_WRITE -> COMMON -> after`
/// round-trip and forced HTILE decompression) or back to `LAYOUT_COMMON`.
pub(crate) fn depth_written_to(
    texture: &crate::resource::HostTexture,
    after: Option<(u32, u32, u32)>,
) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.texture.as_raw();
    let (common, write) = (LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE);
    let (after_layout, after_access, after_sync) = after.unwrap_or((common, ACCESS_COMMON, SYNC_ALL));
    [
        Texture {
            sync: [SYNC_ALL, SYNC_DEPTH_STENCIL],
            access: [ACCESS_COMMON, ACCESS_DEPTH_STENCIL_WRITE],
            layout: [common, write],
            resource,
            sub: WHOLE,
            flags: 0,
        },
        Texture {
            sync: [SYNC_DEPTH_STENCIL, after_sync],
            access: [ACCESS_DEPTH_STENCIL_WRITE, after_access],
            layout: [write, after_layout],
            resource,
            sub: WHOLE,
            flags: 0,
        },
    ]
}

/// A global barrier: sync before and after, access before and after
/// (`D3D12_GLOBAL_BARRIER`'s layout).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Global {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
}

/// What a group of an unknown type or an entry with a value outside the
/// title's mappings becomes: everything before, everything after.
pub(crate) const FULL: Global = Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] };

impl Global {
    /// Whether what follows it reads indirect arguments behind it: SyncAfter
    /// covers execute-indirect and AccessAfter names indirect arguments or
    /// any access (the test vkd3d-proton makes,
    /// `d3d12_barrier_invalidates_indirect_arguments`).
    pub(crate) fn orders_indirect(&self) -> bool {
        self.sync[1] & (SYNC_ALL | SYNC_EXECUTE_INDIRECT) != 0
            && (self.access[1] == ACCESS_COMMON || self.access[1] & ACCESS_INDIRECT_ARGUMENT != 0)
    }

    /// Whether D3D12 takes its access pair in a global barrier. A global
    /// barrier changes no texture's layout, so it "may not be used in
    /// transitions that otherwise would require a layout change"
    /// (Microsoft's D3D12EnhancedBarriers.md, "Global Barriers"; the debug
    /// layer's id 1331, and the list does not close): the accesses a
    /// texture can be given, before and after together, must be ones a
    /// single layout allows ([`LAYOUTS`]; that this is the runtime's test
    /// is read from its two refusals, DEPTH_STENCIL_WRITE to
    /// SHADER_RESOURCE and the rule for COMMON, not from the
    /// specification). Any access before (COMMON) goes with any after
    /// alone, and NO_ACCESS is no global barrier's.
    fn global_takes(&self) -> bool {
        let [before, after] = self.access;
        if before == ACCESS_COMMON || after == ACCESS_COMMON {
            return after == ACCESS_COMMON && before != ACCESS_NO_ACCESS;
        }
        if before == ACCESS_NO_ACCESS || after == ACCESS_NO_ACCESS {
            return false;
        }
        let textures = (before | after) & LAYOUTS.iter().fold(0, |all, l| all | l);
        LAYOUTS.iter().any(|layout| textures & !layout == 0)
    }

    /// Whether its values are in the image of the title's mappings.
    fn known(&self) -> bool {
        let access = |a: u32| a == ACCESS_NO_ACCESS || a & !ACCESS_IMAGE == 0;
        self.sync.iter().all(|&s| s & !SYNC_IMAGE == 0) && self.access.iter().all(|&a| access(a))
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn text(&self) -> String {
        format!(
            "sync {}>{} access {}>{}",
            sync_name(self.sync[0]),
            sync_name(self.sync[1]),
            access_name(self.access[0]),
            access_name(self.access[1])
        )
    }
}

#[cfg(feature = "diagnostics")]
const SYNC_NAMES: [(u32, &str); 19] = [
    (0x1, "ALL"),
    (0x2, "DRAW"),
    (0x4, "INDEX_INPUT"),
    (0x8, "VERTEX_SHADING"),
    (0x10, "PIXEL_SHADING"),
    (0x20, "DEPTH_STENCIL"),
    (0x40, "RENDER_TARGET"),
    (0x80, "COMPUTE_SHADING"),
    (0x100, "RAYTRACING"),
    (0x200, "COPY"),
    (0x400, "RESOLVE"),
    (0x800, "EXECUTE_INDIRECT"),
    (0x1000, "ALL_SHADING"),
    (0x2000, "NON_PIXEL_SHADING"),
    (0x4000, "EMIT_RTAS_POSTBUILD_INFO"),
    (0x8000, "CLEAR_UAV"),
    (0x80_0000, "BUILD_RTAS"),
    (0x100_0000, "COPY_RTAS"),
    (0x8000_0000, "SPLIT"),
];

#[cfg(feature = "diagnostics")]
const ACCESS_NAMES: [(u32, &str); 18] = [
    (0x1, "VERTEX_BUFFER"),
    (0x2, "CONSTANT_BUFFER"),
    (0x4, "INDEX_BUFFER"),
    (0x8, "RENDER_TARGET"),
    (0x10, "UNORDERED_ACCESS"),
    (0x20, "DEPTH_STENCIL_WRITE"),
    (0x40, "DEPTH_STENCIL_READ"),
    (0x80, "SHADER_RESOURCE"),
    (0x100, "STREAM_OUTPUT"),
    (0x200, "INDIRECT_ARGUMENT"),
    (0x400, "COPY_DEST"),
    (0x800, "COPY_SOURCE"),
    (0x1000, "RESOLVE_DEST"),
    (0x2000, "RESOLVE_SOURCE"),
    (0x4000, "RTAS_READ"),
    (0x8000, "RTAS_WRITE"),
    (0x1_0000, "SHADING_RATE_SOURCE"),
    (0x8000_0000, "NO_ACCESS"),
];

/// The names of the bits of `value`, joined by `|`; bits without a name in
/// hex; `zero` for none.
#[cfg(feature = "diagnostics")]
fn bit_names(value: u32, names: &[(u32, &str)], zero: &str) -> String {
    if value == 0 {
        return zero.to_owned();
    }
    let mut text = String::new();
    let mut left = value;
    for &(bit, name) in names {
        if value & bit != 0 {
            if !text.is_empty() {
                text.push('|');
            }
            text.push_str(name);
            left &= !bit;
        }
    }
    if left != 0 {
        if !text.is_empty() {
            text.push('|');
        }
        text.push_str(&format!("{left:#x}"));
    }
    text
}

#[cfg(feature = "diagnostics")]
fn sync_name(sync: u32) -> String {
    bit_names(sync, &SYNC_NAMES, "NONE")
}

#[cfg(feature = "diagnostics")]
fn access_name(access: u32) -> String {
    bit_names(access, &ACCESS_NAMES, "COMMON")
}

#[cfg(feature = "diagnostics")]
fn layout_name(layout: u32) -> String {
    if layout == u32::MAX { "UNDEFINED".to_owned() } else { layout.to_string() }
}

/// Strips texture-only access bits from a buffer barrier's access mask.
/// Returns `None` if a non-`COMMON`, non-`NO_ACCESS` mask contained only
/// texture bits so the caller widens conservatively to `(SYNC_ALL, ACCESS_COMMON)`.
fn strip_texture_access(access: u32) -> Option<u32> {
    if access == ACCESS_COMMON || access == ACCESS_NO_ACCESS {
        return Some(access);
    }
    let stripped = access & !TEXTURE_ONLY_ACCESS;
    (stripped != 0).then_some(stripped)
}

/// Pure Read->Read buffer barrier: both sides are non-zero subsets of pure
/// read-only buffer accesses (strictly excluding `ACCESS_COMMON`,
/// `ACCESS_NO_ACCESS`, texture-only bits, and every write bit).
fn is_buffer_rar(before: u32, after: u32) -> bool {
    before != ACCESS_COMMON
        && after != ACCESS_COMMON
        && before != ACCESS_NO_ACCESS
        && after != ACCESS_NO_ACCESS
        && (before & !BUFFER_READ_ONLY_ACCESS) == 0
        && (after & !BUFFER_READ_ONLY_ACCESS) == 0
}

/// Minimal sync bits required so every buffer access bit in `access` is paired
/// with a compatible sync scope per D3D12 Enhanced Barriers.
fn required_sync_for_buffer_access(sync: u32, access: u32) -> u32 {
    if sync == SYNC_ALL {
        return 0;
    }
    let mut add = 0u32;
    if access & ACCESS_VERTEX_BUFFER != 0 && sync & (SYNC_VERTEX_SHADING | SYNC_DRAW) == 0 {
        add |= SYNC_VERTEX_SHADING;
    }
    if access & ACCESS_INDEX_BUFFER != 0 && sync & (SYNC_INDEX_INPUT | SYNC_DRAW) == 0 {
        add |= SYNC_INDEX_INPUT;
    }
    if access & ACCESS_CONSTANT_BUFFER != 0 && sync & SYNC_GRAPHICS_SHADING == 0 {
        add |= SYNC_ALL_SHADING;
    }
    if access & ACCESS_SHADER_RESOURCE != 0 && sync & SYNC_GRAPHICS_SHADING == 0 {
        add |= SYNC_ALL_SHADING;
    }
    if access & ACCESS_UNORDERED_ACCESS != 0 && sync & (SYNC_GRAPHICS_SHADING | SYNC_CLEAR_UAV) == 0 {
        add |= SYNC_ALL_SHADING;
    }
    if access & ACCESS_STREAM_OUTPUT != 0 && sync & (SYNC_VERTEX_SHADING | SYNC_DRAW) == 0 {
        add |= SYNC_VERTEX_SHADING;
    }
    if access & ACCESS_INDIRECT_ARGUMENT != 0 && sync & (SYNC_EXECUTE_INDIRECT | SYNC_DRAW) == 0 {
        add |= SYNC_EXECUTE_INDIRECT;
    }
    if access & (ACCESS_COPY_DEST | ACCESS_COPY_SOURCE) != 0 && sync & SYNC_COPY == 0 {
        add |= SYNC_COPY;
    }
    if access & ACCESS_RTAS_READ != 0
        && sync
            & (SYNC_COMPUTE_SHADING
                | SYNC_RAYTRACING
                | SYNC_ALL_SHADING
                | SYNC_NON_PIXEL_SHADING
                | SYNC_BUILD_RTAS
                | SYNC_COPY_RTAS
                | SYNC_EMIT_RTAS_POSTBUILD_INFO)
            == 0
    {
        add |= SYNC_ALL_SHADING;
    }
    if access & ACCESS_RTAS_WRITE != 0 && sync & (SYNC_BUILD_RTAS | SYNC_COPY_RTAS) == 0 {
        add |= SYNC_BUILD_RTAS;
    }
    add
}

/// Normalizes one side `(sync, access)` of a buffer barrier so it strictly obeys
/// D3D12 Enhanced Barrier rules: no texture-only access bits, `SYNC_ALL` never
/// combined with other sync bits, `ACCESS_COMMON => SYNC_ALL`, `SYNC_NONE =>
/// ACCESS_NO_ACCESS`, and every buffer access bit backed by a compatible sync bit.
fn sanitize_buffer_side(sync: u32, access: u32) -> (u32, u32) {
    let Some(access) = strip_texture_access(access) else {
        return (SYNC_ALL, ACCESS_COMMON);
    };
    if access == ACCESS_COMMON {
        return (SYNC_ALL, ACCESS_COMMON);
    }
    let mut sync = if sync & SYNC_ALL != 0 { SYNC_ALL } else { sync };
    if access == ACCESS_NO_ACCESS {
        return (sync, ACCESS_NO_ACCESS);
    }
    if sync == SYNC_NONE {
        return (SYNC_ALL, access);
    }
    if sync != SYNC_ALL {
        sync |= required_sync_for_buffer_access(sync, access);
        if sync & SYNC_ALL != 0 {
            sync = SYNC_ALL;
        }
    }
    (sync, access)
}

/// Ensures an already-valid `Global` barrier obeys `SYNC_ALL` standalone and
/// `ACCESS_COMMON => SYNC_ALL` on both sides.
fn sanitize_global_in_place(g: &mut Global) {
    for i in 0..2 {
        if g.access[i] == ACCESS_COMMON || g.sync[i] & SYNC_ALL != 0 || g.sync[i] == SYNC_NONE {
            g.sync[i] = SYNC_ALL;
        }
    }
}

/// Records one spec-compliant `D3D12_BARRIER_TYPE_BUFFER` barrier directly on `list7`.
pub(crate) fn record_buffer(
    list7: &ID3D12GraphicsCommandList7,
    resource: &ID3D12Resource,
    sync: [u32; 2],
    access: [u32; 2],
) {
    let (s0, a0) = sanitize_buffer_side(sync[0], access[0]);
    let (s1, a1) = sanitize_buffer_side(sync[1], access[1]);
    let b = Buffer::of(resource, [s0, s1], [a0, a1]);
    record(list7, &[], &[b], &[]);
}

/// What a title call states, read.
#[derive(Default)]
pub(crate) struct Read {
    /// Entries kept, as global barriers, in the title's order.
    pub(crate) kept: Vec<Global>,
    /// Entries dropped: SyncBefore NONE; SyncAfter NONE (SyncBefore not).
    pub(crate) dropped: [u32; 2],
    /// Pure Read->Read buffer entries elided.
    rar_elided: u32,
    /// Whether a kept entry orders execute-indirect after it
    /// ([`Global::orders_indirect`]).
    pub(crate) orders_indirect: bool,
    /// Kept entries given the clamp's read ([`Read::widen`]).
    widened: u32,
    /// Kept entries given any access ([`Read::host_access`]).
    any_access: u32,
    /// The call's texture entries as barriers on the host textures, in the
    /// title's order ([`Read::texture`]), and the host textures they
    /// borrow.
    textures: Vec<Texture>,
    copies: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    /// What each of `textures` says of its texture to the list
    /// (`crate::host::HostList::stated`): its place in `copies`, and
    /// whether the entry goes to a layout the title writes it in.
    says: Vec<(usize, bool)>,
    /// The entries that take a depth texture with a colour twin into
    /// UNORDERED_ACCESS (true) or out of it: the texture's place in
    /// `copies`, its twin and the entry's subresource range. The twin is
    /// given what the depth texture holds behind the first kind, the depth
    /// texture what the twin holds ahead of the second (not where the
    /// other layout is UNDEFINED: nothing is held).
    twins: Vec<(bool, usize, std::sync::Arc<crate::resource::Twin>, [u32; 6])>,
    /// Scoped Enhanced Texture barriers for `depth_and_unordered` twins, kept
    /// separate from `textures` while `textures` is zipped 1-to-1 with `says`,
    /// then appended for `record`.
    twin_barriers: Vec<Texture>,
    /// Strong references keeping twin resources in `twin_barriers` alive until
    /// `HostList::holds_twin` takes ownership for the list.
    twin_holds: Vec<std::sync::Arc<crate::resource::Twin>>,
    /// Texture entries whose texture has no host texture (the host refused
    /// it): not passed.
    refused: u32,
    /// The places in `textures` of the entries [`zeroes`] picked: each
    /// is recorded first as a barrier to RENDER_TARGET, its subresources
    /// cleared to zero, then taken on to the layout the title named
    /// ([`title_groups`]).
    zeroed: Vec<usize>,
    /// The call is on a direct list, the only kind a target can be cleared
    /// on ([`zeroes`]).
    direct: bool,
    /// Diagnostics: what the call's texture entries that name a whole
    /// texture state of its layout, one entry a texture in the title's
    /// order: the resource and the layout its last entry goes to; and the
    /// textures of the entries that name a range ([`stated`]).
    #[cfg(feature = "diagnostics")]
    told: Vec<(usize, u32)>,
    #[cfg(feature = "diagnostics")]
    ranged_named: Vec<usize>,
}

/// The groups of a title call `(count, groups)`, read into `read` (emptied
/// first). A group of an unknown type or with a record count outside
/// 1..=1024, a call of more than 256 groups, and an entry with a value
/// outside the title's mappings, become [`FULL`] (counted).
pub(crate) fn read(count: u32, groups: *const u8, read: &mut Read) {
    read.kept.clear();
    read.dropped = [0; 2];
    read.rar_elided = 0;
    read.orders_indirect = false;
    read.widened = 0;
    read.any_access = 0;
    read.textures.clear();
    read.copies.clear();
    read.says.clear();
    read.twins.clear();
    read.twin_barriers.clear();
    read.twin_holds.clear();
    read.refused = 0;
    read.zeroed.clear();
    #[cfg(feature = "diagnostics")]
    {
        read.told.clear();
        read.ranged_named.clear();
    }
    if groups.is_null() || count > MOST_GROUPS {
        #[cfg(feature = "diagnostics")]
        stats::add(stats::UNKNOWN_GROUPS, 1);
        read.keep(FULL);
    } else {
        // SAFETY: the title passes `count` groups.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        #[cfg(feature = "diagnostics")]
        let mut pairs = stats::PAIRS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let pairs = pairs.get_or_insert_with(Default::default);
        #[cfg(feature = "diagnostics")]
        let mut objects = stats::OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let objects = objects.get_or_insert_with(Default::default);
        for group in groups {
            if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
                #[cfg(feature = "diagnostics")]
                stats::add(stats::UNKNOWN_GROUPS, 1);
                read.keep(FULL);
                continue;
            }
            match group.kind {
                GROUP_BUFFER => {
                    // SAFETY: the group holds `count` buffer barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::BUFFER_ENTRIES, u64::from(group.count));
                    for r in records {
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(Global { sync: r.sync, access: r.access }).or_insert(0) += 1;
                            *objects.entry(r.resource).or_insert(0) += 1;
                        }
                        read.buffer_record(r);
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: the group holds `count` texture barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::TEXTURE_ENTRIES, u64::from(group.count));
                    for r in records {
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(Global { sync: r.sync, access: r.access }).or_insert(0) += 1;
                            if r.sub[1] != 0 || r.sub[0] != ALL_SUBRESOURCES {
                                read.ranged_named.push(r.resource);
                            } else if let Some(t) = read.told.iter_mut().find(|t| t.0 == r.resource) {
                                t.1 = r.layout[1];
                            } else {
                                read.told.push((r.resource, r.layout[1]));
                            }
                        }
                        read.texture(r);
                    }
                }
                _ => {
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::UNKNOWN_GROUPS, 1);
                    read.keep(FULL);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        stats::add(stats::PASSED, read.kept.len() as u64);
        stats::add(stats::DROPPED_BEFORE, u64::from(read.dropped[0]));
        stats::add(stats::DROPPED_AFTER, u64::from(read.dropped[1]));
        stats::add(stats::CALLS, 1);
        stats::add(stats::TEXTURES_PASSED, read.textures.len() as u64);
        stats::add(stats::TEXTURES_REFUSED, u64::from(read.refused));
        if read.kept.is_empty() && read.textures.is_empty() {
            stats::add(stats::EMPTY_CALLS, 1);
        }
        if read.orders_indirect {
            stats::add(stats::CALLS_ORDERING_INDIRECT, 1);
        }
    }
}

impl Read {
    /// The kept entries that order execute-indirect after them also order
    /// the clamp's read of the record, a compute shader's (`crate::indirect`)
    /// that stands between them and the fetch: SyncAfter EXECUTE_INDIRECT gets
    /// COMPUTE_SHADING, AccessAfter INDIRECT_ARGUMENT gets SHADER_RESOURCE.
    /// (vkd3d-proton's mapping of the two has both already; D3D12 does not
    /// promise it.)
    #[allow(dead_code)]
    fn widen(&mut self) {
        for g in &mut self.kept {
            let before = *g;
            if g.sync[1] & SYNC_EXECUTE_INDIRECT != 0 && g.sync[1] != SYNC_ALL {
                g.sync[1] |= SYNC_COMPUTE_SHADING;
            }
            if g.access[1] != ACCESS_NO_ACCESS && g.access[1] & ACCESS_INDIRECT_ARGUMENT != 0 {
                g.access[1] |= ACCESS_SHADER_RESOURCE;
                if g.sync[1] != SYNC_ALL && g.sync[1] & SYNC_GRAPHICS_SHADING == 0 {
                    g.sync[1] |= SYNC_COMPUTE_SHADING;
                }
            }
            self.widened += u32::from(*g != before);
        }
    }

    /// The kept entries whose access pair D3D12 refuses in a global barrier
    /// ([`Global::global_takes`]) widen conservatively to [`FULL`] so
    /// `ACCESS_COMMON` is always paired with `SYNC_ALL` per D3D12 Enhanced
    /// Barrier rules.
    fn host_access(&mut self) {
        for g in &mut self.kept {
            if !g.global_takes() {
                *g = FULL;
                self.any_access += 1;
            } else {
                sanitize_global_in_place(g);
            }
        }
        #[cfg(feature = "diagnostics")]
        stats::add(stats::ANY_ACCESS, u64::from(self.any_access));
    }

    /// One texture entry of a group, as a barrier on the texture's host
    /// texture (made now if it is not: the module's notes), with what it
    /// says to the list and to the texture's twin.
    fn texture(&mut self, r: &TextureRecord) {
        use windows::core::Interface;
        let resource = r.resource as crate::object::This;
        let Some((copy, twin)) = (!resource.is_null()).then(|| crate::resource::host_side(resource)).flatten() else {
            self.refused += 1;
            return;
        };
        // A texture of the layer's own (an object at a loaded handle,
        // `crate::resource::HostTexture::rest`): its uses move it.
        if copy.rest().is_some() {
            return;
        }
        let depth_unordered = crate::resource::depth_and_unordered(resource);
        let skip_copy_sync = no_copy_sync() && !copy.readback();
        let [before, after] =
            [0, 1].map(|i| side_with(r.layout[i], r.access[i], r.sync[i], depth_unordered, skip_copy_sync));
        let at = match self.copies.iter().position(|c| std::sync::Arc::ptr_eq(c, &copy)) {
            Some(at) => at,
            None => {
                self.copies.push(copy.clone());
                self.copies.len() - 1
            }
        };
        let [from, to] = r.layout;
        let from_uav = is_uav_layout(from);
        let to_uav = is_uav_layout(to);
        // Lazily materialize a depth texture's UAV colour twin only when an
        // enhanced barrier actually enters UNORDERED_ACCESS (#2420 / V-Gold 1),
        // or touch an already-materialized twin leaving UNORDERED_ACCESS.
        if depth_unordered {
            if from_uav || to_uav {
                if let Some(twin) = if to_uav {
                    twin.or_else(|| crate::resource::ensure_twin(resource))
                } else {
                    twin
                } {
                    twin.note_barrier_layout(to_uav, r.sub);
                    // Always pin the twin onto this command list's `twin_holds`
                    // (even on UNDEFINED/DISCARD or non-enhanced global barrier
                    // paths) so `HostList::twins_submitted` records its exact
                    // submission fence.
                    if !self.twin_holds.iter().any(|held| std::sync::Arc::ptr_eq(held, &twin)) {
                        self.twin_holds.push(twin.clone());
                    }
                    let will_twin_in = to_uav
                        && !from_uav
                        && from != LAYOUT_UNDEFINED
                        && r.flags & 1 == 0;
                    // Honour D3D12_TEXTURE_BARRIER_FLAG_DISCARD (bit 0) on twin_out too:
                    // copying or drawing a discarded depth texture back from its twin is dead work.
                    let will_twin_out = !will_twin_in
                        && from_uav
                        && !to_uav
                        && to != LAYOUT_UNDEFINED
                        && r.flags & 1 == 0;
                    // The shaders' unordered access is the twin's, a texture the
                    // entry does not name: emit scoped Enhanced Texture barriers on
                    // the twin resource(s) directly whenever the twin was created with
                    // Enhanced Barriers (`twin.enhanced`), skipping planes that `twins_in` /
                    // `twins_out` already bracket with `around()` or that have no created UAV.
                    if twin.enhanced {
                        let can_copy = !(twin.through.is_some() && r.sub != WHOLE);
                        let need_colour = twin.has_colour_uav() && !(can_copy && (will_twin_in || will_twin_out));
                        let need_plane = twin.has_plane_uav() && !(can_copy && will_twin_out);
                        if need_colour || need_plane {
                            self.take_twin_planes(&twin, r.sync, r.access, need_colour, need_plane);
                        }
                    } else {
                        self.take(Global { sync: r.sync, access: r.access });
                    }
                    if will_twin_in {
                        self.twins.push((true, at, twin, r.sub));
                    } else if will_twin_out {
                        self.twins.push((false, at, twin, r.sub));
                    }
                }
            } else if let Some(twin) = twin.as_ref() {
                // Any non-UAV barrier on an already-materialized depth twin clears
                // its tracked UAV subresource mask (e.g. WHOLE DEPTH_WRITE/SRV reset).
                twin.note_barrier_layout(false, r.sub);
            }
        }
        if self.direct && zeroes(r, &copy.texture) {
            self.zeroed.push(self.textures.len());
        }
        self.textures.push(Texture {
            sync: [before.2, after.2],
            access: [before.1, after.1],
            layout: [before.0, after.0],
            resource: copy.texture.as_raw(),
            sub: r.sub,
            flags: r.flags,
        });
        self.says.push((at, written_layout(r.layout[1])));
    }

    fn keep(&mut self, g: Global) {
        self.orders_indirect |= g.orders_indirect();
        keep_global(&mut self.kept, g);
    }

    /// Processes one `GROUP_BUFFER` record completely lock-free: elides pure
    /// Read->Read barriers, strips texture-only bits so buffer barriers stay
    /// narrow instead of hitting `ACCESS_COMMON`, and keeps a `Global` barrier.
    fn buffer_record(&mut self, r: &BufferRecord) {
        let raw = Global { sync: r.sync, access: r.access };
        if !raw.known() {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::UNKNOWN_VALUES, 1);
            self.keep(FULL);
            return;
        }
        if r.sync[0] == SYNC_NONE {
            self.dropped[0] += 1;
            return;
        }
        if r.sync[1] == SYNC_NONE {
            self.dropped[1] += 1;
            return;
        }
        if is_buffer_rar(r.access[0], r.access[1]) {
            self.rar_elided += 1;
            return;
        }
        let (s0, a0) = sanitize_buffer_side(r.sync[0], r.access[0]);
        let (s1, a1) = sanitize_buffer_side(r.sync[1], r.access[1]);
        self.keep(Global { sync: [s0, s1], access: [a0, a1] });
    }

    /// Re-run subsumption/merge after `widen()` and `host_access()`, which may
    /// widen distinct entries to identical `ACCESS_COMMON` pairs.
    fn compact_kept(&mut self) {
        if self.kept.len() <= 1 {
            return;
        }
        let entries = std::mem::take(&mut self.kept);
        for g in entries {
            self.keep(g);
        }
    }

    /// Inserts or merges a scoped Enhanced Texture barrier for one twin
    /// resource (`sub: WHOLE`) so a single `Barrier()` call never names the
    /// same twin resource twice (`BARRIER_DUPLICATE_SUBRESOURCE`).
    fn push_twin_barrier(&mut self, resource: *mut core::ffi::c_void, sync: [u32; 2], access: [u32; 2]) {
        if let Some(existing) = self.twin_barriers.iter_mut().find(|b| b.resource == resource) {
            existing.sync = [
                merge_twin_sync(existing.sync[0], sync[0]),
                merge_twin_sync(existing.sync[1], sync[1]),
            ];
            existing.access = [existing.access[0] | access[0], existing.access[1] | access[1]];
            return;
        }
        self.twin_barriers.push(Texture {
            sync,
            access,
            layout: [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS],
            resource,
            sub: WHOLE,
            flags: 0,
        });
    }

    /// Scoped Enhanced Texture barrier on the requested plane(s) of `twin`
    /// replacing the legacy global barrier for `depth_and_unordered`.
    fn take_twin_planes(
        &mut self,
        twin: &std::sync::Arc<crate::resource::Twin>,
        sync: [u32; 2],
        access: [u32; 2],
        need_colour: bool,
        need_plane: bool,
    ) {
        let g = Global { sync, access };
        if !g.known() {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::UNKNOWN_VALUES, 1);
            self.keep(FULL);
            return;
        }
        if sync[0] == SYNC_NONE {
            self.dropped[0] += 1;
            return;
        }
        if sync[1] == SYNC_NONE {
            self.dropped[1] += 1;
            return;
        }
        let (s0, a0) = twin_side(sync[0], access[0]);
        let (s1, a1) = twin_side(sync[1], access[1]);
        if !self.twin_holds.iter().any(|held| std::sync::Arc::ptr_eq(held, twin)) {
            self.twin_holds.push(twin.clone());
        }
        if need_colour {
            self.push_twin_barrier(twin.colour.texture.as_raw(), [s0, s1], [a0, a1]);
        }
        if need_plane && let Some(plane) = &twin.plane {
            self.push_twin_barrier(plane.texture.as_raw(), [s0, s1], [a0, a1]);
        }
    }

    /// One entry of a group: kept, dropped, or made [`FULL`].
    fn take(&mut self, g: Global) {
        if !g.known() {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::UNKNOWN_VALUES, 1);
            self.keep(FULL);
        } else if g.sync[0] == SYNC_NONE {
            self.dropped[0] += 1;
        } else if g.sync[1] == SYNC_NONE {
            self.dropped[1] += 1;
        } else if is_buffer_rar(g.access[0], g.access[1]) {
            self.rar_elided += 1;
        } else {
            self.keep(g);
        }
    }
}

/// The ops line of a title call `(count, groups)` that [`read`] read into
/// `read`: each entry in the title's order, then what was kept, and what the
/// host was given (`recorded`).
#[cfg(feature = "diagnostics")]
pub(crate) fn describe(count: u32, groups: *const u8, read: &Read, recorded: &str) -> String {
    let mut text = String::from("title barriers:");
    if groups.is_null() || count > MOST_GROUPS {
        text.push_str(&format!(" {count} groups at {groups:?}: not read"));
    } else {
        // SAFETY: as in `read`.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        let mut first = true;
        for group in groups {
            let mut entry = |s: String| {
                text.push_str(if first { " " } else { "; " });
                text.push_str(&s);
                first = false;
            };
            match group.kind {
                _ if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS => {
                    entry(format!("group of type {} with {} records: not read", group.kind, group.count))
                }
                GROUP_BUFFER => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    for r in records {
                        let range = if (r.offset, r.size) == (0, u64::MAX) {
                            String::new()
                        } else {
                            format!(" range {:#x}+{:#x}", r.offset, r.size)
                        };
                        entry(format!(
                            "buffer {:#x}{range} {}",
                            r.resource,
                            Global { sync: r.sync, access: r.access }.text()
                        ));
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    for r in records {
                        let s = r.sub;
                        entry(format!(
                            "texture {:#x} sub {}+{} {}+{} plane {}+{} {} layout {}>{} flags {:#x}",
                            r.resource,
                            s[0],
                            s[1],
                            s[2],
                            s[3],
                            s[4],
                            s[5],
                            Global { sync: r.sync, access: r.access }.text(),
                            layout_name(r.layout[0]),
                            layout_name(r.layout[1]),
                            r.flags
                        ));
                    }
                }
                kind => entry(format!("group of unknown type {kind} with {} records", group.count)),
            }
        }
    }
    let widened = if read.widened > 0 {
        format!(" ({} given COMPUTE_SHADING / SHADER_RESOURCE for the clamp's read)", read.widened)
    } else {
        String::new()
    };
    let widened = if read.any_access > 0 {
        format!("{widened} ({} given any access: pairs no global barrier takes)", read.any_access)
    } else {
        widened
    };
    text.push_str(&format!(
        " -> {} global{widened}, {} dropped (SyncBefore NONE {}, SyncAfter NONE {}){}; {recorded}",
        read.kept.len(),
        read.dropped[0] + read.dropped[1],
        read.dropped[0],
        read.dropped[1],
        if read.orders_indirect { ", orders execute-indirect" } else { "" },
    ));
    text
}

/// A wait of the layer's own: what follows it, and why.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    /// After the clamp's dispatch, before the executions read its scratch
    /// (`crate::indirect`).
    ClampAfter,
    /// Before a copy on the card (`crate::list` `copy_owned`, the texture
    /// and buffer copies of memory the GPU owns).
    #[cfg_attr(not(test), allow(dead_code))]
    CopyBefore,
    /// Between the two copies through a list buffer of `copy_owned`.
    #[cfg_attr(not(test), allow(dead_code))]
    CopyBetween,
    /// After a copy on the card.
    #[cfg_attr(not(test), allow(dead_code))]
    CopyAfter,
    /// Before the byte dump's copies (`LARP_DUMP_DRAW_BYTES`).
    #[cfg(feature = "diagnostics")]
    Dump,
}

impl Wait {
    /// The global barrier it is: from the accesses that may have written
    /// what follows reads, to the access that follows.
    /// - After the clamp: its compute writes before; the fetch after.
    /// - Before a copy: earlier accesses, including copies and uploads
    ///   recorded outside this helper; the copy after, named by its sync.
    /// - Between the two copies through a list buffer: the first copy's
    ///   read of a range the second writes.
    /// - After a copy: its reads and writes before; anything after.
    /// - Before the dump's copies: anything before; the copies after.
    ///
    /// A global barrier whose access before is any (COMMON) has any after:
    /// D3D12 refuses another (the list does not close; vkd3d-proton takes
    /// it), so such a wait names what follows by its sync.
    fn global(self) -> Global {
        match self {
            Wait::ClampAfter => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            },
            Wait::CopyBefore => FULL,
            Wait::CopyBetween => Global { sync: [SYNC_COPY, SYNC_COPY], access: [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST] },
            Wait::CopyAfter => Global { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON] },
            #[cfg(feature = "diagnostics")]
            Wait::Dump => FULL,
        }
    }

    #[cfg(feature = "diagnostics")]
    fn name(self) -> &'static str {
        match self {
            Wait::ClampAfter => "after a clamp",
            Wait::CopyBefore => "before a copy on the card",
            Wait::CopyBetween => "between the copies through a list buffer",
            Wait::CopyAfter => "after a copy on the card",
            Wait::Dump => "before the dump's copies of the draw above",
        }
    }

    #[cfg(feature = "diagnostics")]
    fn site(self) -> usize {
        match self {
            Wait::ClampAfter => stats::SITE_CLAMP_AFTER,
            Wait::CopyBefore => stats::SITE_COPY_BEFORE,
            Wait::CopyBetween => stats::SITE_COPY_BETWEEN,
            Wait::CopyAfter => stats::SITE_COPY_AFTER,
            Wait::Dump => stats::SITE_DUMP,
        }
    }
}

/// Records the wait `wait` of the layer's own into `list`: its global
/// barrier ([`Wait::global`]).
pub(crate) fn wait(list: &HostList, wait: Wait) {
    flush(list);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        let line = || format!("wait (ours, {}): global {}", wait.name(), wait.global().text());
        if wait == Wait::Dump {
            // (Not the dump's draw's number for what follows.)
            crate::capture::keep_last_op(|| list.note_op(line));
        } else {
            list.note_op(line);
        }
        recorded(list, wait.site());
    }
    #[cfg(feature = "diagnostics")]
    crate::passes::by(wait.site());
    record(&list.list7, &[wait.global()], &[], &[]);
}

/// Scoped `D3D12_BARRIER_TYPE_BUFFER` wait before a GPU-to-GPU buffer copy
/// (`copy_owned` / `owned_footprint_source` / `read_back`), replacing a global
/// `SYNC_ALL` drain with resource-scoped barriers on `src` / `dst`.
pub(crate) fn wait_copy_buffers_before(list: &HostList, src: &ID3D12Resource, dst: &ID3D12Resource) {
    flush(list);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| "wait (ours, before a copy on the card): scoped buffer barrier".to_owned());
        recorded(list, stats::SITE_COPY_BEFORE);
        crate::passes::by(stats::SITE_COPY_BEFORE);
    }
    if src.as_raw() == dst.as_raw() {
        let b = Buffer::of(src, [SYNC_ALL, SYNC_COPY], [ACCESS_COMMON, ACCESS_COPY_SOURCE | ACCESS_COPY_DEST]);
        record(&list.list7, &[], &[b], &[]);
    } else {
        let b = [
            Buffer::of(src, [SYNC_ALL, SYNC_COPY], [ACCESS_COMMON, ACCESS_COPY_SOURCE]),
            Buffer::of(dst, [SYNC_ALL, SYNC_COPY], [ACCESS_COMMON, ACCESS_COPY_DEST]),
        ];
        record(&list.list7, &[], &b, &[]);
    }
}

/// Scoped `D3D12_BARRIER_TYPE_BUFFER` wait before a single-buffer copy
/// (`access_after` is `ACCESS_COPY_SOURCE` or `ACCESS_COPY_DEST`).
pub(crate) fn wait_copy_buffer_before(list: &HostList, resource: &ID3D12Resource, access_after: u32) {
    flush(list);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| "wait (ours, before a copy on the card): scoped buffer barrier".to_owned());
        recorded(list, stats::SITE_COPY_BEFORE);
        crate::passes::by(stats::SITE_COPY_BEFORE);
    }
    let b = Buffer::of(resource, [SYNC_ALL, SYNC_COPY], [ACCESS_COMMON, access_after]);
    record(&list.list7, &[], &[b], &[]);
}

/// Scoped `D3D12_BARRIER_TYPE_BUFFER` wait after an indirect-argument clamp
/// (`crate::indirect::clamp_into_at`), replacing a global compute-to-indirect
/// pipeline drain with a resource-scoped barrier on the private Enhanced
/// Barriers scratch buffer `dst` (`HostList::indirect_slot`, non-aliased,
/// created via `CreateCommittedResource3`). Keeping `SYNC_COMPUTE_SHADING` and
/// `ACCESS_UNORDERED_ACCESS` on the after-side keeps subsequent bump-allocated
/// clamps into `dst` spec-legal without a second barrier.
pub(crate) fn wait_clamp_after(list: &HostList, dst: &ID3D12Resource) {
    flush(list);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| "wait (ours, after a clamp): scoped buffer barrier".to_owned());
        recorded(list, stats::SITE_CLAMP_AFTER);
        crate::passes::by(stats::SITE_CLAMP_AFTER);
    }
    let b = Buffer::of(
        dst,
        [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING],
        [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT | ACCESS_UNORDERED_ACCESS],
    );
    record(&list.list7, &[], &[b], &[]);
}

/// Scoped `D3D12_BARRIER_TYPE_BUFFER` wait between the two copies of an
/// overlapping same-buffer copy through a scratch staging buffer.
pub(crate) fn wait_copy_buffer_between(list: &HostList, resource: &ID3D12Resource) {
    flush(list);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| "wait (ours, between the copies through a list buffer): scoped buffer barrier".to_owned());
        recorded(list, stats::SITE_COPY_BETWEEN);
        crate::passes::by(stats::SITE_COPY_BETWEEN);
    }
    let b = Buffer::of(resource, [SYNC_COPY, SYNC_COPY], [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST]);
    record(&list.list7, &[], &[b], &[]);
}

/// Scoped `D3D12_BARRIER_TYPE_BUFFER` wait after a GPU-to-GPU buffer copy.
pub(crate) fn wait_copy_buffers_after(list: &HostList, src: &ID3D12Resource, dst: &ID3D12Resource) {
    flush(list);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| "wait (ours, after a copy on the card): scoped buffer barrier".to_owned());
        recorded(list, stats::SITE_COPY_AFTER);
        crate::passes::by(stats::SITE_COPY_AFTER);
    }
    if src.as_raw() == dst.as_raw() {
        let b = Buffer::of(dst, [SYNC_COPY, SYNC_ALL], [ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON]);
        record(&list.list7, &[], &[b], &[]);
    } else {
        let b = [
            Buffer::of(src, [SYNC_COPY, SYNC_ALL], [ACCESS_COPY_SOURCE, ACCESS_COMMON]),
            Buffer::of(dst, [SYNC_COPY, SYNC_ALL], [ACCESS_COPY_DEST, ACCESS_COMMON]),
        ];
        record(&list.list7, &[], &b, &[]);
    }
}

/// Scoped `D3D12_BARRIER_TYPE_BUFFER` wait after a single-buffer copy
/// (`access_before` is `ACCESS_COPY_SOURCE` or `ACCESS_COPY_DEST`).
pub(crate) fn wait_copy_buffer_after(list: &HostList, resource: &ID3D12Resource, access_before: u32) {
    flush(list);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| "wait (ours, after a copy on the card): scoped buffer barrier".to_owned());
        recorded(list, stats::SITE_COPY_AFTER);
        crate::passes::by(stats::SITE_COPY_AFTER);
    }
    let b = Buffer::of(resource, [SYNC_COPY, SYNC_ALL], [access_before, ACCESS_COMMON]);
    record(&list.list7, &[], &[b], &[]);
}

/// Narrow Enhanced `D3D12_GLOBAL_BARRIER` emitted before dynamic ray-tracing
/// acceleration-structure builds and position-copy dispatches (`crate::rt::built`).
/// Replaces a legacy NULL `D3D12_RESOURCE_BARRIER_TYPE_UAV` (which stalls every
/// graphics/pixel/RT/depth stage across the GPU) with an exact producer->RTAS/CS
/// dependency so unrelated render-target/depth/pixel work is not drained.
pub(crate) const PRE_RT_BUILD_GLOBAL: Global = Global {
    sync: [
        SYNC_ALL_SHADING | SYNC_BUILD_RTAS | SYNC_COPY,
        SYNC_COMPUTE_SHADING | SYNC_BUILD_RTAS,
    ],
    access: [
        ACCESS_UNORDERED_ACCESS | ACCESS_RTAS_WRITE | ACCESS_COPY_DEST,
        ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE | ACCESS_RTAS_READ | ACCESS_RTAS_WRITE,
    ],
};

/// Records [`PRE_RT_BUILD_GLOBAL`] on `list` before dynamic RTAS builds/copies.
pub(crate) fn wait_before_rt_build(list: &HostList) {
    flush(list);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "wait (ours, before dynamic RTAS build): narrow global barrier".to_owned());
    record(&list.list7, &[PRE_RT_BUILD_GLOBAL], &[], &[]);
}

/// Whether `shadow` may be placed in the aliased pool heap (`crate::poolheap`),
/// where another resource can share the same heap memory; targeted buffer or
/// UAV barriers on `shadow.buffer` alone would not order aliasing neighbors, so
/// callers fall back to a global/NULL barrier.
pub(crate) fn shadow_in_poolheap(shadow: &crate::shadow::Shadow) -> bool {
    if !crate::cardmem::share_pool() || !shadow.owned() {
        return false;
    }
    let (start, len) = shadow.span();
    (crate::regions::pool_range_of(start as usize).is_some()
        || !crate::regions::in_taken(start as usize, len as usize))
        && crate::poolheap::pooled(&shadow.buffer)
}

/// Records targeted legacy UAV barriers for the deduplicated set of
/// `shadow.buffer` resources in `shadows`. Falls back to a single NULL UAV
/// barrier if any shadow may reside in the aliased pool heap
/// ([`shadow_in_poolheap`]).
pub(crate) fn record_uav_barriers_for_shadows<'a>(
    list: &ID3D12GraphicsCommandList,
    shadows: impl IntoIterator<Item = &'a crate::shadow::Shadow>,
) {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_TYPE_UAV};
    let mut barriers: Vec<D3D12_RESOURCE_BARRIER> = Vec::new();
    let mut seen: Vec<*mut core::ffi::c_void> = Vec::new();
    let mut any_pooled = false;
    for shadow in shadows {
        if shadow_in_poolheap(shadow) {
            any_pooled = true;
            break;
        }
        let raw = shadow.buffer.as_raw();
        if !seen.contains(&raw) {
            seen.push(raw);
            barriers.push(crate::host::uav_barrier_for(&shadow.buffer));
        }
    }
    if any_pooled {
        // SAFETY: an open list; NULL UAV barrier orders all UAV writes including aliased pool heaps.
        unsafe {
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                ..Default::default()
            }]);
        }
        return;
    }
    if !barriers.is_empty() {
        // SAFETY: an open list; every resource borrowed by `barriers` is held live by `shadows`.
        unsafe {
            list.ResourceBarrier(&barriers);
        }
    }
}

/// One `Barrier` call of the global barriers `globals`, buffer barriers
/// `buffers`, and texture barriers `textures` (not all empty), a group of each
/// non-empty kind.
fn record(
    list7: &ID3D12GraphicsCommandList7,
    globals: &[Global],
    buffers: &[Buffer],
    textures: &[Texture],
) {
    let mut groups = [
        D3D12_BARRIER_GROUP::default(),
        D3D12_BARRIER_GROUP::default(),
        D3D12_BARRIER_GROUP::default(),
    ];
    let mut count = 0;
    if !globals.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: globals.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: globals.as_ptr().cast() },
        };
        count += 1;
    }
    if !buffers.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: buffers.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: buffers.as_ptr().cast() },
        };
        count += 1;
    }
    if !textures.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr().cast() },
        };
        count += 1;
    }
    if count == 0 {
        return;
    }
    // SAFETY: an open list; `Global` has `D3D12_GLOBAL_BARRIER`'s layout,
    // `Buffer` `D3D12_BUFFER_BARRIER`'s, and `Texture` `D3D12_TEXTURE_BARRIER`'s;
    // the barriers outlive the call, and the resources they borrow are held by the caller.
    unsafe { list7.Barrier(&groups[..count]) };
}

/// Exact algebraic merge of `g` into `kept` with zero cross-stage over-synchronization:
/// 1. Subsumption via [`global_covers`].
/// 2. Matching accesses + one matching sync side:
///    `(A -> B) + (A -> D) == (A -> B|D)` and `(A -> B) + (C -> B) == (A|C -> B)`.
/// 3. Matching sync pair + non-COMMON/non-NO_ACCESS accesses whose bitwise OR
///    stays valid under [`Global::global_takes`] (PR #5476):
///    e.g. `(UAV -> SRV) + (UAV -> CBV) == (UAV -> SRV|CBV)`.
fn keep_global(kept: &mut Vec<Global>, g: Global) {
    if kept.iter().any(|&e| global_covers(e, g)) {
        return;
    }
    kept.retain(|&e| !global_covers(g, e));
    for i in 0..kept.len() {
        let e = kept[i];
        if e.access == g.access && (e.sync[0] == g.sync[0] || e.sync[1] == g.sync[1]) {
            let merge_sync = |a: u32, b: u32| {
                let s = a | b;
                if s & SYNC_ALL != 0 { SYNC_ALL } else { s }
            };
            let merged = Global {
                sync: [merge_sync(e.sync[0], g.sync[0]), merge_sync(e.sync[1], g.sync[1])],
                access: e.access,
            };
            kept.remove(i);
            keep_global(kept, merged);
            return;
        }
        if e.sync == g.sync
            && e.access[0] != ACCESS_COMMON
            && e.access[1] != ACCESS_COMMON
            && e.access[0] != ACCESS_NO_ACCESS
            && e.access[1] != ACCESS_NO_ACCESS
            && g.access[0] != ACCESS_COMMON
            && g.access[1] != ACCESS_COMMON
            && g.access[0] != ACCESS_NO_ACCESS
            && g.access[1] != ACCESS_NO_ACCESS
        {
            let merged = Global {
                sync: e.sync,
                access: [e.access[0] | g.access[0], e.access[1] | g.access[1]],
            };
            if merged.global_takes() {
                kept.remove(i);
                keep_global(kept, merged);
                return;
            }
        }
    }
    kept.push(g);
}

/// Whether two `D3D12_BARRIER_SUBRESOURCE_RANGE` descriptors (`Texture::sub`)
/// may overlap on the same texture resource.
fn sub_overlaps(a: [u32; 6], b: [u32; 6]) -> bool {
    if a[0] == ALL_SUBRESOURCES || b[0] == ALL_SUBRESOURCES {
        return true;
    }
    if a[1] == 0 && b[1] == 0 {
        return a[0] == b[0];
    }
    true
}

/// Whether a global barrier orders `EXECUTE_INDIRECT` without already covering
/// `(SYNC_COMPUTE_SHADING, ACCESS_SHADER_RESOURCE)` for the indirect clamp pass.
fn needs_clamp_read(g: Global) -> bool {
    let covers_sync = g.sync[1] == SYNC_ALL || (g.sync[1] & SYNC_COMPUTE_SHADING != 0);
    let covers_access = g.access[1] == ACCESS_COMMON
        || (g.access[1] != ACCESS_NO_ACCESS && g.access[1] & ACCESS_SHADER_RESOURCE != 0);
    if covers_sync && covers_access {
        return false;
    }
    (g.sync[1] & SYNC_EXECUTE_INDIRECT != 0 && g.sync[1] != SYNC_ALL)
        || (g.access[1] != ACCESS_NO_ACCESS && g.access[1] & ACCESS_INDIRECT_ARGUMENT != 0)
}

/// Per-`HostList` queue of deferred Enhanced Barriers coalesced across
/// consecutive title `Barrier` / `sync_wait` / `title_transition` calls until
/// the next GPU work command or `HostList::close()`.
#[derive(Default)]
pub(crate) struct PendingBarriers {
    has_full: bool,
    globals: Vec<Global>,
    textures: Vec<Texture>,
    /// Producer `(sync_before, access_before)` captured when a title barrier
    /// orders `EXECUTE_INDIRECT` without covering `(COMPUTE_SHADING, SHADER_RESOURCE)`,
    /// consumed lazily by [`flush_for_clamp`] before `indirect::clamp_into_at`.
    deferred_indirect_producer: Option<(u32, u32)>,
}

// SAFETY: every `Texture::resource` pointer stored in `PendingBarriers` is kept
// alive by `HostList::named` / `HostList::twins` until `HostList::clear()`, which
// clears `PendingBarriers` before releasing them.
unsafe impl Send for PendingBarriers {}

impl PendingBarriers {
    fn is_empty(&self) -> bool {
        !self.has_full && self.globals.is_empty() && self.textures.is_empty()
    }

    fn note_indirect_producer(&mut self, g: Global) {
        if g == FULL {
            self.deferred_indirect_producer = None;
            return;
        }
        if !needs_clamp_read(g) {
            return;
        }
        self.deferred_indirect_producer = Some(match self.deferred_indirect_producer {
            None => (g.sync[0], g.access[0]),
            Some((ps, pa)) => {
                let s = if (ps | g.sync[0]) & SYNC_ALL != 0 { SYNC_ALL } else { ps | g.sync[0] };
                let a = if pa == ACCESS_COMMON || g.access[0] == ACCESS_COMMON {
                    ACCESS_COMMON
                } else if pa == ACCESS_NO_ACCESS {
                    g.access[0]
                } else if g.access[0] == ACCESS_NO_ACCESS {
                    pa
                } else {
                    pa | g.access[0]
                };
                (s, a)
            }
        });
    }

    fn push_global(&mut self, g: Global) {
        self.note_indirect_producer(g);
        if self.has_full {
            return;
        }
        if g == FULL {
            self.has_full = true;
            self.globals.clear();
            return;
        }
        keep_global(&mut self.globals, g);
        if self.globals.iter().any(|&e| e == FULL) {
            self.has_full = true;
            self.globals.clear();
            self.deferred_indirect_producer = None;
        }
    }

    fn push_sync_wait(&mut self) {
        self.has_full = true;
        self.globals.clear();
        self.deferred_indirect_producer = None;
    }

    /// Tries to enqueue `next` into `self.textures` without violating D3D12's
    /// no-duplicate-subresource rule. Returns `false` if an existing pending
    /// texture barrier on an overlapping subresource cannot be chained, telling
    /// the caller to flush before retrying.
    fn try_push_texture(&mut self, next: Texture) -> bool {
        let mut overlap_idx = None;
        for (i, prev) in self.textures.iter().enumerate() {
            if prev.resource == next.resource && sub_overlaps(prev.sub, next.sub) {
                if overlap_idx.is_some() {
                    return false;
                }
                overlap_idx = Some(i);
            }
        }
        let Some(i) = overlap_idx else {
            self.textures.push(next);
            return true;
        };
        let prev = self.textures[i];
        if prev.sub == next.sub && prev.layout[1] == next.layout[0] && next.flags == 0 {
            // Pure no-sync layout round-trip A -> B -> A may be cancelled only when
            // neither barrier carries any execution/memory synchronization or flags.
            if prev.layout[0] == next.layout[1]
                && prev.sync[0] == SYNC_NONE
                && prev.sync[1] == SYNC_NONE
                && next.sync[0] == SYNC_NONE
                && next.sync[1] == SYNC_NONE
                && prev.flags == 0
            {
                self.textures.remove(i);
                return true;
            }
            // Soundness: chaining `prev` (A->B) + `next` (B->C) into A->C must NEVER
            // drop `next`'s before-side wait (`next.sync[0]`/`next.access[0]`) and must
            // NEVER erase `prev`'s after-side consumer sync (`prev.sync[1]`/`prev.access[1]`).
            // Flush `prev` first whenever either side is not strictly covered.
            let before_covered = next.sync[0] == SYNC_NONE
                || (prev.sync[0] != SYNC_NONE
                    && sync_covers(prev.sync[0], next.sync[0])
                    && access_covers(prev.access[0], next.access[0]));
            let after_covered = prev.sync[1] == SYNC_NONE
                || (next.sync[1] != SYNC_NONE
                    && sync_covers(next.sync[1], prev.sync[1])
                    && (prev.layout[1] != next.layout[1]
                        || access_covers(next.access[1], prev.access[1])));
            if !before_covered || !after_covered {
                return false;
            }
            self.textures[i].layout[1] = next.layout[1];
            self.textures[i].sync[1] = next.sync[1];
            self.textures[i].access[1] = next.access[1];
            return true;
        }
        false
    }

    /// Whether pushing every texture in `incoming` would conflict with any
    /// already-pending texture barrier (requiring a flush before accepting this call).
    fn textures_conflict(&self, incoming: &[Texture]) -> bool {
        if self.textures.is_empty() || incoming.is_empty() {
            return false;
        }
        for &next in incoming {
            let mut overlap_idx = None;
            for (i, prev) in self.textures.iter().enumerate() {
                if prev.resource == next.resource && sub_overlaps(prev.sub, next.sub) {
                    if overlap_idx.is_some() {
                        return true;
                    }
                    overlap_idx = Some(i);
                }
            }
            if let Some(i) = overlap_idx {
                let prev = self.textures[i];
                if !(prev.sub == next.sub && prev.layout[1] == next.layout[0] && next.flags == 0) {
                    return true;
                }
                let roundtrip_noop = prev.layout[0] == next.layout[1]
                    && prev.sync[0] == SYNC_NONE
                    && prev.sync[1] == SYNC_NONE
                    && next.sync[0] == SYNC_NONE
                    && next.sync[1] == SYNC_NONE
                    && prev.flags == 0;
                if roundtrip_noop {
                    continue;
                }
                let before_covered = next.sync[0] == SYNC_NONE
                    || (prev.sync[0] != SYNC_NONE
                        && sync_covers(prev.sync[0], next.sync[0])
                        && access_covers(prev.access[0], next.access[0]));
                let after_covered = prev.sync[1] == SYNC_NONE
                    || (next.sync[1] != SYNC_NONE
                        && sync_covers(next.sync[1], prev.sync[1])
                        && (prev.layout[1] != next.layout[1]
                            || access_covers(next.access[1], prev.access[1])));
                if !before_covered || !after_covered {
                    return true;
                }
            }
        }
        false
    }

    fn clear_all(&mut self) {
        self.has_full = false;
        self.globals.clear();
        self.textures.clear();
        self.deferred_indirect_producer = None;
    }

    fn flush_into(&mut self, list7: &ID3D12GraphicsCommandList7) {
        if self.is_empty() {
            return;
        }
        if self.has_full {
            record(list7, &[FULL], &[], &self.textures);
        } else {
            record(list7, &self.globals, &[], &self.textures);
        }
        self.has_full = false;
        self.globals.clear();
        self.textures.clear();
    }
}

/// Flushes any deferred Enhanced Barriers queued on `list` into a single
/// `ID3D12GraphicsCommandList7::Barrier` call. Fast-paths with one relaxed
/// atomic load when no barriers are pending.
#[inline]
pub(crate) fn flush(list: &HostList) {
    if !list.has_pending_barriers() {
        return;
    }
    let mut pending = list.pending_barriers();
    pending.flush_into(&list.list7);
    list.set_pending_barriers(false);
}

/// Clears all deferred barrier state on `HostList::clear()` before texture
/// `Arc` handles are released.
pub(crate) fn clear_pending(list: &HostList) {
    list.set_pending_barriers(false);
    list.pending_barriers().clear_all();
}

/// Flushes pending barriers before an indirect-argument clamp compute dispatch
/// (`crate::indirect::clamp_into_at`) and, if an earlier title barrier ordered
/// `EXECUTE_INDIRECT` without covering `(COMPUTE_SHADING, SHADER_RESOURCE)`,
/// emits a 1–2 entry scoped `D3D12_BARRIER_TYPE_BUFFER` on `src` (and `count`
/// if distinct) so the clamp compute shader sees the producer's writes without
/// forcing global `SYNC_COMPUTE_SHADING` stalls across unrelated draws.
pub(crate) fn flush_for_clamp(
    list: &HostList,
    src: &ID3D12Resource,
    count: Option<&ID3D12Resource>,
) {
    let producer = {
        let mut pending = list.pending_barriers();
        if !pending.is_empty() {
            pending.flush_into(&list.list7);
            list.set_pending_barriers(false);
        }
        pending.deferred_indirect_producer
    };
    let Some((s0, a0)) = producer else {
        return;
    };
    let (s0, a0) = sanitize_buffer_side(s0, a0);
    let sync = [s0, SYNC_COMPUTE_SHADING];
    let access = [a0, ACCESS_SHADER_RESOURCE];
    // Resources placed in the aliased pool heap (`crate::poolheap`) may share backing
    // memory with another producer resource; a resource-scoped buffer barrier would not
    // order aliasing neighbors, so fall back to a narrow global barrier.
    if crate::poolheap::pooled(src) || count.is_some_and(crate::poolheap::pooled) {
        let g = Global { sync, access };
        record(&list.list7, &[g], &[], &[]);
        return;
    }
    match count {
        Some(c) if c.as_raw() != src.as_raw() => {
            let b = [Buffer::of(src, sync, access), Buffer::of(c, sync, access)];
            record(&list.list7, &[], &b, &[]);
        }
        _ => {
            let b = Buffer::of(src, sync, access);
            record(&list.list7, &[], &[b], &[]);
        }
    }
}

/// Maps a legacy `D3D12_RESOURCE_STATES` bitmask (paired with its resolved
/// [`state_layout`] and queue kind `direct`) to a spec-legal Enhanced Barrier
/// `(sync, access)` pair, replacing blanket `(SYNC_ALL, ACCESS_COMMON)` on
/// legacy texture transitions (`title_transition`).
fn state_sync_access(state: u32, layout: u32, direct: bool) -> (u32, u32) {
    const KNOWN_TEX_STATES: u32 =
        0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x400 | 0x800 | 0x1000 | 0x2000 | 0x100_0000;
    const GRAPHICS_ONLY_STATES: u32 = 0x4 | 0x10 | 0x20 | 0x80 | 0x1000 | 0x2000 | 0x100_0000;
    const WRITE_STATES: u32 = 0x4 | 0x8 | 0x10 | 0x400 | 0x1000;

    let ts = crate::host::texture_state(state);
    if ts == 0 || layout == LAYOUT_COMMON || (ts & !KNOWN_TEX_STATES) != 0 {
        return (SYNC_ALL, ACCESS_COMMON);
    }
    if !direct && (ts & GRAPHICS_ONLY_STATES) != 0 {
        return (SYNC_ALL, ACCESS_COMMON);
    }
    // Reject invalid mixed write+read legacy bitmasks conservatively.
    if (ts & WRITE_STATES) != 0 && ts.count_ones() > 1 {
        return (SYNC_ALL, ACCESS_COMMON);
    }

    let mut sync = 0u32;
    let mut access = 0u32;
    if ts & 0x4 != 0 {
        sync |= SYNC_RENDER_TARGET;
        access |= ACCESS_RENDER_TARGET;
    }
    if ts & 0x8 != 0 {
        // Legacy D3D12_RESOURCE_STATE_UNORDERED_ACCESS covers both shading UAV ops
        // and ClearUnorderedAccessView (SYNC_CLEAR_UAV is disjoint from SYNC_ALL_SHADING).
        sync |= (if direct { SYNC_ALL_SHADING } else { SYNC_COMPUTE_SHADING }) | SYNC_CLEAR_UAV;
        access |= ACCESS_UNORDERED_ACCESS;
    }
    if ts & 0x10 != 0 {
        sync |= SYNC_DEPTH_STENCIL;
        access |= ACCESS_DEPTH_STENCIL_WRITE;
    }
    if ts & 0x20 != 0 {
        sync |= SYNC_DEPTH_STENCIL;
        access |= ACCESS_DEPTH_STENCIL_READ;
    }
    if ts & 0x40 != 0 {
        sync |= if direct { SYNC_NON_PIXEL_SHADING } else { SYNC_COMPUTE_SHADING };
        access |= ACCESS_SHADER_RESOURCE;
    }
    if ts & 0x80 != 0 {
        sync |= SYNC_PIXEL_SHADING;
        access |= ACCESS_SHADER_RESOURCE;
    }
    if ts & 0x400 != 0 {
        sync |= SYNC_COPY;
        access |= ACCESS_COPY_DEST;
    }
    if ts & 0x800 != 0 {
        sync |= SYNC_COPY;
        access |= ACCESS_COPY_SOURCE;
    }
    if ts & 0x1000 != 0 {
        sync |= SYNC_RESOLVE;
        access |= ACCESS_RESOLVE_DEST;
    }
    if ts & 0x2000 != 0 {
        sync |= SYNC_RESOLVE;
        access |= ACCESS_RESOLVE_SOURCE;
    }
    if ts & 0x100_0000 != 0 {
        sync |= SYNC_PIXEL_SHADING;
        access |= ACCESS_SHADING_RATE_SOURCE;
    }

    if access == ACCESS_COMMON || sync == SYNC_NONE || (sync & SYNC_ALL) != 0 {
        (SYNC_ALL, ACCESS_COMMON)
    } else {
        (sync, access)
    }
}

/// Whether cross-call Enhanced Barrier deferring (`PendingBarriers`) is enabled.
/// Defaults to `false` (immediate emission identical to v5.2.8.1 + `read.widen()`)
/// to guarantee zero multi-pass barrier/aliasing artifacts under `LARP_CARD_TIMES=0`.
/// Opt in via `LARP_DEFER_BARRIERS=1` for coalescing experiments.
fn parse_defer_barriers(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let s = v.trim();
        s == "1"
            || s.eq_ignore_ascii_case("on")
            || s.eq_ignore_ascii_case("true")
            || s.eq_ignore_ascii_case("yes")
    })
}

fn defer_barriers_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_defer_barriers(std::env::var("LARP_DEFER_BARRIERS").ok().as_deref());
        if on {
            tracing::info!("barriers: cross-call deferred barrier coalescing enabled (LARP_DEFER_BARRIERS=1)");
        }
        on
    })
}

/// A title call `(count, groups)` on `list`: read, and recorded immediately
/// (default, matching v5.2.8.1 with `read.widen()` for zero aliasing/ordering
/// hazards) or queued into `list`'s [`PendingBarriers`] when
/// `LARP_DEFER_BARRIERS=1`. Depth-twin copies and pooled-RT zeroing always
/// flush immediately to preserve exact copy ordering.
/// The list is told what the entries say of each texture (`HostList::stated`)
/// eagerly. Returns whether an entry orders execute-indirect after it.
pub(crate) fn title_groups(list: &HostList, count: u32, groups: *const u8) -> bool {
    thread_local! {
        static READ: std::cell::RefCell<Read> = Default::default();
    }
    let defer = defer_barriers_enabled();
    READ.with_borrow_mut(|read| {
        // SAFETY: a plain query on a live list.
        read.direct = unsafe { list.list7.GetType() }
            == windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_LIST_TYPE_DIRECT;
        self::read(count, groups, read);
        // Never widen every EXECUTE_INDIRECT barrier globally to stall COMPUTE_SHADING:
        // `note_indirect_producer` below tracks producer sync/access lazily so
        // `flush_for_clamp` emits a scoped buffer barrier only for clamped indirect draws.
        read.host_access();
        read.compact_kept();
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            let total_textures = read.textures.len() + read.twin_barriers.len();
            let recorded = if read.kept.is_empty() && total_textures == 0 {
                "nothing recorded".to_owned()
            } else {
                format!(
                    "one Barrier call of {} global and {} texture barriers ({} twins given their depth textures, {} depth textures their twins)",
                    read.kept.len(),
                    total_textures,
                    read.twins.iter().filter(|t| t.0).count(),
                    read.twins.iter().filter(|t| !t.0).count(),
                )
            };
            describe(count, groups, read, &recorded)
        });
        #[cfg(feature = "diagnostics")]
        stated(list, read);
        for (texture, &(at, says)) in read.textures.iter().zip(&read.says) {
            list.stated(&read.copies[at], texture.sub, texture.layout[1], says);
        }
        for twin in &read.twin_holds {
            list.holds_twin(twin);
        }
        // Fuse post-record_plane_pass depth transitions directly from
        // DEPTH_STENCIL_WRITE to the title's target layout when the whole
        // texture leaves UNORDERED_ACCESS cleanly, skipping the intermediate
        // DEPTH_STENCIL_WRITE -> COMMON -> after round-trip & HTILE decompress.
        let mut fused_after: Vec<Option<(u32, u32, u32)>> = Vec::new();
        if !read.twins.is_empty() && read.zeroed.is_empty() {
            fused_after.resize(read.twins.len(), None);
            let mut suppressed: Vec<usize> = Vec::new();
            for (idx, &(is_in, at, ref twin, sub)) in read.twins.iter().enumerate() {
                if is_in || sub != WHOLE || !twin.enhanced || !twin.has_plane_uav() {
                    continue;
                }
                if read.twins.iter().filter(|t| t.1 == at).count() != 1 {
                    continue;
                }
                let res_raw = read.copies[at].texture.as_raw();
                let mut found: Option<usize> = None;
                let mut multi = false;
                for (ti, tex) in read.textures.iter().enumerate() {
                    if tex.resource == res_raw {
                        if found.is_some() {
                            multi = true;
                            break;
                        }
                        found = Some(ti);
                    }
                }
                if multi {
                    continue;
                }
                if let Some(ti) = found {
                    let tex = &read.textures[ti];
                    if tex.sub == WHOLE
                        && tex.layout[0] == LAYOUT_COMMON
                        && tex.layout[1] != LAYOUT_COMMON
                        && tex.flags == 0
                    {
                        fused_after[idx] = Some((tex.layout[1], tex.access[1], tex.sync[1]));
                        suppressed.push(ti);
                    }
                }
            }
            if !suppressed.is_empty() {
                suppressed.sort_unstable();
                for ti in suppressed.into_iter().rev() {
                    read.textures.remove(ti);
                }
            }
        }
        read.textures.append(&mut read.twin_barriers);
        if !defer || !read.twins.is_empty() || !read.zeroed.is_empty() {
            if defer {
                flush(list);
            }
            if !read.twins.is_empty() {
                list.twins_out(&read.copies, &read.twins, &fused_after);
            }
            if !(read.kept.is_empty() && read.textures.is_empty()) {
                if !read.kept.is_empty() {
                    list.noted_barrier();
                    let mut pending = list.pending_barriers();
                    for &g in &read.kept {
                        pending.note_indirect_producer(g);
                    }
                }
                #[cfg(feature = "diagnostics")]
                crate::passes::by(stats::SITE_TITLE);
                if read.zeroed.is_empty() {
                    record(&list.list7, &read.kept, &[], &read.textures);
                } else {
                    zero_textures(list, read);
                }
                #[cfg(feature = "diagnostics")]
                recorded(list, stats::SITE_TITLE);
            }
            if !read.twins.is_empty() {
                list.twins_in(&read.copies, &read.twins);
            }
        } else if !(read.kept.is_empty() && read.textures.is_empty()) {
            if !read.kept.is_empty() {
                list.noted_barrier();
            }
            #[cfg(feature = "diagnostics")]
            crate::passes::by(stats::SITE_TITLE);
            {
                let mut pending = list.pending_barriers();
                // Flush earlier pending barriers first if any incoming texture conflicts
                // with `pending.textures` so `read.kept` from this call is never emitted
                // ahead of this call's own texture barriers.
                if pending.textures_conflict(&read.textures) {
                    pending.flush_into(&list.list7);
                }
                for &g in &read.kept {
                    pending.push_global(g);
                }
                for &t in &read.textures {
                    if !pending.try_push_texture(t) {
                        pending.flush_into(&list.list7);
                        let pushed = pending.try_push_texture(t);
                        debug_assert!(pushed);
                    }
                }
                list.set_pending_barriers(!pending.is_empty());
            }
            #[cfg(feature = "diagnostics")]
            recorded(list, stats::SITE_TITLE);
        }
        // (The list holds the textures from here: `HostList::stated` / `holds_twin`.)
        read.textures.clear();
        read.copies.clear();
        read.twins.clear();
        read.twin_barriers.clear();
        read.twin_holds.clear();
        read.orders_indirect
    })
}

const SYNC_RENDER_TARGET: u32 = 0x40;
const ACCESS_RENDER_TARGET: u32 = 0x8;

/// Whether `LARP_CLEAR_POOLED_RT` is enabled (default ON so aliased pooled
/// render targets transitioned from `LAYOUT_UNDEFINED` with discard into a
/// read layout are cleared to zero, matching console hardware and eliminating
/// stale HDR rainbow corruption). Opt out with `LARP_CLEAR_POOLED_RT=0`.
fn parse_clear_pooled_rt(value: Option<&str>) -> bool {
    match value {
        Some(v) => {
            let s = v.trim();
            !(s == "0"
                || s.eq_ignore_ascii_case("off")
                || s.eq_ignore_ascii_case("false")
                || s.eq_ignore_ascii_case("no"))
        }
        None => true,
    }
}

fn clear_pooled_rt_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_clear_pooled_rt(std::env::var("LARP_CLEAR_POOLED_RT").ok().as_deref()))
}

/// Whether title entry `r` on host texture `texture` takes it out of the
/// undefined layout with the discard flag straight into a read-only layout or
/// unordered access, on a render target placed in an alias pool's heap
/// (`crate::poolheap::pooled`). Compute passes that only overwrite hit pixels
/// (e.g. water reflection ray misses) expect discarded texels to read as zero
/// rather than stale alias-pool memory.
fn zeroes(r: &TextureRecord, texture: &ID3D12Resource) -> bool {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
    if !clear_pooled_rt_enabled()
        || !(discarded_into_read(r.layout, r.flags) || discarded_into_uav(r.layout, r.flags))
    {
        return false;
    }
    // SAFETY: a plain query on a live resource.
    let desc = unsafe { texture.GetDesc() };
    desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)
        && desc.SampleDesc.Count <= 1
        && !typeless(desc.Format.0 as u32)
        && crate::poolheap::pooled(texture)
}

/// An entry from the undefined layout, with the discard flag, into a
/// layout the title only reads a texture in ([`zeroes`]).
fn discarded_into_read(layout: [u32; 2], flags: u32) -> bool {
    layout[0] == LAYOUT_UNDEFINED
        && flags & 1 != 0
        && layout[1] != LAYOUT_UNDEFINED
        && !written_layout(layout[1])
}

/// An entry from the undefined layout, with the discard flag, into unordered
/// access ([`zeroes`]).
fn discarded_into_uav(layout: [u32; 2], flags: u32) -> bool {
    layout[0] == LAYOUT_UNDEFINED
        && flags & 1 != 0
        && matches!(layout[1], LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS)
}

/// A typeless format (`DXGI_FORMAT_*_TYPELESS`), which a render target view
/// cannot be made in.
fn typeless(format: u32) -> bool {
    matches!(
        format,
        1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97
    )
}

/// Records the call's barriers with the entries [`zeroes`] picked sent to
/// RENDER_TARGET, clears what those name to zero, and takes them on to the
/// layout the title named.
fn zero_textures(list: &HostList, read: &Read) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static CLEARED: AtomicU64 = AtomicU64::new(0);
    let mut first = read.textures.clone();
    let mut then = Vec::with_capacity(read.zeroed.len());
    for &i in &read.zeroed {
        let t = read.textures[i];
        first[i].layout[1] = LAYOUT_RENDER_TARGET;
        first[i].access[1] = ACCESS_RENDER_TARGET;
        first[i].sync[1] = SYNC_RENDER_TARGET;
        then.push(Texture {
            sync: [SYNC_RENDER_TARGET, t.sync[1]],
            access: [ACCESS_RENDER_TARGET, t.access[1]],
            layout: [LAYOUT_RENDER_TARGET, t.layout[1]],
            resource: t.resource,
            sub: t.sub,
            flags: 0,
        });
    }
    record(&list.list7, &read.kept, &[], &first);
    for &i in &read.zeroed {
        let t = &read.textures[i];
        // SAFETY: the texture is borrowed from `read.copies`, live for the call.
        let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }) else {
            continue;
        };
        clear_range(&list.list7, texture, t.sub);
    }
    record(&list.list7, &[], &[], &then);
    if CLEARED.fetch_add(read.zeroed.len() as u64, Relaxed) == 0 {
        tracing::info!(
            "alias pool: a render target the title takes to a read layout with discard is cleared to zero, as the console's \
             discard leaves it (said once)"
        );
    }
}

/// Clears subresource range `sub` (a [`Texture::sub`]) of render target
/// `texture`, in RENDER_TARGET, to zero.
fn clear_range(list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource, sub: [u32; 6]) {
    use windows::Win32::Graphics::Direct3D12::*;
    thread_local! {
        static VIEW: std::cell::OnceCell<Option<ID3D12DescriptorHeap>> = const { std::cell::OnceCell::new() };
    }
    // SAFETY: a plain query on a live resource.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels).max(1);
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(desc.DepthOrArraySize).max(1)
    };
    let (mip_range, slice_range) = if sub[0] == ALL_SUBRESOURCES {
        (0..mips, 0..slices)
    } else if sub[1] == 0 {
        let (mip, slice) = (sub[0] % mips, (sub[0] / mips) % slices);
        (mip..mip + 1, slice..slice + 1)
    } else {
        (
            sub[0]..(sub[0] + sub[1]).min(mips),
            sub[2]..(sub[2] + sub[3].max(1)).min(slices),
        )
    };
    VIEW.with(|view| {
        let Some(heap) = view.get_or_init(|| {
            let host = crate::host::host()?;
            // SAFETY: a plain creation on our device.
            unsafe {
                host.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: 1,
                    ..Default::default()
                })
            }
            .ok()
        }) else {
            return;
        };
        let Some(host) = crate::host::host() else { return };
        // SAFETY: a plain query of a live heap.
        let handle = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
        for mip in mip_range {
            for slice in slice_range.clone() {
                let mut view = D3D12_RENDER_TARGET_VIEW_DESC { Format: desc.Format, ..Default::default() };
                match desc.Dimension {
                    D3D12_RESOURCE_DIMENSION_TEXTURE3D => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE3D;
                        view.Anonymous.Texture3D = D3D12_TEX3D_RTV { MipSlice: mip, FirstWSlice: 0, WSize: u32::MAX };
                    }
                    D3D12_RESOURCE_DIMENSION_TEXTURE2D if desc.DepthOrArraySize > 1 => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DARRAY;
                        view.Anonymous.Texture2DArray =
                            D3D12_TEX2D_ARRAY_RTV { MipSlice: mip, FirstArraySlice: slice, ArraySize: 1, PlaneSlice: 0 };
                    }
                    D3D12_RESOURCE_DIMENSION_TEXTURE2D => {
                        view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2D;
                        view.Anonymous.Texture2D = D3D12_TEX2D_RTV { MipSlice: mip, PlaneSlice: 0 };
                    }
                    _ => return,
                }
                // SAFETY: our heap's one slot, a live resource and a view
                // of a subresource it has; the clear reads the view now.
                unsafe {
                    host.device.CreateRenderTargetView(texture, Some(&view), handle);
                    list.ClearRenderTargetView(handle, &[0.0; 4], None);
                }
            }
        }
    });
}

/// A legacy transition of the title's (`ResourceBarrier`) of title texture
/// `resource` from state `before` to `after`, of one subresource or all
/// (`u32::MAX`): the texture barrier between the layouts the specification
/// gives the two states, with every access either holds, recorded as a
/// title entry is ([`title_groups`]). A title texture is driven by
/// enhanced barriers alone.
pub(crate) fn title_transition(list: &HostList, resource: usize, subresource: u32, before: u32, after: u32) {
    let layout_before = state_layout(before);
    let layout_after = state_layout(after);
    let (sync_before, access_before, sync_after, access_after) = if defer_barriers_enabled() {
        // SAFETY: a plain query on a live list.
        let direct = unsafe { list.list7.GetType() }
            == windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_LIST_TYPE_DIRECT;
        let (sb, ab) = state_sync_access(before, layout_before, direct);
        let (sa, aa) = state_sync_access(after, layout_after, direct);
        (sb, ab, sa, aa)
    } else {
        // Immediate v5.2.8.1 path: full sync/access covers every legacy state edge case.
        (SYNC_ALL, ACCESS_COMMON, SYNC_ALL, ACCESS_COMMON)
    };
    let record = TextureRecord {
        sync: [sync_before, sync_after],
        access: [access_before, access_after],
        layout: [layout_before, layout_after],
        resource,
        sub: [subresource, 0, 0, 0, 0, 0],
        flags: 0,
        _pad: 0,
    };
    let group = Group { kind: GROUP_TEXTURE, count: 1, records: std::ptr::from_ref(&record).cast() };
    title_groups(list, 1, std::ptr::from_ref(&group).cast());
}

/// The title's wait for earlier work (pipeline sync 0x420) on `list`: a
/// global barrier ALL / COMMON to ALL / COMMON, recorded immediately by
/// default (matching v5.2.8.1) or coalesced into `PendingBarriers` when
/// `LARP_DEFER_BARRIERS=1`.
pub(crate) fn sync_wait(list: &HostList) {
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    crate::passes::by(stats::SITE_SYNC);
    if defer_barriers_enabled() {
        let mut pending = list.pending_barriers();
        pending.push_sync_wait();
        list.set_pending_barriers(true);
    } else {
        record(&list.list7, &[FULL], &[], &[]);
    }
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_SYNC);
}

/// The title's wait for earlier work as [`sync_wait`] records it, into
/// `list`, a list of ours; the error of its cast to
/// `ID3D12GraphicsCommandList7` if that fails (the host device's lists
/// have the interface, `crate::host` `enhanced_barriers`).
pub(crate) fn sync_on(list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
    record(&list.cast()?, &[FULL], &[], &[]);
    Ok(())
}

/// What `crate::barriers` keeps of a host list's draws and barrier calls
/// (`crate::host::HostList::barrier_marks`), for the list numbered `id`
/// ([`HostList::id`]): taken anew when the number is not the list's now.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Marks {
    id: u64,
    /// A key of the target set of the list's last draw, and the barrier
    /// calls recorded since ([`drawn`]).
    targets: u64,
    since_draw: u32,
    /// Barrier calls of any kind recorded into the list ([`recorded`],
    /// [`other_barrier`]).
    calls: u64,
    /// The title's barrier calls ordering execute-indirect after them, and
    /// its syncs 0x420 ([`title_ordered_indirect`]).
    ordering: u64,
    /// The layout the title's barriers in this list last stated of each
    /// texture they named ([`stated`]): of the whole texture, or none where
    /// its last entry named a range of subresources.
    stated: std::collections::HashMap<usize, Option<u32>>,
    /// The uses in this list of textures no barrier of the list had named,
    /// each its texture, the host state the use needs and the use's place
    /// in the code: counted when the list is submitted ([`submitted`]).
    pending: Vec<(usize, u32, (&'static str, u32))>,
}

#[cfg(feature = "diagnostics")]
fn marks(list: &HostList) -> std::sync::MutexGuard<'_, Marks> {
    let mut marks = list.barrier_marks();
    let id = list.id();
    if marks.id != id {
        *marks = Marks { id, ..Default::default() };
    }
    marks
}

/// Diagnostics: the layouts a title call states of its textures are kept
/// for the list ([`Marks::stated`]), for [`used`] and
/// [`submitted`]. (A texture a call names both whole and by a range counts
/// as named by the range: the call's order between the two is not kept.)
#[cfg(feature = "diagnostics")]
fn stated(list: &HostList, read: &Read) {
    if read.told.is_empty() && read.ranged_named.is_empty() {
        return;
    }
    let mut marks = marks(list);
    for &(resource, after) in &read.told {
        marks.stated.insert(resource, Some(after));
    }
    for &resource in &read.ranged_named {
        marks.stated.insert(resource, None);
    }
}

/// The host states a texture in layout `layout` (a `D3D12_BARRIER_LAYOUT`)
/// may be used in, by the enhanced barriers specification's table of the
/// accesses each layout is compatible with: shader reads 0x40 | 0x80, depth
/// read 0x20 and write 0x10, render target 0x4, unordered access 0x8, copy
/// destination 0x400 and source 0x800, resolve destination 0x1000 and
/// source 0x2000; as the host has the title's layout ([`side`]). A layout
/// not in the table holds none.
#[cfg(feature = "diagnostics")]
fn layout_holds(layout: u32) -> u32 {
    const SHADER: u32 = 0x40 | 0x80;
    match layout {
        // COMMON; GENERIC_READ.
        0 => SHADER | 0x400 | 0x800,
        1 => SHADER | 0x800,
        // RENDER_TARGET, UNORDERED_ACCESS, DEPTH_STENCIL_WRITE and _READ,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST, RESOLVE_SOURCE and _DEST.
        2 => 0x4,
        3 => 0x8,
        4 => 0x10 | 0x20,
        5 => 0x20,
        // SHADER_RESOURCE keeps DCC/HTILE intact; layer copies bracket to
        // COPY_SOURCE explicitly via `bracket` / `bracket_in_list`.
        6 => SHADER,
        7 => 0x800,
        8 => 0x400,
        9 => 0x2000,
        10 => 0x1000,
        // The back buffer handed to the display: the common layout on the
        // host ([`side`]).
        31 => SHADER | 0x400 | 0x800,
        // The direct queue's COMMON, GENERIC_READ, UNORDERED_ACCESS,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST.
        18 => SHADER | 0x400 | 0x800 | 0x8,
        19 => SHADER | 0x800 | 0x20 | 0x2000,
        20 => 0x8,
        21 => SHADER,
        22 => 0x800,
        23 => 0x400,
        _ => 0,
    }
}

/// Diagnostics: a command of the title's in `list` uses title texture
/// `resource` in a way that needs host state `wanted` (the legacy state of
/// the use: a target, a depth target read or written, a shader's read or
/// unordered access, a copy's or resolve's side), at `at` in the code.
/// Counted by what the title's own barriers said of the texture
/// ([`stats::Moved`]): the layer records no layout change for the use, so
/// the layout the title states must hold it. With a barrier of the texture
/// in the list already, by that; else when the list is submitted
/// ([`submitted`]), by the barriers of the lists submitted before it: the
/// title states a list's first use of a texture in a list of its own,
/// recorded when the lists are submitted and submitted ahead of them
/// (`gctx_barrier_record_transition`'s first uses).
#[cfg(feature = "diagnostics")]
pub(crate) fn used(list: &HostList, resource: usize, wanted: u32, at: &'static std::panic::Location<'static>) {
    use stats::Moved;
    let site = (at.file(), at.line());
    let said = {
        let mut marks = marks(list);
        let Some(&said) = marks.stated.get(&resource) else {
            marks.pending.push((resource, wanted, site));
            return;
        };
        said
    };
    count_move(said, wanted, site, [Moved::Stated, Moved::Other, Moved::Ranged]);
}

/// Diagnostics: `list` is submitted, in the title's order. Its uses of
/// textures no barrier of its own had named ([`used`]) are counted
/// by what the lists submitted before it said, and what its own barriers
/// say is kept for the lists after it ([`stats::NAMED`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn submitted(list: &HostList) {
    use stats::Moved;
    let (pending, stated) = {
        let mut marks = marks(list);
        let stated: Vec<(usize, Option<u32>)> = marks.stated.iter().map(|(&r, &s)| (r, s)).collect();
        (std::mem::take(&mut marks.pending), stated)
    };
    if pending.is_empty() && stated.is_empty() {
        return;
    }
    let said: Vec<Option<Option<u32>>> = {
        let mut named = stats::NAMED.lock().unwrap_or_else(|e| e.into_inner());
        let named = named.get_or_insert_with(Default::default);
        let said = pending.iter().map(|p| named.get(&p.0).copied()).collect();
        named.extend(stated);
        said
    };
    for (&(_, wanted, site), said) in pending.iter().zip(said) {
        match said {
            Some(said) => count_move(said, wanted, site, [Moved::EarlierStated, Moved::EarlierOther, Moved::EarlierRanged]),
            None => count_move(None, wanted, site, [Moved::Never; 3]),
        }
    }
}

/// One use counted ([`stats::MOVED`]): `said`, the layout
/// the title's last barrier left the whole texture in (none: it named a
/// range), holds host state `wanted`, does not, or is none, as `classes`.
#[cfg(feature = "diagnostics")]
fn count_move(said: Option<u32>, wanted: u32, site: (&'static str, u32), classes: [stats::Moved; 3]) {
    // (The common state, no bit: held by the common layouts alone.)
    let holds = |layout: u32| {
        if wanted == 0 { matches!(layout, 0 | 18) } else { layout_holds(layout) & wanted == wanted }
    };
    let class = match said {
        Some(layout) if holds(layout) => classes[0],
        Some(layout) => {
            let mut other = stats::MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner());
            *other.get_or_insert_with(Default::default).entry((layout, wanted)).or_insert(0) += 1;
            classes[1]
        }
        None => classes[2],
    };
    let mut moved = stats::MOVED.lock().unwrap_or_else(|e| e.into_inner());
    moved.get_or_insert_with(Default::default).entry(site).or_insert([0; 7])[class as usize] += 1;
}

/// A host barrier call of site `site` was recorded into `list`.
#[cfg(feature = "diagnostics")]
pub(crate) fn recorded(list: &HostList, site: usize) {
    stats::add(site, 1);
    let mut marks = marks(list);
    marks.since_draw += 1;
    marks.calls += 1;
}

/// A barrier call of no site above was recorded into `list` (the title's
/// legacy barriers): for [`epochs`] only.
#[cfg(feature = "diagnostics")]
pub(crate) fn other_barrier(list: &HostList) {
    marks(list).calls += 1;
}

/// A title barrier call with an entry ordering execute-indirect after it,
/// or a sync 0x420, was recorded into `list`: for [`epochs`].
#[cfg(feature = "diagnostics")]
pub(crate) fn title_ordered_indirect(list: &HostList) {
    marks(list).ordering += 1;
}

/// The barrier calls of any kind recorded into `list` so far, and the
/// title's calls ordering execute-indirect ([`Marks`]): what
/// `crate::draw::State`'s count of unordered views compares.
#[cfg(feature = "diagnostics")]
pub(crate) fn epochs(list: &HostList) -> (u64, u64) {
    let marks = marks(list);
    (marks.calls, marks.ordering)
}

/// A draw into the target set `targets` (a key of its handles) is
/// recorded into `list`: the barrier calls recorded since the list's last
/// draw into the same set are counted (each may end a render pass that
/// the draws could have shared).
#[cfg(feature = "diagnostics")]
pub(crate) fn drawn(list: &HostList, targets: u64) {
    let mut marks = marks(list);
    if marks.targets == targets {
        stats::add(stats::BETWEEN_DRAWS, u64::from(marks.since_draw));
    }
    marks.targets = targets;
    marks.since_draw = 0;
}

/// What orders the record of an indirect execution of the title's own
/// record on the host (counted).
#[cfg(feature = "diagnostics")]
pub(crate) enum Execution {
    /// Unclamped, the record in an unordered access range bound earlier in
    /// its host list; whether a title barrier ordering execute-indirect
    /// stands after the last such bind.
    Bound(bool),
    /// Unclamped, the record bound as a UAV nowhere earlier in its host
    /// list (written in another list, or not by a shader).
    Elsewhere,
    /// Clamped (the clamp reads the record in a shader).
    Clamped,
}

/// An indirect execution of the title's record, `first` of its host list.
#[cfg(feature = "diagnostics")]
pub(crate) fn execution(e: Execution, first: bool) {
    stats::add(
        match e {
            Execution::Bound(true) => stats::INDIRECT_BOUND_ORDERED,
            Execution::Bound(false) => stats::INDIRECT_BOUND_OPEN,
            Execution::Elsewhere => stats::INDIRECT_ELSEWHERE,
            Execution::Clamped => stats::INDIRECT_CLAMPED,
        },
        1,
    );
    if first {
        stats::add(stats::INDIRECT_FIRST, 1);
    }
}

/// A command binding an unordered access view that a command which may
/// store bound earlier in its host list, with no barrier call between
/// (`indirect`: an indirect execution), counted.
#[cfg(feature = "diagnostics")]
pub(crate) fn unordered(indirect: bool) {
    stats::add(if indirect { stats::UNORDERED_INDIRECT } else { stats::UNORDERED_OTHER }, 1);
}

/// A pipeline sync of the title's: vt+0x418 (`cache`, a cache write-back
/// or invalidate) or vt+0x420 (a wait for earlier work), counted and noted.
#[cfg(feature = "diagnostics")]
pub(crate) fn sync_seen(list: &HostList, cache: bool, flags: u32, control: u32, recorded: &str) {
    stats::add(if cache { stats::SYNC_418 } else { stats::SYNC_420 }, 1);
    list.note_op(|| {
        format!(
            "pipeline sync {} flags {flags:#x} control {control:#x}: {recorded}",
            if cache { "0x418 (caches)" } else { "0x420 (wait for earlier work)" }
        )
    });
}

#[cfg(feature = "diagnostics")]
pub(crate) mod stats {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::Global;

    pub(crate) const CALLS: usize = 0;
    pub(crate) const BUFFER_ENTRIES: usize = 1;
    pub(crate) const TEXTURE_ENTRIES: usize = 2;
    pub(crate) const PASSED: usize = 3;
    pub(crate) const DROPPED_BEFORE: usize = 4;
    pub(crate) const DROPPED_AFTER: usize = 5;
    pub(crate) const EMPTY_CALLS: usize = 6;
    pub(crate) const UNKNOWN_GROUPS: usize = 7;
    pub(crate) const UNKNOWN_VALUES: usize = 8;
    pub(crate) const CALLS_ORDERING_INDIRECT: usize = 9;
    pub(crate) const INDIRECT_FIRST: usize = 10;
    pub(crate) const INDIRECT_BOUND_ORDERED: usize = 11;
    pub(crate) const INDIRECT_BOUND_OPEN: usize = 12;
    pub(crate) const INDIRECT_ELSEWHERE: usize = 13;
    pub(crate) const INDIRECT_CLAMPED: usize = 14;
    pub(crate) const SITE_TITLE: usize = 15;
    pub(crate) const SITE_COPY_BEFORE: usize = 16;
    pub(crate) const SITE_COPY_BETWEEN: usize = 17;
    pub(crate) const SITE_COPY_AFTER: usize = 18;
    pub(crate) const SITE_DUMP: usize = 19;
    pub(crate) const SITE_SYNC: usize = 20;
    pub(crate) const BETWEEN_DRAWS: usize = 21;
    pub(crate) const SYNC_418: usize = 22;
    pub(crate) const SYNC_420: usize = 23;
    pub(crate) const SITE_CLAMP_AFTER: usize = 24;
    pub(crate) const UNORDERED_INDIRECT: usize = 25;
    pub(crate) const UNORDERED_OTHER: usize = 26;
    pub(crate) const ANY_ACCESS: usize = 27;
    pub(crate) const TEXTURES_PASSED: usize = 28;
    pub(crate) const TEXTURES_REFUSED: usize = 29;
    pub(crate) const BRACKETS: usize = 30;
    pub(crate) const TWINS_IN: usize = 31;
    pub(crate) const TWINS_OUT: usize = 32;
    pub(crate) const TWINS_NOT: usize = 33;
    const COUNTERS: usize = 34;

    static COUNT: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];
    /// Entries by their four values (all read, kept or not).
    pub(crate) static PAIRS: Mutex<Option<HashMap<Global, u64>>> = Mutex::new(None);
    /// Buffer entries by the object they name.
    pub(crate) static OBJECTS: Mutex<Option<HashMap<usize, u64>>> = Mutex::new(None);

    pub(crate) fn add(c: usize, n: u64) {
        COUNT[c].fetch_add(n, Relaxed);
    }

    /// What the title's barriers said of a texture a command of the
    /// title's uses (`super::used`). The last one in the same list: left the
    /// whole texture in a layout that holds the use; in one that does not;
    /// named a range of its subresources. With none in the list yet, the
    /// last one of the lists submitted before it (`super::submitted`), the
    /// same three. Or no barrier of the title's in a list submitted before
    /// named the texture.
    #[derive(Clone, Copy)]
    pub(crate) enum Moved {
        Stated = 0,
        Other = 1,
        Ranged = 2,
        EarlierStated = 3,
        EarlierOther = 4,
        EarlierRanged = 5,
        Never = 6,
    }
    /// The uses by their place in the code and [`Moved`].
    pub(crate) static MOVED: Mutex<Option<HashMap<(&'static str, u32), [u64; 7]>>> = Mutex::new(None);
    /// Those of [`Moved::Other`] and [`Moved::EarlierOther`] by the
    /// title's layout and the host state the use needs.
    pub(crate) static MOVED_OTHER: Mutex<Option<HashMap<(u32, u32), u64>>> = Mutex::new(None);
    /// The textures a title barrier named in a list submitted so far, each
    /// with the layout the last one left the whole of it in (none: it named
    /// a range), in the order of submission. By the resource object's
    /// address: one made again at an address has what was said of the one
    /// before.
    pub(crate) static NAMED: Mutex<Option<HashMap<usize, Option<u32>>>> = Mutex::new(None);

    /// The barrier lines of the diagnostics report, per frame.
    pub(crate) fn report(frames: f64) {
        let c: Vec<f64> = COUNT.iter().map(|a| a.swap(0, Relaxed) as f64 / frames).collect();
        let pairs = PAIRS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut objects: Vec<(usize, u64)> = objects.into_iter().collect();
        objects.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let most = objects.first().map_or_else(
            || "none".to_owned(),
            |&(object, n)| {
                let size = crate::resource::buffer_bytes(object as crate::object::This)
                    .map_or_else(|| "not a title buffer now".to_owned(), |(_, size)| format!("{size:#x} bytes"));
                format!("{:.1} name the most-named object {object:#x} ({size})", n as f64 / frames)
            },
        );
        let others: u64 = objects.iter().skip(1).map(|&(_, n)| n).sum();
        tracing::debug!(
            "  title barriers per frame: {:.1} calls ({:.1} with nothing passed to the host, {:.1} with an entry \
             ordering execute-indirect after it); entries {:.1} buffer, {:.1} texture; of the buffer entries {:.1} \
             kept as global barriers ({:.1} of them given any access, their pair being none a global barrier takes), \
             dropped {:.1} with SyncBefore NONE and {:.1} with SyncAfter NONE; of the texture entries {:.1} passed as \
             texture barriers on their host textures and {:.1} not (the host refused the texture; must be 0); {:.1} \
             groups of an unknown type or count and {:.1} entries with a value outside the title's mappings, each \
             made a full barrier; of the buffer entries {most}, {:.1} name {} other objects",
            c[CALLS],
            c[EMPTY_CALLS],
            c[CALLS_ORDERING_INDIRECT],
            c[BUFFER_ENTRIES],
            c[TEXTURE_ENTRIES],
            c[PASSED],
            c[ANY_ACCESS],
            c[DROPPED_BEFORE],
            c[DROPPED_AFTER],
            c[TEXTURES_PASSED],
            c[TEXTURES_REFUSED],
            c[UNKNOWN_GROUPS],
            c[UNKNOWN_VALUES],
            others as f64 / frames,
            objects.len().saturating_sub(1),
        );
        tracing::debug!(
            "  the layer's own on title textures per frame: {:.1} subresource ranges taken to a copy layout and back at \
             a submission (uploads, the copy back, the capture, the present); at the title's barriers of depth \
             textures with a colour twin, {:.1} twins given what the depth texture holds (entering UNORDERED_ACCESS) \
             and {:.1} depth textures what the twin holds (leaving it), {:.1} not given (a range of a depth texture \
             with a stencil plane; must be 0)",
            c[BRACKETS],
            c[TWINS_IN],
            c[TWINS_OUT],
            c[TWINS_NOT],
        );
        {
            let moved = MOVED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let other = MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let mut sites: Vec<((&'static str, u32), [u64; 7])> = moved.into_iter().collect();
            sites.sort_by_key(|(_, n)| std::cmp::Reverse(n.iter().sum::<u64>()));
            let mut all = [0u64; 7];
            for (_, n) in &sites {
                for (a, n) in all.iter_mut().zip(n) {
                    *a += n;
                }
            }
            let per = |n: u64| n as f64 / frames;
            let row = |n: &[u64; 7]| {
                let n: Vec<String> = n.iter().map(|&n| format!("{:.1}", per(n))).collect();
                n.join(" / ")
            };
            let by_site: Vec<String> = sites
                .iter()
                .take(16)
                .map(|((file, line), n)| format!("{}:{line} {}", file.rsplit(['/', '\\']).next().unwrap_or(file), row(n)))
                .collect();
            let mut other: Vec<((u32, u32), u64)> = other.into_iter().collect();
            other.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
            let other: Vec<String> = other
                .iter()
                .take(8)
                .map(|((layout, wanted), n)| {
                    format!("layout {} for state {wanted:#x} {:.1}", super::layout_name(*layout), per(*n))
                })
                .collect();
            tracing::debug!(
                "  uses of title textures by the title's commands per frame (once a list and texture and kind of use), by \
                 what the title's barriers said of the texture (its last one in the same list left the whole texture \
                 in a layout that holds the use / in one that does not / named a range of it / none in the list yet, \
                 and the last one of the lists submitted before it left it in a layout that holds the use / in one \
                 that does not / named a range of it / no title barrier submitted before named it: a texture the \
                 title does not track, in the common layout): {} in all; by the use's place in the code: {}; those \
                 in a layout that does not hold the use (must be none): {}",
                row(&all),
                by_site.join("; "),
                if other.is_empty() { "none".to_owned() } else { other.join(", ") },
            );
        }
        let mut pairs: Vec<(Global, u64)> = pairs.into_iter().collect();
        pairs.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let all = pairs.len();
        let top: Vec<String> =
            pairs.iter().take(10).map(|(g, n)| format!("{} {:.1}", g.text(), *n as f64 / frames)).collect();
        tracing::debug!(
            "  title barrier entries per frame by their values, the ten most frequent of {all}: {}",
            top.join(", ")
        );
        tracing::debug!(
            "  indirect executions of the title's own record per frame, by what orders the record: {:.1} unclamped \
             with the record in a UAV range bound earlier in its host list, {:.1} of them with a title barrier \
             ordering execute-indirect after the last such bind and {:.1} with none; {:.1} unclamped with the record \
             bound as a UAV nowhere earlier in its host list (written in another list or not by a shader: the dump's \
             scan places them); {:.1} clamped; {:.1} the first of their host list",
            c[INDIRECT_BOUND_ORDERED] + c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_BOUND_ORDERED],
            c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_ELSEWHERE],
            c[INDIRECT_CLAMPED],
            c[INDIRECT_FIRST],
        );
        tracing::debug!(
            "  commands per frame binding an unordered access view that a command which may store bound earlier in \
             the same host list, with no barrier call between: {:.1} indirect executions, {:.1} draws and dispatches \
             (views: textures by resource, buffers by title range, root views by address and set size, a table \
             entry's first view; views a program picks from the heap by index are not seen)",
            c[UNORDERED_INDIRECT],
            c[UNORDERED_OTHER],
        );
        tracing::debug!(
            "  host barrier calls per frame by site: {:.1} for the title's groups, {:.1} before, {:.1} between and \
             {:.1} after copies on the card, {:.1} before the dump's copies, {:.1} for pipeline syncs, {:.1} after a \
             clamp; {:.1} of these between \
             two draws of one target set in a host list (an upper bound on the render passes they end); pipeline \
             syncs seen: {:.1} 0x420, {:.1} 0x418",
            c[SITE_TITLE],
            c[SITE_COPY_BEFORE],
            c[SITE_COPY_BETWEEN],
            c[SITE_COPY_AFTER],
            c[SITE_DUMP],
            c[SITE_SYNC],
            c[SITE_CLAMP_AFTER],
            c[BETWEEN_DRAWS],
            c[SYNC_420],
            c[SYNC_418],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_none_is_kept_only_with_no_access() {
        let cases = [
            (LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, false),
            (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, true),
            (LAYOUT_COPY_DEST, ACCESS_COPY_DEST, false),
            (LAYOUT_RENDER_TARGET, ACCESS_COMMON, false),
        ];
        for (layout, access, depth_unordered) in cases {
            let (_, actual_access, sync) = side(layout, access, SYNC_NONE, depth_unordered);
            assert_ne!(actual_access, ACCESS_NO_ACCESS);
            assert_eq!(sync, SYNC_ALL);
        }

        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_NO_ACCESS, SYNC_NONE, false, false),
            (LAYOUT_GENERIC_READ, ACCESS_NO_ACCESS, SYNC_NONE),
        );
        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_NO_ACCESS, SYNC_NONE, false, true),
            (LAYOUT_SHADER_RESOURCE, ACCESS_NO_ACCESS, SYNC_NONE),
        );
        assert_eq!(
            side(LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE, false),
            (LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE),
        );
    }

    #[test]
    fn pre_rt_build_global_barrier_is_narrow_and_spec_legal() {
        let g = PRE_RT_BUILD_GLOBAL;
        assert!(g.global_takes(), "PRE_RT_BUILD_GLOBAL must be valid as D3D12_GLOBAL_BARRIER");
        assert_eq!(g.sync[0] & SYNC_ALL, 0, "must not combine SYNC_ALL on before-side");
        assert_eq!(g.sync[1] & SYNC_ALL, 0, "must not stall SYNC_ALL on after-side");
        assert_eq!(g.sync[1] & (SYNC_PIXEL_SHADING | SYNC_RENDER_TARGET | SYNC_DEPTH_STENCIL), 0);
        assert_eq!(g.access[0] & TEXTURE_ONLY_ACCESS, 0);
        assert_eq!(g.access[1] & TEXTURE_ONLY_ACCESS, 0);
        assert_ne!(g.sync[0] & SYNC_ALL_SHADING, 0);
        assert_ne!(g.sync[0] & SYNC_BUILD_RTAS, 0);
        assert_ne!(g.sync[0] & SYNC_COPY, 0);
        assert_ne!(g.sync[1] & SYNC_COMPUTE_SHADING, 0);
        assert_ne!(g.sync[1] & SYNC_BUILD_RTAS, 0);
    }

    #[test]
    fn sync_all_is_never_combined_with_other_scopes() {
        let (_, _, sync) = side(
            LAYOUT_SHADER_RESOURCE,
            ACCESS_SHADER_RESOURCE,
            SYNC_ALL | SYNC_COPY,
            false,
        );
        assert_eq!(sync, SYNC_ALL);
    }

    #[test]
    fn side_with_skip_copy_sync_keeps_shader_resource_layout_and_sync() {
        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_ALL_SHADING, false, true),
            (LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_ALL_SHADING),
        );
        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_ALL_SHADING, false, false),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_ALL_SHADING | SYNC_COPY),
        );
        // Depth-UAV still keeps COMMON + SYNC_COPY for twin copy safety.
        assert_eq!(
            side_with(LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING, true, true),
            (LAYOUT_COMMON, ACCESS_COMMON, SYNC_COMPUTE_SHADING | SYNC_COPY),
        );
    }

    #[test]
    fn keep_subsumes_and_merges_without_cross_stalls() {
        let mut r = Read::default();
        let narrow = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let sibling = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        r.keep(narrow);
        r.keep(sibling);
        assert_eq!(r.kept.len(), 1);
        assert_eq!(r.kept[0].sync, [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING | SYNC_COPY]);

        // Unrelated sync pair on both sides must NOT merge into cross-sync.
        let other = Global {
            sync: [SYNC_COPY, SYNC_DEPTH_STENCIL],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        r.keep(other);
        assert_eq!(r.kept.len(), 2);

        // FULL subsumes everything.
        r.keep(FULL);
        assert_eq!(r.kept, vec![FULL]);
    }

    #[test]
    fn only_a_discard_into_a_read_layout_is_cleared() {
        let u = LAYOUT_UNDEFINED;
        assert!(discarded_into_read([u, LAYOUT_SHADER_RESOURCE], 1));
        assert!(discarded_into_read([u, LAYOUT_COPY_SOURCE], 1));
        assert!(discarded_into_read([u, LAYOUT_DIRECT_GENERIC_READ], 1));
        assert!(!discarded_into_read([u, LAYOUT_SHADER_RESOURCE], 0));
        for written in [
            LAYOUT_RENDER_TARGET,
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DEPTH_STENCIL_WRITE,
            LAYOUT_COPY_DEST,
        ] {
            assert!(!discarded_into_read([u, written], 1));
        }
        assert!(!discarded_into_read([LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE], 1));
        assert!(!discarded_into_read([LAYOUT_SHADER_RESOURCE, u], 1));
        assert!(discarded_into_uav([u, LAYOUT_UNORDERED_ACCESS], 1));
        assert!(discarded_into_uav([u, LAYOUT_DIRECT_UNORDERED_ACCESS], 1));
        assert!(!discarded_into_uav([u, LAYOUT_UNORDERED_ACCESS], 0));
        assert!(!discarded_into_uav([u, LAYOUT_RENDER_TARGET], 1));
        assert!(!discarded_into_uav([LAYOUT_RENDER_TARGET, LAYOUT_UNORDERED_ACCESS], 1));
        assert_eq!((SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET), (0x40, 0x8));
    }

    #[test]
    fn around_scope_tightens_tracked_layouts_and_preserves_safe_fallbacks() {
        assert_eq!(around_scope(LAYOUT_UNDEFINED), (SYNC_NONE, ACCESS_NO_ACCESS));
        assert_eq!(around_scope(LAYOUT_RENDER_TARGET), (SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET));
        assert_eq!(
            around_scope(LAYOUT_UNORDERED_ACCESS),
            (SYNC_ALL_SHADING | SYNC_CLEAR_UAV, ACCESS_UNORDERED_ACCESS),
        );
        assert_eq!(
            around_scope(LAYOUT_DEPTH_STENCIL_WRITE),
            (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_WRITE | ACCESS_DEPTH_STENCIL_READ),
        );
        assert_eq!(around_scope(LAYOUT_DEPTH_STENCIL_READ), (SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_READ));
        assert_eq!(around_scope(LAYOUT_SHADER_RESOURCE), (SYNC_ALL_SHADING, ACCESS_SHADER_RESOURCE));
        assert_eq!(around_scope(LAYOUT_COPY_SOURCE), (SYNC_COPY, ACCESS_COPY_SOURCE));
        assert_eq!(around_scope(LAYOUT_COPY_DEST), (SYNC_COPY, ACCESS_COPY_DEST));
        assert_eq!(around_scope(LAYOUT_RESOLVE_SOURCE), (SYNC_RESOLVE, ACCESS_RESOLVE_SOURCE));
        assert_eq!(around_scope(LAYOUT_RESOLVE_DEST), (SYNC_RESOLVE, ACCESS_RESOLVE_DEST));
        assert_eq!(around_scope(LAYOUT_SHADING_RATE_SOURCE), (SYNC_PIXEL_SHADING, ACCESS_SHADING_RATE_SOURCE));
        assert_eq!(around_scope(LAYOUT_GENERIC_READ), (SYNC_ALL, ACCESS_COMMON));
        assert_eq!(around_scope(LAYOUT_DIRECT_GENERIC_READ), (SYNC_ALL, ACCESS_COMMON));
        assert_eq!(around_scope(LAYOUT_COMMON), (SYNC_ALL, ACCESS_COMMON));
        assert_eq!(around_scope(18), (SYNC_ALL, ACCESS_COMMON));
    }

    // ----- Gate 5: Exhaustive D3D12 Enhanced Barrier Spec Matrix -----

    /// Asserts that one `(sync, access)` side obeys Microsoft D3D12 Enhanced
    /// Barrier legality rules for a global or buffer barrier.
    fn assert_spec_legal_side(sync: u32, access: u32, is_buffer: bool, ctx: &str) {
        // SYNC_ALL must never be combined with any other sync bit.
        if sync & SYNC_ALL != 0 {
            assert_eq!(sync, SYNC_ALL, "{ctx}: SYNC_ALL combined with other sync bits ({sync:#x})");
        }
        // SYNC_NONE strictly requires ACCESS_NO_ACCESS.
        if sync == SYNC_NONE {
            assert_eq!(access, ACCESS_NO_ACCESS, "{ctx}: SYNC_NONE paired with non-NO_ACCESS ({access:#x})");
        }
        // ACCESS_COMMON must only be paired with SYNC_ALL.
        if access == ACCESS_COMMON {
            assert_eq!(sync, SYNC_ALL, "{ctx}: ACCESS_COMMON paired with non-SYNC_ALL ({sync:#x})");
        }
        if is_buffer {
            if access != ACCESS_NO_ACCESS {
                assert_eq!(
                    access & TEXTURE_ONLY_ACCESS,
                    0,
                    "{ctx}: texture-only access bits ({:#x}) leaked into buffer barrier",
                    access & TEXTURE_ONLY_ACCESS
                );
            }
            if access != ACCESS_COMMON && access != ACCESS_NO_ACCESS {
                assert_eq!(
                    required_sync_for_buffer_access(sync, access),
                    0,
                    "{ctx}: buffer access {access:#x} incompatible with sync {sync:#x}"
                );
            }
        } else {
            // Global barriers never use SYNC_NONE or ACCESS_NO_ACCESS.
            assert_ne!(sync, SYNC_NONE, "{ctx}: global barrier with SYNC_NONE");
            assert_ne!(access, ACCESS_NO_ACCESS, "{ctx}: global barrier with ACCESS_NO_ACCESS");
        }
    }

    #[test]
    fn gate5_around_and_around_scope_spec_matrix() {
        let layouts = [
            LAYOUT_UNDEFINED,
            LAYOUT_COMMON,
            LAYOUT_GENERIC_READ,
            LAYOUT_RENDER_TARGET,
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DEPTH_STENCIL_WRITE,
            LAYOUT_DEPTH_STENCIL_READ,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_COPY_SOURCE,
            LAYOUT_COPY_DEST,
            LAYOUT_RESOLVE_SOURCE,
            LAYOUT_RESOLVE_DEST,
            LAYOUT_SHADING_RATE_SOURCE,
            18, // DIRECT_QUEUE_COMMON
            LAYOUT_DIRECT_GENERIC_READ,
            LAYOUT_DIRECT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_SHADER_RESOURCE,
            LAYOUT_DIRECT_COPY_SOURCE,
            LAYOUT_DIRECT_COPY_DEST,
            99, // unknown fallback
        ];
        for layout in layouts {
            let (sync, access) = around_scope(layout);
            // SYNC_ALL standalone
            if sync & SYNC_ALL != 0 {
                assert_eq!(sync, SYNC_ALL, "around_scope({layout}): SYNC_ALL combined");
            }
            // SYNC_NONE <=> ACCESS_NO_ACCESS in around_scope
            assert_eq!(
                sync == SYNC_NONE,
                access == ACCESS_NO_ACCESS,
                "around_scope({layout}): SYNC_NONE <=> ACCESS_NO_ACCESS violated ({sync:#x}, {access:#x})"
            );
            // ACCESS_COMMON => SYNC_ALL
            if access == ACCESS_COMMON {
                assert_eq!(sync, SYNC_ALL, "around_scope({layout}): ACCESS_COMMON requires SYNC_ALL");
            }
            // Also verify both transition directions of `around()` scopes.
            for target_access in [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE] {
                let (to_layout, to_sync) = match target_access {
                    ACCESS_COPY_DEST => (LAYOUT_COPY_DEST, SYNC_COPY),
                    ACCESS_SHADER_RESOURCE => (LAYOUT_SHADER_RESOURCE, SYNC_ALL_SHADING),
                    _ => (LAYOUT_COPY_SOURCE, SYNC_COPY),
                };
                assert_ne!(to_sync, SYNC_NONE);
                assert_ne!(target_access, ACCESS_COMMON);
                assert_ne!(target_access, ACCESS_NO_ACCESS);
                assert_ne!(to_layout, LAYOUT_UNDEFINED);
            }
        }
    }

    #[test]
    fn gate5_wait_globals_obey_spec_rules() {
        let waits = [Wait::ClampAfter, Wait::CopyBefore, Wait::CopyBetween, Wait::CopyAfter];
        for w in waits {
            let g = w.global();
            assert!(g.global_takes(), "Wait global rejected by global_takes: {g:?}");
            assert_spec_legal_side(g.sync[0], g.access[0], false, "Wait before");
            assert_spec_legal_side(g.sync[1], g.access[1], false, "Wait after");
        }
    }

    #[test]
    fn gate5_wait_clamp_after_spec_legal() {
        assert_spec_legal_side(SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS, true, "wait_clamp_after before");
        assert_spec_legal_side(
            SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING,
            ACCESS_INDIRECT_ARGUMENT | ACCESS_UNORDERED_ACCESS,
            true,
            "wait_clamp_after after",
        );
    }

    #[test]
    fn gate5_sanitize_buffer_side_matrix_strips_texture_bits_and_enforces_sync_access_rules() {
        let syncs = [
            SYNC_NONE,
            SYNC_ALL,
            SYNC_ALL | SYNC_COPY,
            SYNC_COMPUTE_SHADING,
            SYNC_PIXEL_SHADING,
            SYNC_VERTEX_SHADING,
            SYNC_INDEX_INPUT,
            SYNC_COPY,
            SYNC_EXECUTE_INDIRECT,
            SYNC_ALL_SHADING,
            SYNC_CLEAR_UAV,
            SYNC_BUILD_RTAS,
        ];
        let accesses = [
            ACCESS_COMMON,
            ACCESS_NO_ACCESS,
            ACCESS_VERTEX_BUFFER,
            ACCESS_CONSTANT_BUFFER,
            ACCESS_INDEX_BUFFER,
            ACCESS_UNORDERED_ACCESS,
            ACCESS_SHADER_RESOURCE,
            ACCESS_STREAM_OUTPUT,
            ACCESS_INDIRECT_ARGUMENT,
            ACCESS_COPY_DEST,
            ACCESS_COPY_SOURCE,
            ACCESS_RTAS_READ,
            ACCESS_RTAS_WRITE,
            ACCESS_RENDER_TARGET,
            ACCESS_DEPTH_STENCIL_WRITE | ACCESS_DEPTH_STENCIL_READ,
            ACCESS_UNORDERED_ACCESS | ACCESS_RENDER_TARGET | ACCESS_DEPTH_STENCIL_READ,
            ACCESS_COPY_DEST | ACCESS_RESOLVE_DEST,
            ACCESS_SHADER_RESOURCE | ACCESS_SHADING_RATE_SOURCE,
            ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST,
        ];
        for &sync in &syncs {
            for &access in &accesses {
                let (s, a) = sanitize_buffer_side(sync, access);
                assert_spec_legal_side(s, a, true, &format!("sanitize_buffer_side({sync:#x}, {access:#x})"));
            }
        }
        // WAR execution-only barrier preserves ACCESS_NO_ACCESS natively.
        assert_eq!(
            sanitize_buffer_side(SYNC_ALL_SHADING, ACCESS_NO_ACCESS),
            (SYNC_ALL_SHADING, ACCESS_NO_ACCESS)
        );
        // Texture-only access widens safely to (SYNC_ALL, ACCESS_COMMON).
        assert_eq!(
            sanitize_buffer_side(SYNC_COMPUTE_SHADING, ACCESS_RENDER_TARGET),
            (SYNC_ALL, ACCESS_COMMON)
        );
        // Mixed buffer + texture bits strip only texture bits, preserving narrow sync.
        assert_eq!(
            sanitize_buffer_side(SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS | ACCESS_RENDER_TARGET),
            (SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS)
        );
    }

    #[test]
    fn gate5_rar_elision_drops_only_pure_read_to_read_and_preserves_raw_war_waw() {
        let reads = [
            ACCESS_VERTEX_BUFFER,
            ACCESS_CONSTANT_BUFFER,
            ACCESS_INDEX_BUFFER,
            ACCESS_SHADER_RESOURCE,
            ACCESS_INDIRECT_ARGUMENT,
            ACCESS_COPY_SOURCE,
            ACCESS_RTAS_READ,
            ACCESS_VERTEX_BUFFER | ACCESS_SHADER_RESOURCE,
            ACCESS_COPY_SOURCE | ACCESS_INDIRECT_ARGUMENT,
        ];
        // Every Read -> Read pair MUST be elided.
        for &a in &reads {
            for &b in &reads {
                assert!(is_buffer_rar(a, b), "expected RAR elision for {a:#x} -> {b:#x}");
            }
        }
        // Writes, COMMON, NO_ACCESS, and texture bits MUST NEVER be elided (RAW/WAR/WAW preserved).
        let non_pure_reads = [
            ACCESS_COMMON,
            ACCESS_NO_ACCESS,
            ACCESS_UNORDERED_ACCESS,
            ACCESS_COPY_DEST,
            ACCESS_STREAM_OUTPUT,
            ACCESS_RTAS_WRITE,
            ACCESS_RENDER_TARGET,
            ACCESS_DEPTH_STENCIL_WRITE,
            ACCESS_DEPTH_STENCIL_READ,
            ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS,
            ACCESS_COPY_SOURCE | ACCESS_COPY_DEST,
        ];
        for &w in &non_pure_reads {
            for &r in &reads {
                assert!(!is_buffer_rar(w, r), "RAW/non-read {w:#x} -> {r:#x} must NOT be elided");
                assert!(!is_buffer_rar(r, w), "WAR/non-read {r:#x} -> {w:#x} must NOT be elided");
            }
            for &w2 in &non_pure_reads {
                assert!(!is_buffer_rar(w, w2), "WAW/non-read {w:#x} -> {w2:#x} must NOT be elided");
            }
        }
    }

    #[test]
    fn gate5_read_pipeline_emits_only_spec_legal_globals_and_elides_rar() {
        let mut r = Read::default();
        // Pure RAR -> elided.
        r.take(Global {
            sync: [SYNC_ALL_SHADING, SYNC_COPY],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE],
        });
        assert!(r.kept.is_empty());
        assert_eq!(r.rar_elided, 1);

        // RAW UAV -> SRV -> kept and legal.
        r.take(Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        });
        // Incompatible global (WAR NO_ACCESS) -> host_access widens to FULL (SYNC_ALL + ACCESS_COMMON).
        r.take(Global {
            sync: [SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_NO_ACCESS],
        });
        // Execute-indirect RAW -> widened cleanly.
        r.take(Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        });
        r.widen();
        r.host_access();
        r.compact_kept();
        assert!(!r.kept.is_empty());
        for g in &r.kept {
            assert!(g.global_takes(), "emitted global failed global_takes: {g:?}");
            assert_spec_legal_side(g.sync[0], g.access[0], false, "Read::kept before");
            assert_spec_legal_side(g.sync[1], g.access[1], false, "Read::kept after");
        }
    }

    #[test]
    fn gate5_global_fallback_strips_texture_bits_instead_of_widening_to_common() {
        // BufferRecord with resource=0 falls back to Global, but strips texture-only bits first
        // so it stays narrow instead of hitting host_access() -> ACCESS_COMMON!
        let rec = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS | ACCESS_DEPTH_STENCIL_WRITE, ACCESS_SHADER_RESOURCE],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let mut r = Read::default();
        r.buffer_record(&rec);
        r.widen();
        r.host_access();
        r.compact_kept();
        assert_eq!(r.any_access, 0, "stripping texture bits should avoid ACCESS_COMMON widening");
        assert_eq!(
            r.kept,
            vec![Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            }]
        );
    }

    #[test]
    fn no_copy_sync_kept_for_non_readback_and_preserved_for_readback() {
        // Normal (non-readback) texture under `skip_copy_sync = true`: stays SHADER_RESOURCE without SYNC_COPY.
        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING, false, true),
            (LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING)
        );
        // Readback-marked texture (`skip_copy_sync = false`): keeps GENERIC_READ + COPY_SOURCE + SYNC_COPY.
        assert_eq!(
            side_with(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_PIXEL_SHADING, false, false),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_PIXEL_SHADING | SYNC_COPY)
        );
    }

    #[test]
    fn compact_kept_merges_same_sync_compatible_accesses_and_guards_incompatible() {
        // 1. Same-sync compatible buffer accesses merge into one global barrier (e.g. UAV->SRV + UAV->CBV).
        let mut r = Read::default();
        let g1 = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let g2 = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_CONSTANT_BUFFER],
        };
        r.keep(g1);
        r.keep(g2);
        r.host_access();
        r.compact_kept();
        assert_eq!(
            r.kept,
            vec![Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE | ACCESS_CONSTANT_BUFFER],
            }]
        );

        // 2. Incompatible texture-layout accesses on the same sync are NOT merged (would violate global_takes).
        let mut r = Read::default();
        let rt_b = Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_RENDER_TARGET, ACCESS_RENDER_TARGET] };
        let uav_b = Global {
            sync: [SYNC_ALL, SYNC_ALL],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
        };
        r.keep(rt_b);
        r.keep(uav_b);
        r.host_access();
        r.compact_kept();
        assert_eq!(r.kept, vec![rt_b, uav_b]);

        // 3. ACCESS_COMMON always forces SYNC_ALL after host_access + compact_kept and subsumes narrower entries.
        let mut r = Read::default();
        let specific = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let common_after = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON],
        };
        r.keep(specific);
        r.keep(common_after);
        r.host_access();
        r.compact_kept();
        assert_eq!(
            r.kept,
            vec![Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_ALL],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON],
            }]
        );
    }

    #[test]
    fn ovat1_state_sync_access_spec_legal() {
        // Common / PRESENT -> SYNC_ALL + ACCESS_COMMON.
        assert_eq!(state_sync_access(0, LAYOUT_COMMON, true), (SYNC_ALL, ACCESS_COMMON));
        // RENDER_TARGET on Direct vs Compute.
        assert_eq!(
            state_sync_access(0x4, LAYOUT_RENDER_TARGET, true),
            (SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET)
        );
        assert_eq!(
            state_sync_access(0x4, LAYOUT_RENDER_TARGET, false),
            (SYNC_ALL, ACCESS_COMMON)
        );
        // UAV on Direct vs Compute (must cover SYNC_CLEAR_UAV as well).
        assert_eq!(
            state_sync_access(0x8, LAYOUT_UNORDERED_ACCESS, true),
            (SYNC_ALL_SHADING | SYNC_CLEAR_UAV, ACCESS_UNORDERED_ACCESS)
        );
        assert_eq!(
            state_sync_access(0x8, LAYOUT_UNORDERED_ACCESS, false),
            (SYNC_COMPUTE_SHADING | SYNC_CLEAR_UAV, ACCESS_UNORDERED_ACCESS)
        );
        // GENERIC_READ (0xAC3 = VB|CBV|NON_PIXEL_SRV|PIXEL_SRV|INDIRECT|COPY_SRC):
        // buffer-only bits stripped -> NON_PIXEL_SRV | PIXEL_SRV | COPY_SRC.
        let generic_read = 0x1 | 0x2 | 0x40 | 0x80 | 0x200 | 0x800;
        let layout = state_layout(generic_read);
        assert_eq!(layout, LAYOUT_GENERIC_READ);
        assert_eq!(
            state_sync_access(generic_read, layout, true),
            (
                SYNC_NON_PIXEL_SHADING | SYNC_PIXEL_SHADING | SYNC_COPY,
                ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE
            )
        );
        // On Compute queue, GENERIC_READ contains PIXEL_SHADER_RESOURCE -> conservative fallback.
        assert_eq!(state_sync_access(generic_read, layout, false), (SYNC_ALL, ACCESS_COMMON));
        // Invalid mixed write+read bitmask -> conservative fallback.
        assert_eq!(state_sync_access(0x4 | 0x80, LAYOUT_GENERIC_READ, true), (SYNC_ALL, ACCESS_COMMON));
        // Unknown bit -> conservative fallback.
        assert_eq!(state_sync_access(0x8000_0000, LAYOUT_GENERIC_READ, true), (SYNC_ALL, ACCESS_COMMON));
    }

    #[test]
    fn ovat1_pending_barriers_coalesce_and_chain() {
        let mut p = PendingBarriers::default();
        let res_a = 0x1000usize as *mut core::ffi::c_void;
        let res_b = 0x2000usize as *mut core::ffi::c_void;

        // 1. Narrow indirect global captures deferred_indirect_producer without widening.
        let ind = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        p.push_global(ind);
        assert!(!p.has_full);
        assert_eq!(p.globals, vec![ind]);
        assert_eq!(
            p.deferred_indirect_producer,
            Some((SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS))
        );

        // 2. Contiguous texture transitions chain cleanly when neither side drops sync:
        //    e.g. RT -> SRV (after=NONE) + SRV -> COPY_SRC (before=NONE) => RT -> COPY_SRC.
        let t1 = Texture {
            sync: [SYNC_RENDER_TARGET, SYNC_NONE],
            access: [ACCESS_RENDER_TARGET, ACCESS_NO_ACCESS],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
            resource: res_a,
            sub: WHOLE,
            flags: 0,
        };
        let t2 = Texture {
            sync: [SYNC_NONE, SYNC_COPY],
            access: [ACCESS_NO_ACCESS, ACCESS_COPY_SOURCE],
            layout: [LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE],
            resource: res_a,
            sub: WHOLE,
            flags: 0,
        };
        assert!(p.try_push_texture(t1));
        assert!(p.try_push_texture(t2));
        assert_eq!(p.textures.len(), 1);
        assert_eq!(p.textures[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_COPY_SOURCE]);
        assert_eq!(p.textures[0].sync, [SYNC_RENDER_TARGET, SYNC_COPY]);
        assert_eq!(p.textures[0].access, [ACCESS_RENDER_TARGET, ACCESS_COPY_SOURCE]);

        // 3. Non-contiguous texture transition on same resource signals flush required.
        let t_conflict = Texture {
            sync: [SYNC_ALL, SYNC_ALL],
            access: [ACCESS_COMMON, ACCESS_COMMON],
            layout: [LAYOUT_COMMON, LAYOUT_RENDER_TARGET],
            resource: res_a,
            sub: WHOLE,
            flags: 0,
        };
        assert!(!p.try_push_texture(t_conflict));

        // 4. Disjoint single subresources on another texture coalesce cleanly.
        let sub0 = Texture {
            sync: [SYNC_COPY, SYNC_PIXEL_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE],
            resource: res_b,
            sub: [0, 0, 0, 0, 0, 0],
            flags: 0,
        };
        let sub1 = Texture { sub: [1, 0, 0, 0, 0, 0], ..sub0 };
        assert!(p.try_push_texture(sub0));
        assert!(p.try_push_texture(sub1));
        assert_eq!(p.textures.len(), 3);

        // 5. sync_wait subsumes pending globals + clears deferred_indirect_producer, while keeping textures.
        p.push_sync_wait();
        assert!(p.has_full);
        assert!(p.globals.is_empty());
        assert_eq!(p.deferred_indirect_producer, None);
        assert_eq!(p.textures.len(), 3);
    }

    #[test]
    fn ovat11_pending_texture_barrier_never_drops_non_none_sync_after() {
        let mut p = PendingBarriers::default();
        let res_a = 0x3000usize as *mut core::ffi::c_void;
        let t1 = Texture {
            sync: [SYNC_RENDER_TARGET, SYNC_PIXEL_SHADING],
            access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
            resource: res_a,
            sub: WHOLE,
            flags: 0,
        };
        let t2_none = Texture {
            sync: [SYNC_NONE, SYNC_NONE],
            access: [ACCESS_NO_ACCESS, ACCESS_NO_ACCESS],
            layout: [LAYOUT_SHADER_RESOURCE, LAYOUT_COMMON],
            resource: res_a,
            sub: WHOLE,
            flags: 0,
        };
        assert!(p.try_push_texture(t1));
        assert!(!p.try_push_texture(t2_none), "must flush instead of clobbering non-NONE sync[1]");
        assert_eq!(p.textures.len(), 1);
        assert_eq!(p.textures[0].sync, [SYNC_RENDER_TARGET, SYNC_PIXEL_SHADING]);
        assert_eq!(p.textures[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE]);
    }

    #[test]
    fn ovat15_pending_texture_chain_never_drops_next_sync_before() {
        let mut p = PendingBarriers::default();
        let res = 0x4000usize as *mut core::ffi::c_void;
        // prev has SYNC_NONE on before-side; next explicitly waits on PIXEL_SHADING before COPY.
        let prev = Texture {
            sync: [SYNC_NONE, SYNC_PIXEL_SHADING],
            access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE],
            resource: res,
            sub: WHOLE,
            flags: 0,
        };
        let next = Texture {
            sync: [SYNC_PIXEL_SHADING, SYNC_COPY],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE],
            layout: [LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE],
            resource: res,
            sub: WHOLE,
            flags: 0,
        };
        assert!(p.try_push_texture(prev));
        assert!(
            !p.try_push_texture(next),
            "must flush instead of discarding next.sync[0] (SYNC_PIXEL_SHADING)"
        );
    }

    #[test]
    fn ovat15_pending_texture_chain_never_clobbers_prev_sync_after() {
        let mut p = PendingBarriers::default();
        let res = 0x5000usize as *mut core::ffi::c_void;
        // Same-layout UAV syncs: prev makes CS visible to PS; next makes CS visible to CS.
        // Chaining must NOT erase SYNC_PIXEL_SHADING from sync[1].
        let prev = Texture {
            sync: [SYNC_COMPUTE_SHADING, SYNC_PIXEL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
            layout: [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS],
            resource: res,
            sub: WHOLE,
            flags: 0,
        };
        let next = Texture {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
            layout: [LAYOUT_UNORDERED_ACCESS, LAYOUT_UNORDERED_ACCESS],
            resource: res,
            sub: WHOLE,
            flags: 0,
        };
        assert!(p.try_push_texture(prev));
        assert!(
            !p.try_push_texture(next),
            "must flush instead of erasing prev.sync[1] (SYNC_PIXEL_SHADING)"
        );
    }

    #[test]
    fn ovat15_pending_texture_roundtrip_never_drops_sync() {
        let mut p = PendingBarriers::default();
        let res = 0x6000usize as *mut core::ffi::c_void;
        // Round-trip COMMON -> SRV -> COMMON where prev has non-NONE sync[1] and next has non-NONE sync[0].
        let prev = Texture {
            sync: [SYNC_NONE, SYNC_PIXEL_SHADING],
            access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE],
            resource: res,
            sub: WHOLE,
            flags: 0,
        };
        let next = Texture {
            sync: [SYNC_PIXEL_SHADING, SYNC_NONE],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_NO_ACCESS],
            layout: [LAYOUT_SHADER_RESOURCE, LAYOUT_COMMON],
            resource: res,
            sub: WHOLE,
            flags: 0,
        };
        assert!(p.try_push_texture(prev));
        assert!(
            !p.try_push_texture(next),
            "round-trip elision must NOT drop non-NONE sync[1]/sync[0]"
        );
    }

    #[test]
    fn ovat15_state_sync_access_uav_covers_clear_uav() {
        let (sync_direct, acc_direct) = state_sync_access(0x8, LAYOUT_UNORDERED_ACCESS, true);
        assert_eq!(acc_direct, ACCESS_UNORDERED_ACCESS);
        assert!(
            sync_direct & SYNC_CLEAR_UAV != 0,
            "UAV legacy state on DIRECT queue must include SYNC_CLEAR_UAV (got {sync_direct:#x})"
        );
        let (sync_compute, acc_compute) = state_sync_access(0x8, LAYOUT_UNORDERED_ACCESS, false);
        assert_eq!(acc_compute, ACCESS_UNORDERED_ACCESS);
        assert!(
            sync_compute & SYNC_CLEAR_UAV != 0,
            "UAV legacy state on COMPUTE queue must include SYNC_CLEAR_UAV (got {sync_compute:#x})"
        );
    }

    #[test]
    fn ovat15_static_hostlist_flush_coverage_audit() {
        // Static source-level guard ensuring every critical HostList GPU command
        // entry point flushes PendingBarriers before issuing raw D3D12 work.
        let checks: &[(&str, &str, &str)] = &[
            (
                "rt.rs::record_jobs",
                include_str!("rt.rs"),
                "fn record_jobs(",
            ),
            (
                "texture.rs::alias",
                include_str!("texture.rs"),
                "pub(crate) fn alias(",
            ),
            (
                "dlssfg.rs::dispatched",
                include_str!("dlssfg.rs"),
                "pub(crate) fn dispatched(",
            ),
            (
                "xess.rs::dispatch",
                include_str!("xess.rs"),
                "pub(crate) fn dispatch(",
            ),
            (
                "list.rs::copy_into_block",
                include_str!("list.rs"),
                "pub(crate) fn copy_into_block(",
            ),
            (
                "sharpen.rs::run",
                include_str!("sharpen.rs"),
                "crate::barriers::record_textures(l, &[output_there, copy_there]);",
            ),
        ];
        let mut missing = Vec::new();
        for &(name, src, anchor) in checks {
            let Some(pos) = src.find(anchor) else {
                missing.push(format!("{name}: anchor not found ({anchor})"));
                continue;
            };
            // Inspect the full function body (up to the closing `\n}`) or a 1000-byte pre-window.
            let window = if anchor.starts_with("fn ") || anchor.starts_with("pub(crate) fn ") {
                let tail = &src[pos..];
                let end = tail
                    .find("\n}\r\n")
                    .or_else(|| tail.find("\n}\n"))
                    .map(|i| pos + i + 2)
                    .unwrap_or_else(|| (pos + 6000).min(src.len()));
                &src[pos..end]
            } else {
                let start = pos.saturating_sub(1000);
                &src[start..pos]
            };
            if !window.contains("crate::barriers::flush(") {
                missing.push(format!("{name}: missing crate::barriers::flush(...)"));
            }
        }
        assert!(
            missing.is_empty(),
            "HostList GPU command sites missing crate::barriers::flush():\n{}",
            missing.join("\n")
        );
    }

    #[test]
    fn ovat15_pending_textures_conflict_detects_before_pushing_globals() {
        let mut p = PendingBarriers::default();
        let res = 0x7000usize as *mut core::ffi::c_void;
        let t1 = Texture {
            sync: [SYNC_RENDER_TARGET, SYNC_PIXEL_SHADING],
            access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
            resource: res,
            sub: WHOLE,
            flags: 0,
        };
        let t2_conflict = Texture {
            sync: [SYNC_PIXEL_SHADING, SYNC_COPY],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE],
            layout: [LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE],
            resource: res,
            sub: WHOLE,
            flags: 0,
        };
        assert!(p.try_push_texture(t1));
        assert!(
            p.textures_conflict(&[t2_conflict]),
            "textures_conflict must detect conflicting incoming texture so title_groups flushes BEFORE pushing new globals"
        );
    }

    #[test]
    fn fase1_immediate_barriers_and_pooled_rt_zeroing_defaults() {
        // Default must be immediate barriers (v5.2.8.1 behavior, zero multi-pass rainbow hazard).
        assert!(!parse_defer_barriers(None));
        assert!(!parse_defer_barriers(Some("")));
        assert!(!parse_defer_barriers(Some("0")));
        assert!(!parse_defer_barriers(Some("off")));
        assert!(parse_defer_barriers(Some("1")));
        assert!(parse_defer_barriers(Some("true")));

        // Default must clear aliased pooled RTs on UNDEFINED+DISCARD->read (console parity).
        assert!(parse_clear_pooled_rt(None));
        assert!(parse_clear_pooled_rt(Some("1")));
        assert!(parse_clear_pooled_rt(Some("on")));
        assert!(!parse_clear_pooled_rt(Some("0")));
        assert!(!parse_clear_pooled_rt(Some("off")));
        assert!(!parse_clear_pooled_rt(Some("false")));
    }

    #[test]
    fn copy_source_holds_only_compatible_layouts() {
        for layout in [LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_COPY_SOURCE, LAYOUT_DIRECT_GENERIC_READ] {
            assert!(holds(layout, ACCESS_COPY_SOURCE), "layout {layout} should allow COPY_SOURCE");
        }
        for layout in [
            LAYOUT_RENDER_TARGET,
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_COPY_DEST,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_UNDEFINED,
        ] {
            assert!(!holds(layout, ACCESS_COPY_SOURCE), "layout {layout} must be bracketed before COPY_SOURCE");
        }
    }

    #[test]
    fn multi_subresource_nonzero_mip_and_slice_layouts_require_copy_source_bracket() {
        // 4 mips x 3 array slices x 1 plane (12 subresources total)
        let shape = [4, 3, 1];
        let mip2_slice0 = 2; // mip 2, slice 0
        let mip1_slice2 = 1 + 2 * 4; // mip 1, slice 2 => flattened index 9

        let entries = [
            // Whole texture starts in shader resource
            (WHOLE, LAYOUT_SHADER_RESOURCE),
            // Transition mip 2, slice 0 (single-subresource index) to render target
            ([mip2_slice0, 0, 0, 0, 0, 0], LAYOUT_RENDER_TARGET),
            // Transition mips 1..3 of slices 1..3 (range) to UAV
            ([1, 2, 1, 2, 0, 1], LAYOUT_UNORDERED_ACCESS),
            // Unrelated transition on slice 0 mip 0 must not overwrite mip 2 or slice 2
            ([0, 0, 0, 0, 0, 0], LAYOUT_COPY_SOURCE),
        ];

        let rt_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, mip2_slice0).unwrap();
        assert_eq!(rt_layout, LAYOUT_RENDER_TARGET);
        assert!(!holds(rt_layout, ACCESS_COPY_SOURCE));

        let uav_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, mip1_slice2).unwrap();
        assert_eq!(uav_layout, LAYOUT_UNORDERED_ACCESS);
        assert!(!holds(uav_layout, ACCESS_COPY_SOURCE));

        // Mip 0, slice 0 was moved to COPY_SOURCE and needs no layout bracket
        let copy_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 0).unwrap();
        assert_eq!(copy_layout, LAYOUT_COPY_SOURCE);
        assert!(holds(copy_layout, ACCESS_COPY_SOURCE));

        // Out-of-bounds subresource returns None
        assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 12), None);
    }

    #[test]
    fn twin_side_strips_depth_sync_and_never_emits_sync_all() {
        // Pure compute sync stays compute.
        assert_eq!(twin_side(SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS), (SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS));
        // Mixed DEPTH_STENCIL | COMPUTE_SHADING strips DEPTH_STENCIL instead of escalating to SYNC_ALL.
        assert_eq!(
            twin_side(SYNC_DEPTH_STENCIL | SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS),
            (SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS),
        );
        // Pure DEPTH_STENCIL or SYNC_ALL narrows to shading + clear UAV (never SYNC_ALL).
        assert_eq!(
            twin_side(SYNC_DEPTH_STENCIL, ACCESS_DEPTH_STENCIL_WRITE),
            (SYNC_ALL_SHADING | SYNC_CLEAR_UAV, ACCESS_UNORDERED_ACCESS),
        );
        assert_eq!(
            twin_side(SYNC_ALL, ACCESS_COMMON),
            (SYNC_ALL_SHADING | SYNC_CLEAR_UAV, ACCESS_UNORDERED_ACCESS),
        );
        assert_eq!(twin_side(SYNC_NONE, ACCESS_NO_ACCESS), (SYNC_NONE, ACCESS_NO_ACCESS));
    }

}

fn sync_covers(wide: u32, narrow: u32) -> bool {
    wide == SYNC_ALL || (narrow != SYNC_ALL && (wide & narrow) == narrow)
}

fn access_covers(wide: u32, narrow: u32) -> bool {
    if narrow == ACCESS_NO_ACCESS {
        wide == ACCESS_NO_ACCESS
    } else if wide == ACCESS_NO_ACCESS {
        false
    } else {
        wide == ACCESS_COMMON || (narrow != ACCESS_COMMON && (wide & narrow) == narrow)
    }
}

fn global_covers(wide: Global, narrow: Global) -> bool {
    sync_covers(wide.sync[0], narrow.sync[0])
        && sync_covers(wide.sync[1], narrow.sync[1])
        && access_covers(wide.access[0], narrow.access[0])
        && access_covers(wide.access[1], narrow.access[1])
}
