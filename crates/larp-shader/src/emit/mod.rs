// SPDX-License-Identifier: GPL-3.0-or-later
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
//! DXIL emission (decision 0003, step 3): a console vertex, pixel, compute
//! or mesh shader as a PC DXIL container (SM 6.6) that host D3D12 accepts.
//! Compute shaders keep the console's thread-group size; one that depends
//! on the lane layout (cross-lane operations) declares the console's wave
//! size (`WaveSize`), so the host device must support it.
//!
//! What the host binds for a translated shader ([`HostShader`]):
//!
//! * **User data** at `b0, space 0` (32-bit root constants or a constant
//!   buffer, per stage): dword `index` holds a root parameter's value, as
//!   [`UserData`] lists. A root-constant dword is the constant. A view
//!   table (CBV/SRV/UAV) is the byte offset of its list in
//!   `t<`[`SLOT_TABLES`]`>` times 8 (below); a sampler table is the byte
//!   offset of its first descriptor in its heap, the descriptor index times
//!   16 (the console's descriptor size). The code adds offsets in the
//!   console's units (32 bytes a view descriptor, 16 a sampler). The heap
//!   bases of dynamic resources are 0 and not listed.
//! * **Descriptors** through SM 6.6 `ResourceDescriptorHeap[]` and
//!   `SamplerDescriptorHeap[]`. The root signature needs
//!   `CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED` and `SAMPLER_HEAP_DIRECTLY_INDEXED`.
//!   - A view descriptor loaded through a root parameter of type `Table` is
//!     the view at the heap slot the host wrote in dword (address / 32) of
//!     the raw buffer `t<`[`SLOT_TABLES`]`>` in [`ROOT_CBV_SPACE`] (listed
//!     in [`HostShader::root_srvs`]): the stage's lists of host view slots,
//!     one per view table.
//!   - A table's constant view is no descriptor of its own: the dword of
//!     its list says where its constants lie, in the raw view of the title
//!     memory the card reads in place ([`heap_view_slot`], by offset:
//!     [`CONSTANTS_IN_HEAP`]) or at the start of a raw view the host made
//!     for them, and the scalar loads of the console code read raw bytes
//!     there.
//!   - A sampler descriptor through a table, and any descriptor through the
//!     heap itself (root types `ResourceHeap`, `SamplerHeap`: an index the
//!     program computes), is at the index the console address gives: the
//!     host heaps keep the title's order for the title's own slots. A
//!     computed view index is clamped to [`view_title_limit`], the null
//!     slot that ends the title's slots in the host heap.
//! * **Immediate samplers** as static samplers `s<n>, space 0`, `n` the
//!   position in [`HostShader::samplers`] (the console sampler words) and
//!   [`HostShader::static_samplers`] (the same decoded into a D3D12 static
//!   sampler description). Comparison sampling: an
//!   immediate sampler it uses has a comparison filter there (bit 0x80);
//!   a heap sampler it uses must be a comparison sampler on the host.
//! * **Root CBVs and root SRVs** (raw buffers) as root descriptors
//!   `b<i>` / `t<i>` in [`ROOT_CBV_SPACE`], `i` the title's root parameter
//!   index ([`HostShader::root_cbvs`], [`HostShader::root_srvs`]); the
//!   address the title sets is the buffer's.
//! * **Vertex fetch**. The title's mesh and
//!   vertex programs fetch vertices themselves with typed-format loads
//!   (`tbuffer_load_format_*`): the format (8_8_8_8 unorm, 16_16 snorm,
//!   2_10_10_10 unorm, 8_8_8_8 and 16_16_16_16 uint...) is in the
//!   instruction, so the translation reads raw bytes and converts them
//!   itself. Their descriptors are built around a root SRV (stride 1, no
//!   record limit): the host binds the root SRV `t<slot>` above with the
//!   address the title sets, nothing more. The vertex index, the stride
//!   and the attribute offset are the shader's own arithmetic on data in
//!   that buffer (per-stream headers), not descriptor fields.
//! * **Buffer views in the heap** are declared by how the shader reads
//!   them: raw (ByteAddressBuffer) for dword loads and stores, atomics and
//!   typed-format loads without an index; structured with the used-resource
//!   entry's stride when indexed; typed with four 32-bit float channels for
//!   `buffer_load_format_*` and `buffer_store_format_*`. The host's view at
//!   that index must be of that kind and start at the console descriptor's
//!   base address (raw: `R32_TYPELESS` with the raw flag), whatever kind the
//!   title's view description says. Typed-format loads from heap
//!   descriptors (1,024 world compute programs, ray-tracing material
//!   resolves) read raw views this way.
//!
//! * **Texture atomics** use a scalar integer UAV. The host binds R32_UINT
//!   for 32-bit operations and R32G32_UINT for 64-bit operations. The latter
//!   require SM 6.6 atomic support on typed and descriptor-heap resources.
//!
//! Entry points: [`translate`] (container bytes as the title passes them
//! at pipeline creation → [`HostShader`]), [`emit`] (the same with the
//! earlier stages already run). The root constants of each stage must
//! cover [`HostShader::user_data_dwords`]. Stability: these types and the
//! binding scheme are what pipeline creation builds on; changes are
//! announced.
//! * **Signatures** as the console container has them (same semantics,
//!   registers and masks), so the input layout and stage linking are the
//!   title's; pixel outputs are plain 32-bit values.
//! * **Mesh shaders** ([`HwStage::Ms`], `ms_6_6`): user data and
//!   descriptors as above (the root constants visible to the mesh stage);
//!   the pipeline is a mesh pipeline (pipeline-state stream, no input
//!   layout) with the title's pixel shader. The thread group is the
//!   console's in lanes (`[numthreads]` in the DXIL), the vertex and
//!   primitive maxima its own, triangles only, no wave size required. The
//!   console numbers groups in x only: the draw path passes the title's
//!   count as `DispatchMesh(x, 1, 1)`. Per-primitive outputs (`PSG1`) are
//!   the console's, without `SV_PrimitiveID` and `SV_CullPrimitive` (the
//!   console never exports them).
//! * **Rectangle lists** ([`rect_list_gs`], `gs_6_6`): the console draws a
//!   rectangle from three vertices; the host has no such topology. A
//!   pipeline the title makes for rectangles (topology type 19) gets a
//!   geometry shader of ours between the translated vertex and pixel
//!   shaders and draws triangle lists with the title's own vertex counts.
//!   It binds nothing.

mod abi;
mod alike;
mod bitcode;
/// The wave-wide retry of SCC joined behind a per-lane skip, by thread-group size.
#[cfg(test)]
mod widen_tests;
/// Values from a mesh to a pixel program through memory ([`translate_through_memory`]), over the
/// title's own programs.
#[cfg(test)]
mod through_memory_tests;
#[cfg(test)]
mod mesh_ls32_tests;
#[cfg(test)]
mod partial_wave_tests;
/// Synthetic one-wave compute programs on a simulated 32-lane host: the lane-pair retry for a
/// group barrier in a loop and for several returning LDS counter atomics (LarpCity #6131).
#[cfg(test)]
mod buffer_tests;
pub(crate) mod by_hash;
pub use by_hash::{classifier_uint, code_key, rules_for};
pub mod sites;
mod container;
mod counted;
/// (12-19, M5 step 2) The decode of a table record to its list word, as plain functions; not emitted yet.
pub mod direct;
mod f16native;
#[cfg(feature = "host")]
pub mod host;
mod interphigh;
mod lower;
mod made;
mod meshexact;
mod own_bits;
mod postfx;
pub use postfx::{Strips, postfx_strips_for, with_postfx_strips};
mod rect;
mod sampler;
mod shader;
mod threading;
pub mod validator;
mod wave;

use crate::dxbc::{Container, FourCC};
use crate::native::{HwStage, NativeProgram, RootType};
use crate::{ShaderError, io, ir, resource, structure};

pub use sampler::StaticSampler;
pub use lower::{
    host_float_bits, host_max_wave, host_uses_wave32, set_host_max_wave, host_nvidia,
    set_host_nvidia, promote_bindings_enabled, root_budget_guard, with_promote_cbvs_disabled,
};
pub use lower::{bvh_fences_enabled, coherent_views_enabled, heap_first_lane_enabled, host_is_amd, set_host_amd};
pub use lower::{host_is_rdna2, set_host_rdna2};
pub use lower::{direct_tables_asked, direct_tables_enabled, with_direct_tables};
// 12-20 N5 begin
/// 12-20. Each native table has one root word. The slot names the title
/// parameter and dword gives the number of descriptors to check from it.
pub const USER_NATIVE_VIEWS: u32 = 0x10c;
pub const USER_NATIVE_SAMPLERS: u32 = 0x10d;
/// 12-20. The native form reads title memory by address through one raw
/// root UAV, `SLOT_NATIVE_MEMORY` in the root-buffer space: a view of the
/// card buffer that holds the title's graphics heap. The shader finds a
/// byte as its address less the window's start. Three user words say the
/// window: dword 0 and 1 are the start's low and high halves and dword 2
/// is its length in bytes. The host sets them and the view in one step.
pub const SLOT_NATIVE_MEMORY: u8 = 254;
pub const USER_NATIVE_MEMORY: u32 = 0x10e;
/// 12-20 (N5 step 4). Words the native form clamps a computed table index
/// with. Dword 0 is the host view heap's count of title slots (the slot
/// after them is a null view), dword 1 the count of title slots that have an
/// alternate view (they follow that null slot, one null slot ends them) and
/// dword 2 the last slot of the host sampler heap. The host gives each from
/// the heap it has bound, or the draw has no native form.
/// 12-20 (types). Dword 3 is the heap slot of the raw view of the host's
/// per-slot tables: the shifts (dword `i` for slot `i`, a null one after the
/// last) and then the records of what each slot holds (stride and integer
/// format of a buffer view, dword `limit + 1 + i`), for a program that
/// branches on what a heap-root view holds.
pub const USER_NATIVE_HEAP: u32 = 0x10f;
/// 12-20 (N5 step 4). A table's second word, for a program that reads the
/// table with an index it computes: the same value as the table's word
/// (`USER_NATIVE_VIEWS`, `USER_NATIVE_SAMPLERS`), but no span is known. The
/// host checks no span for it and the index is clamped in the shader instead.
/// The reads at fixed places keep their own word and their checked span.
pub const USER_NATIVE_VIEWS_ANY: u32 = 0x110;
pub const USER_NATIVE_SAMPLERS_ANY: u32 = 0x111;
/// 12-20 (n5e). A program that reads descriptors through a heap root (the
/// whole heap, indexed by a number it computes) asks for this word: dword 0
/// for the view heap, 1 for the sampler heap. The host gives 0 and, in doing
/// so, binds the draw on trust: the heap root is the heap that is bound, its
/// slot 0 is the title's heap base, and the shader clamps the index
/// (`USER_NATIVE_HEAP`).
pub const USER_NATIVE_HEAP_ROOT: u32 = 0x112;

/// 12-20. Bit zero of a slot's shift word marks constants in a raw
/// view at the slot itself. The byte shift still occupies bits 2 and 3.
pub const NATIVE_RAW_CBV: u32 = 1;

/// 12-20. The compiler and the device must agree even when the pack
/// is built offline. Only the unbounded heap has the per-slot words.
pub fn native_raw_cbv() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_RAW_CBV.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        ["LARP_NATIVE_CBV", "LARP_NATIVE_UNBOUND"].iter()
            .all(|name| std::env::var(name).is_ok_and(|v| v.trim() == "1"))
    })
}

/// Keep fixed table constants on the same data path as a promoted
/// CBV in the listed form. Other descriptors still use the native heaps.
pub fn native_cbv_snapshot() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_CBV_SNAPSHOT.get() {
        return on && native_raw_cbv();
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    native_raw_cbv() && *ON.get_or_init(|| std::env::var("LARP_NATIVE_CBV_SNAPSHOT").is_ok_and(|v| v.trim() == "1"))
}

/// All table CBV reads in a native translation must have a root binding.
/// Shared with the heap writer and the offline native shader cache.
pub fn native_cbv_root() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_CBV_ROOT.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_NATIVE_CBV_ROOT").is_ok_and(|v| v.trim() == "1"))
}

const CBV_ROOT_BUDGET: &str = "native form: table root CBVs exceed 64 DWORDs";

/// 12-20 (rawbuf). Whether the host makes every structured and raw buffer view
/// a raw view of its bytes (`LARP_NATIVE_RAWBUF=1`, which needs
/// `LARP_NATIVE_UNBOUND=1` and `LARP_NATIVE_DESC=1` too). The native form then
/// reads the slot's own view for any untyped buffer access, at the byte
/// `index * stride + remainder + byte`, and has no twin to look for. The
/// remainder is in bits 2..3 of the slot's word, beside the raw constant tag
/// ([`NATIVE_RAW_CBV`], bit 0) of `LARP_NATIVE_CBV`, which the form reads as
/// before. Asked of the environment once; the host applies the same rule to its heaps.
pub fn native_rawbuf_asked() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_RAWBUF.get() {
        return on;
    }
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        let on = |name: &str| std::env::var(name).is_ok_and(|v| v.trim() == "1");
        on("LARP_NATIVE_DESC") && on("LARP_NATIVE_UNBOUND") && on("LARP_NATIVE_RAWBUF")
    })
}

/// 12-20 (rawbuf). [`native_rawbuf_asked`] for a translation made in the native form.
fn native_rawbuf() -> bool {
    NATIVE_BIND.get() && native_rawbuf_asked()
}

thread_local! {
    static NATIVE_BIND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    #[cfg(test)]
    static TEST_RAW_CBV: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    #[cfg(test)]
    static TEST_CBV_SNAPSHOT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    #[cfg(test)]
    static TEST_CBV_ROOT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// For tests on this thread: whether the raw buffer form is asked, whatever the environment says.
    #[cfg(test)]
    static TEST_RAWBUF: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// 12-20 (rawbuf, tests). Runs `f` with the raw buffer form asked or not.
#[cfg(test)]
pub(crate) fn with_test_rawbuf<R>(on: bool, f: impl FnOnce() -> R) -> R {
    crate::with_translation_setting(&TEST_RAWBUF, Some(on), f)
}

/// 12-20. Only the separate native cache entry asks for this form.
pub fn with_native_bind<R>(f: impl FnOnce() -> R) -> R {
    crate::with_translation_setting(&NATIVE_BIND, true, || {
        with_direct_tables(false, || with_promote_cbvs_disabled(f))
    })
}

/// 12-20 (n5e). The last user-word code of the ray-tracing structure views.
const RTAS_LAST: u32 = sites::USER_RTAS + sites::RTAS_VIEWS as u32 - 1;

/// 12-20. Why a lowered program cannot take the native form, if it cannot.
/// Only fixed table CBVs may be promoted in this form.
fn native_refusal(shader: &HostShader, layout: &[crate::native::RootParam]) -> Option<&'static str> {
    if native_cbv_root() {
        // Native UAVs, like CBVs and SRVs, are root descriptors. The listed
        // form's root_dwords() charges only one word for a title UAV table.
        let views = shader.root_cbvs.len() + shader.root_srvs.len() + shader.root_uavs.len();
        if shader.user_data_dwords() + 2 * views as u32 > ROOT_SIGNATURE_DWORDS {
            return Some(CBV_ROOT_BUDGET);
        }
        if shader.constant_reads.iter().any(|&(slot, dw, ..)| {
            dw % 8 != 0 || !shader.promoted_cbvs.iter().any(|&(_, s, e)| (s, e) == (slot, dw / 8))
        }) {
            return Some("native form: a table CBV without a root binding");
        }
    }
    if shader.has_promotions() {
        // 12-20 (snapshot, all stages): any stage's fixed constants.
        let snapshots_only = (native_cbv_root() || native_cbv_snapshot())
            && shader.promoted_srvs.is_empty()
            && shader.promoted_table_srvs.is_empty()
            && shader.promoted_table_uavs.is_empty()
            && shader.promoted_samplers.is_empty()
            && shader.promoted_cbvs.iter().all(|&(reg, slot, entry)| {
                reg >= PROMOTED_CBV_BASE
                    && shader.root_cbvs.contains(&reg)
                    && layout.iter().any(|p| p.slot == slot && p.root == RootType::Table)
                    && shader.user_data.iter().any(|u| {
                        u.slot == slot && u.root == RootType::Other(USER_NATIVE_VIEWS) && entry < u.dword
                    })
            });
        if !snapshots_only {
            return Some("native form: a promoted binding");
        }
    }
    if shader.direct_tables {
        return Some("native form: a direct table");
    }
    let title_view = |slot: u8| slot < 64 && layout.iter().any(|p| p.slot == slot && p.root == RootType::Descriptor);
    // The window of native memory is our own register: no title root may share it.
    let window = |slot: u8| slot == SLOT_NATIVE_MEMORY && !layout.iter().any(|p| p.slot == slot);
    if !shader.root_cbvs.iter().all(|&slot| title_view(slot) || shader.promoted_cbvs.iter().any(|p| p.0 == slot))
        || !shader.root_srvs.iter().all(|&slot| title_view(slot))
    {
        return Some("native form: a private root view of the converter");
    }
    if !shader.root_uavs.iter().all(|&slot| title_view(slot) || window(slot)) {
        return Some("native form: a private root view of the converter");
    }
    if !shader.root_indexed_views.is_empty() {
        return Some("native form: a view picked from root state at bind time");
    }
    if !shader.half_views.is_empty() {
        return Some("native form: a sixteen-bit view of a table place");
    }
    for u in &shader.user_data {
        let known = match u.root {
            RootType::Constants => true,
            // 12-20 (n5e). A table's base read as a number is the title's own
            // address of the table, low then high dword: the host knows both.
            RootType::Table => u.dword < 2,
            RootType::Other(USER_NATIVE_HEAP_ROOT) => u.dword < 2,
            RootType::Other(
                sites::USER_RTAS..=RTAS_LAST,
            ) => return Some("native form: a ray-tracing structure view word"),
            RootType::Other(USER_PROMOTED_SRV_SHIFTS | USER_VIEW_BIAS) => {
                return Some("native form: a promoted view's shift or bias word");
            }
            RootType::Other(
                USER_NATIVE_VIEWS
                | USER_NATIVE_SAMPLERS
                | USER_NATIVE_VIEWS_ANY
                | USER_NATIVE_SAMPLERS_ANY
                | USER_ZERO
                | USER_GROUP_BASE
                | USER_QUAD_MASK,
            ) => true,
            RootType::Other(USER_NATIVE_HEAP) => u.dword < 4,
            // Only with its window: the words say where it is.
            RootType::Other(USER_NATIVE_MEMORY) => shader.root_uavs.contains(&SLOT_NATIVE_MEMORY) && u.dword < 3,
            RootType::Other(code) if (USER_VIEW_ADDRESS..=USER_VIEW_ADDRESS + 1).contains(&code) || code == USER_MEMORY_BASE => {
                return Some("native form: a descriptor or a memory base read as an address");
            }
            _ => false,
        };
        if !known {
            return Some("native form: a private user word of the converter");
        }
    }
    None
}
// 12-20 N5 end
/// The extension marker travels with the selected DXIL (including cache hits
/// and replacements): PSV UAVStructuredWithCounter, u127 space99, StructuredBuffer.
pub fn uses_nvapi_op98(dxil: &[u8]) -> bool {
    fn marker(dxil: &[u8]) -> Option<bool> {
        let container = crate::Container::parse(dxil).ok()?;
        let psv = container.part(crate::FourCC::PSV0)?.data;
        let word = |s: &[u8]| Some(u32::from_le_bytes(s.get(..4)?.try_into().ok()?));
        let table = psv.get(4usize.checked_add(word(psv)? as usize)?..)?;
        let count = word(table)? as usize;
        if count == 0 {
            return Some(false);
        }
        let stride = word(table.get(4..)?)? as usize;
        if stride < 24 {
            return None;
        }
        let records = table.get(8..)?.get(..count.checked_mul(stride)?)?;
        Some(records.chunks_exact(stride).any(|r| {
            [9, sites::NVAPI_SPACE, sites::NVAPI_REGISTER, sites::NVAPI_REGISTER, 12]
                .into_iter()
                .zip(r.chunks_exact(4))
                .all(|(n, bytes)| word(bytes) == Some(n))
        }))
    }
    marker(dxil).unwrap_or(false)
}

pub use lower::{direct_verify_gpu_enabled, with_direct_verify_gpu};
pub use lower::{ieee_mul, native_fp16_enabled, set_host_native_fp16};
pub use rect::rect_list_gs;
pub use shader::{
    BYTES_IN_HEAP, CONSTANTS_IN_HEAP, CONSTANTS_REACH, MEMORY_FAULTS, MEMORY_PAGES,
    PROMOTED_CBV_BASE, PROMOTED_SRV_BASE, PROMOTED_TABLE_SRV_SPACE, ROOT_CBV_SPACE,
    SAMPLER_SPACE, SHIFT_PACK_SHIFT, SLOT_FAULTS, SLOT_MEMORY, SHIFT_STRUCTURE, SLOT_SHIFTS,
    SLOT_STRIDES, SLOT_STRIDES_COUNT, SLOT_STRIDE_CBV, SLOT_TABLES, TABLE_SLOT_MASK,
    USER_DATA_SPACE, USER_GROUP_BASE, USER_MEMORY_BASE, USER_PROMOTED_SRV_SHIFTS,
    USER_QUAD_MASK, USER_ZERO, USER_VIEW_ADDRESS, USER_VIEW_BIAS, VIEW_INTEGER, VIEW_SIGNED,
    VIEW_STRIDE_BITS, heap_view_slot, set_view_heap_limit, set_view_title_limit,
    view_heap_limit, view_title_limit,
    RING_SIZE, SLOT_RING, SLOT_WORDS,
};
pub use shader::{LOOP_REPORT_ENTRIES, loop_report_read, loop_report_slot};
pub use meshexact::{MeshExact, mesh_exact, mesh_exact_setting, summary as mesh_exact_summary};
pub use f16native::{
    F16Native, f16_native, f16_native_live, f16_native_setting,
    program_lines as f16_native_programs, summary as f16_native_summary,
};
pub use interphigh::{
    InterpHigh, interp_high_half, interp_high_half_setting, summary as interp_high_half_summary,
};
pub use shader::{MESH_REPORT_BUCKETS, MESH_REPORT_DWORDS, mesh_report_cell, mesh_report_slot};
pub use shader::{
    DIRECT_DIRECTORY_ENTRIES, DIRECT_FIXED_SLOTS, direct_constants_slot, direct_owner_slot, direct_placed_slot,
    direct_table_slot,
};
pub use shader::{DIRECT_VERIFY_ENTRIES, DIRECT_VERIFY_FIXED_SLOTS, direct_verify_read, direct_verify_slot};

/// The canonical static samplers of the title's shaders and of
/// `shaders/replace`: filter, the three address modes, LOD bias (bits),
/// anisotropy, comparison, border, least and greatest LOD (bits).
///
/// Append only: an entry's index is both its primed NVIDIA place
/// (`larp-gpu`'s `pipeline::samplers`) and its canonical register `s<index>`
/// in the unified root signatures (`LARP_UNIFIED_ROOTS`).
pub const TITLE_SAMPLERS: [[u32; 10]; 27] = [
    [0x15, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x95, 0x4, 0x4, 0x3, 0x0, 0x1, 0x4, 0x2, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x3, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x95, 0x3, 0x3, 0x3, 0x0, 0x1, 0x4, 0x0, 0x0, 0x41400000],
    [0x14, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x1, 0x1, 0x1, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x1, 0x1, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x4, 0x4, 0x4, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x3, 0x3, 0x3, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x3, 0x3, 0x3, 0x0, 0x8, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x1, 0x1, 0x1, 0xbfc00000, 0x2, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
    [0x15, 0x1, 0x1, 0x1, 0xbf000000, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    // #3431: remaining two pixel-shader static samplers (linear mirror, point clamp/clamp/wrap)
    [0x15, 0x2, 0x2, 0x2, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
];

/// Encodes `s` into the 10-word layout of [`TITLE_SAMPLERS`].
pub fn title_sampler_words(s: &StaticSampler) -> [u32; 10] {
    let [u, v, w] = s.address;
    [
        s.filter,
        u,
        v,
        w,
        s.mip_lod_bias.to_bits(),
        s.max_anisotropy,
        s.comparison,
        s.border,
        s.min_lod.to_bits(),
        s.max_lod.to_bits(),
    ]
}

/// Decodes a 10-word entry of [`TITLE_SAMPLERS`] back into a [`StaticSampler`].
pub fn title_static_sampler(w: &[u32; 10]) -> StaticSampler {
    StaticSampler {
        filter: w[0],
        address: [w[1], w[2], w[3]],
        mip_lod_bias: f32::from_bits(w[4]),
        max_anisotropy: w[5],
        comparison: w[6],
        border: w[7],
        min_lod: f32::from_bits(w[8]),
        max_lod: f32::from_bits(w[9]),
    }
}

/// The canonical index in [`TITLE_SAMPLERS`] matching `s`, or `None` if `s` is
/// not in the table.
pub fn title_sampler_index(s: &StaticSampler) -> Option<u32> {
    let w = title_sampler_words(s);
    TITLE_SAMPLERS.iter().position(|t| *t == w).map(|i| i as u32)
}

/// Whether unified root signatures (`LARP_UNIFIED_ROOTS=1`) are opted in.
/// Off by default so existing root-signature and shader-cache behaviour is unchanged.
pub fn unified_roots_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("LARP_UNIFIED_ROOTS").ok().is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
        })
    })
}

/// Whether a translated compute shader reads the words of its lists at a root address
/// ([`SLOT_WORDS`], `bitcode::heap_root`; `LARP_HEAP_AT_ROOT=words`, opt-in, with an NVIDIA card) and not
/// through their view. Part of the translation: the shader cache keys on it (`crate::SWITCHES`). larp's
/// other mode, the title's heap itself at a root address, is not ported: `1`/`on` mean `words` here.
pub fn heap_at_root() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        std::env::var("LARP_HEAP_AT_ROOT").ok().is_some_and(|v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on" | "words")
        })
    }) && host_nvidia()
}

/// The canonical static sampler register `s<reg>` (index in [`TITLE_SAMPLERS`])
/// for every entry of `samplers`, or `None` if any entry is unlisted or two
/// entries map to the same register (which would overlap in DXIL `dx.resources`).
pub fn canonical_sampler_regs(samplers: &[StaticSampler]) -> Option<Vec<u32>> {
    let mut regs = Vec::with_capacity(samplers.len());
    for s in samplers {
        let idx = title_sampler_index(s)?;
        if regs.contains(&idx) {
            return None;
        }
        regs.push(idx);
    }
    Some(regs)
}

/// The loop limit without an override: 2^20.
pub const DEFAULT_LOOP_LIMIT: u32 = lower::LOOP_LIMIT;

/// The iteration count after which a translated loop is left, per lane and
/// per entry into the loop: [`DEFAULT_LOOP_LIMIT`].
///
/// With the `diagnostics` feature, `LARP_SHADER_LOOP_LIMIT` (decimal or
/// `0x` hex, at least 1) sets it instead. A loop that hits the limit in
/// every lane of a full-screen pass still runs for seconds (2^20 times a
/// 4K screen is about 10^13 iterations); a much lower limit shows whether
/// such loops are what makes a frame slow. The value is part of the
/// translation, so the shader cache must key on it (`larp-gpu`'s does).
pub fn loop_limit() -> u32 {
    static LIMIT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        if cfg!(feature = "diagnostics") {
            parse_loop_limit(std::env::var("LARP_SHADER_LOOP_LIMIT").ok().as_deref())
        } else {
            lower::LOOP_LIMIT
        }
    })
}

/// Whether a lane stopped by the iteration limit ([`loop_limit`]) says so:
/// with the `diagnostics` feature and `LARP_LOOP_REPORT` set (not `0`),
/// the back edge that stops it stores the program's hash and the loop
/// header's console offset into the host's report buffer
/// ([`loop_report_slot`], `shader::Shader::report_loop`), and the host says
/// each loop once (`larp-gpu`'s `loopreport`). So one run names every
/// program whose loop ends at the limit and not by its own test: a
/// translation that does not end (a value two host waves do not share), or
/// a count read from data the host has not got. The store changes the
/// translation, so the switch is part of the shader cache's key
/// ([`crate::SWITCHES`]); a pixel program with it writes a view, which the
/// card may run without early depth tests.
pub fn loop_report() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(feature = "diagnostics") && std::env::var_os("LARP_LOOP_REPORT").is_some_and(|v| v != "0")
    })
}

/// Adaptive Wave32 mesh shader `LocalSize=32` folding mode (`LARP_MESH_LS32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MeshLs32 {
    /// Default disabled (`0`/`off`/`false`/`no` or unset): keep console mesh workgroup size (`[128, 1, 1]`).
    Off = 0,
    /// Opt-in adaptive mode (`auto`/`1`/`on`/`true`/`yes`): fold proven lane-independent, zero-LDS,
    /// zero-barrier, zero-UAV-write mesh shaders with compact output storage (`<= 8 KiB`,
    /// e.g. depth/shadow/lightweight geometry) to `[32, 1, 1]` single-warp multi-pass execution,
    /// keeping heavy high-attribute G-Buffer / foliage mesh shaders (`> 8 KiB`) at `[128, 1, 1]`
    /// to preserve SM active-warp latency hiding.
    Auto = 1,
    /// Explicit A/B mode (`all`): fold all proven safe zero-LDS, zero-barrier, zero-UAV-write,
    /// lane-independent mesh shaders regardless of output byte size.
    All = 2,
}

fn parse_mesh_ls32(value: Option<&str>) -> MeshLs32 {
    match value.map(str::trim) {
        Some(v)
            if v.eq_ignore_ascii_case("auto")
                || v.eq_ignore_ascii_case("1")
                || v.eq_ignore_ascii_case("on")
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("yes") =>
        {
            MeshLs32::Auto
        }
        Some(v) if v.eq_ignore_ascii_case("all") => MeshLs32::All,
        _ => MeshLs32::Off,
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_MESH_LS32: std::cell::Cell<Option<MeshLs32>> = const { std::cell::Cell::new(None) };
}

/// `LARP_MESH_LS32` (opt-in, default [`MeshLs32::Off`]; `auto`/`1`/`on`/`true`/`yes` enables
/// adaptive `<= 8 KiB` folding, `all` folds every proven-safe mesh for A/B testing):
/// controls Wave32 single-warp `LocalSize=32` folding for formally-proven-safe mesh shaders.
/// Keyed in the shader cache (`crate::SWITCHES` and `shader_cache::build`).
pub fn mesh_ls32() -> MeshLs32 {
    #[cfg(test)]
    if let Some(mode) = TEST_MESH_LS32.get() {
        return mode;
    }
    static MODE: std::sync::OnceLock<MeshLs32> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| parse_mesh_ls32(std::env::var("LARP_MESH_LS32").ok().as_deref()))
}

/// Use the host's float multiply for the legacy multiply family.
const FAST_MUL_LEGACY: u32 = 256;

/// Enable LLVM/DXIL fast-math flags (`fast`) on f32 arithmetic and lower
/// f32/f16 max/min, med3, fract, f32-to-f16, and mad/mac to direct hardware
/// DXIL intrinsics instead of multi-instruction NaN/signed-zero/software
/// emulations.
pub(crate) const FAST_FP: u32 = 512;

/// In a program with a float class check, keep the exact legacy multiply
/// only where a class check, an ordered or unordered compare, or a strict
/// output can read the product (its backward cone), and take the host
/// multiply elsewhere as programs without a check do.
pub(crate) const CLASS_CONE_MUL: u32 = 16384;

static RX_9000: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// VGLALALA, vodka-rdna #76. Keep v0.7.0's default pass mask on the
// reported RX 9070 and 9060 families. Don't infer it for unknown PCI IDs.
fn rx_9000_device(vendor: u32, device: u32) -> bool {
    vendor == 0x1002 && matches!(device, 0x7550 | 0x7590)
}

/// Record the selected adapter before preparation or gameplay creates a cache key.
pub fn set_host_rx_9000(vendor: u32, device: u32) -> bool {
    let selected = rx_9000_device(vendor, device);
    RX_9000.store(selected, std::sync::atomic::Ordering::Relaxed);
    selected
}

/// The lowering and clean-up passes that run before DXIL is written.
/// `LARP_SHADER_OPT`:
/// - unset: every pass except fast floating-point math on AMD devices
///   outside the RX 9000 allowlist. `LARP_AMD_FAST_FP=0/1` overrides both
///   fast passes on AMD.
/// - `0`: disable all optional passes.
/// - a number (decimal or `0x` hex): those passes; 1 dead code, 2 constants
///   and identities, 4 one instruction for one value, 8 what a branch taken
///   says about its condition, 16 one read for one place within a block,
///   32 a first-lane read of two host waves without the round that asks
///   which half has a lane (where every lane has one).
///   64 one read for one place of a buffer the program cannot change,
///   over the blocks above it.
///   128 unsigned address bounds and integer cast chains.
///   256 host float multiplication for legacy instructions, including its
///   usual signed-zero and NaN/Inf behavior.
///   512 fast-math flags on f32 binary ops (`fast`), hardware `legacyF32ToF16`,
///   direct `FMax`/`FMin`/`Frac`/`FMad`/`Saturate`, and f32 algebraic folding.
///   1024 native float classification and folds for lane counts, uniform
///   broadcasts, quad differences, float joins, and (with 512) f16 round trips.
///   2048 eliminate per-lane register selects where all uses share a guard,
///   and reuse dominating values exposed by late rewrites.
///   4096 coalescing contiguous raw SRV loads (`WIDE`) and Wave32 cooperative
///   interval scan loop rewriting.
///   8192 raw SRV load reuse across write-free dominated blocks (`DOM_LOADS`).
///
/// Part of the translation: the shader cache keys on it (`larp-gpu`'s
/// does).
pub fn shader_opt() -> u32 {
    // A tool may ask before a device is selected. Cache the parsed options,
    // then choose the effective mask for both translation and the cache key.
    static PASSES: std::sync::OnceLock<ShaderPasses> = std::sync::OnceLock::new();
    let passes = PASSES.get_or_init(|| {
        let mask = std::env::var("LARP_SHADER_OPT").ok();
        let fast = std::env::var("LARP_AMD_FAST_FP").ok();
        ShaderPasses::new(mask.as_deref(), fast.as_deref())
    });
    let mask = if !host_is_amd() {
        passes.other
    } else if RX_9000.load(std::sync::atomic::Ordering::Relaxed) {
        passes.rx_9000
    } else {
        passes.radeon
    };
    // Outside a translation (the caches' keys) this is every program's mask; the few it is not for have a mark in their own rules.
    if by_hash::current_lowering().finite_products { mask & !SPREADS_NO_NUMBERS } else { mask }
}

/// The passes that take what is read for finite: what Radeons before the RX 9000 go without by default, and `by_hash::FINITE_PRODUCTS` on every card.
const SPREADS_NO_NUMBERS: u32 = FAST_FP | FAST_MUL_LEGACY | CLASS_CONE_MUL;

struct ShaderPasses {
    other: u32,
    radeon: u32,
    rx_9000: u32,
}

impl ShaderPasses {
    fn new(mask: Option<&str>, fast: Option<&str>) -> Self {
        let other = shader_passes(mask, fast, false);
        let radeon = shader_passes(mask, fast, true);
        // Both masks already honor an explicit LARP_SHADER_OPT. Only a
        // recognized AMD override should replace the family default.
        let rx_9000 = if lighting_override(fast).is_some() { radeon } else { other };
        Self { other, radeon, rx_9000 }
    }
}

fn lighting_override(value: Option<&str>) -> Option<bool> {
    match value?.trim() {
        s if s == "1" || s.eq_ignore_ascii_case("on") || s.eq_ignore_ascii_case("true") => Some(true),
        s if s == "0" || s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

/// Adapted from VGLALALA/vodka-rdna 91aa79c. Fast math can spread NaN/Inf
/// through indirect lighting on Radeon. On NVIDIA/other GPUs it stays enabled
/// while `by_hash::FINITE_PRODUCTS` (57 denoiser/final-gather/bloom/decal shaders)
/// always remains strictly IEEE-exact via `shader_opt()`.
fn shader_passes(value: Option<&str>, amd_fast: Option<&str>, amd: bool) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    let all = bitcode::opt::ALL | FAST_MUL_LEGACY | FAST_FP | CLASS_CONE_MUL;
    let default = if amd && lighting_override(amd_fast) != Some(true) {
        all & !SPREADS_NO_NUMBERS
    } else {
        all
    };
    parsed.map_or(default, |n| n & all)
}

#[cfg(test)]
#[test]
fn fast_legacy_mul_is_on_by_default_and_can_be_disabled() {
    let parse_shader_opt = |value| shader_passes(value, None, false);
    assert_ne!(parse_shader_opt(None) & FAST_MUL_LEGACY, 0);
    assert_ne!(parse_shader_opt(Some("invalid")) & FAST_MUL_LEGACY, 0);
    assert_eq!(parse_shader_opt(Some("0x100")), FAST_MUL_LEGACY);
    assert_eq!(parse_shader_opt(Some("256")), FAST_MUL_LEGACY);
    assert_eq!(parse_shader_opt(Some("0")), 0);
    assert_eq!(parse_shader_opt(Some("255")) & FAST_MUL_LEGACY, 0);
}

#[cfg(test)]
#[test]
fn fast_fp_is_on_by_default_and_can_be_disabled() {
    let parse_shader_opt = |value| shader_passes(value, None, false);
    assert_ne!(parse_shader_opt(None) & FAST_FP, 0);
    assert_ne!(parse_shader_opt(Some("invalid")) & FAST_FP, 0);
    assert_eq!(parse_shader_opt(Some("0x200")), FAST_FP);
    assert_eq!(parse_shader_opt(Some("512")), FAST_FP);
    assert_eq!(parse_shader_opt(Some("0")), 0);
    assert_eq!(parse_shader_opt(Some("511")) & FAST_FP, 0);
}

#[test]
fn amd_lighting_masks_only_fast_math_unless_explicitly_requested() {
    let all = shader_passes(None, None, false);
    let strict = all & !(FAST_FP | FAST_MUL_LEGACY | CLASS_CONE_MUL);
    assert_ne!(strict, all);
    for mask in [None, Some(""), Some("bogus")] {
        for fast in [None, Some("0"), Some(" OFF "), Some("false"), Some("typo")] {
            assert_eq!(shader_passes(mask, fast, true), strict);
            assert_eq!(shader_passes(mask, fast, false), all);
        }
        for fast in ["1", " on ", "TRUE"] {
            assert_eq!(shader_passes(mask, Some(fast), true), all);
        }
    }
    assert_eq!(shader_passes(Some("0"), Some("1"), true), 0);
    assert_eq!(shader_passes(Some("0x300"), None, true), FAST_FP | FAST_MUL_LEGACY);
    assert_eq!(shader_passes(Some("512"), Some("0"), true), FAST_FP);
}

#[test]
fn rx_9000_passes_preserve_the_release_mask_and_honor_explicit_settings() {
    for id in [0x7550, 0x7590] {
        assert!(rx_9000_device(0x1002, id));
        assert!(!rx_9000_device(0x10de, id));
    }
    for id in [0, 0x73df, 0x73f0, 0x744c, 0x7480, 0x754f, 0x7551, 0x758f, 0x7591, 0x75a0] {
        assert!(!rx_9000_device(0x1002, id));
    }
    let all = shader_passes(None, None, false);
    let strict = all & !(FAST_FP | FAST_MUL_LEGACY | CLASS_CONE_MUL);
    for mask in [None, Some(""), Some("bad")] {
        for fast in [None, Some(""), Some("invalid"), Some("1"), Some(" ON ")] {
            assert_eq!(ShaderPasses::new(mask, fast).rx_9000, all);
        }
        for fast in ["0", "false", " OFF "] {
            let passes = ShaderPasses::new(mask, Some(fast));
            assert_eq!((passes.other, passes.radeon, passes.rx_9000), (all, strict, strict));
        }
    }
    for fast in [None, Some("1"), Some("0")] {
        let passes = ShaderPasses::new(Some("0x100"), fast);
        assert_eq!((passes.other, passes.radeon, passes.rx_9000), (256, 256, 256));
    }
}

/// `LARP_SHADER_LOOP_LIMIT`'s value; the default when it is unset,
/// unreadable or 0.
fn parse_loop_limit(value: Option<&str>) -> u32 {
    let parsed = value
        .map(str::trim)
        .and_then(|v| match v.strip_prefix("0x") {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => v.parse().ok(),
        });
    match parsed {
        Some(n) if n > 0 => n,
        _ => lower::LOOP_LIMIT,
    }
}

/// The digest D3D12 checks in a DXBC container's header (bytes 4..20): the
/// hash of the container's bytes from 20 on, as translations carry it
/// (`container::hash`). For containers made elsewhere (shader replacement).
pub fn container_digest(container: &[u8]) -> [u8; 16] {
    container::hash(container.get(20..).unwrap_or_default())
}

/// A translated shader and what the host binds for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostShader {
    pub stage: HwStage,
    /// The DXIL container, hashed as D3D12 expects.
    pub dxil: Vec<u8>,
    /// The user-data dwords the shader reads.
    pub user_data: Vec<UserData>,
    /// Immediate samplers: the four sampler words of `s<n>`.
    pub samplers: Vec<[u32; 4]>,
    /// The same samplers decoded, `s<n>` at position n: the static sampler
    /// descriptions the host's root signature declares.
    pub static_samplers: Vec<StaticSampler>,
    /// Root CBVs the shader reads: root parameter indices, each bound as
    /// `b<index>` in [`ROOT_CBV_SPACE`].
    pub root_cbvs: Vec<u8>,
    /// Root SRVs (raw buffers) the shader reads: `t<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_srvs: Vec<u8>,
    /// Root UAVs (raw buffers) the shader reads or writes: `u<index>` in
    /// [`ROOT_CBV_SPACE`].
    pub root_uavs: Vec<u8>,
    /// Heap descriptors that can be selected from root state at bind time.
    pub root_indexed_views: Vec<crate::resource::RootIndexedView>,
    /// Table descriptors (root parameter, dword in the table), in order,
    /// whose buffer the shader moves sixteen bits a channel through as
    /// unsigned integers, through an unsigned handle: every access through
    /// the place is a d16
    /// typed access (`buffer_load_format_d16_*`, `buffer_store_format_d16_*`)
    /// or a format load whose result the code reads only as halves, and the
    /// program picks nothing from that table at run time. On the console
    /// those 16 bits move as they are through a 16-bit integer view (the
    /// title's `R16G16B16A16_UINT` and `R16_UINT` buffers) and a 16-bit
    /// float one alike; an unsigned view carries them unchanged, and the
    /// host shows a 16-bit float or signed buffer view at these places as
    /// the unsigned format of the same layout.
    pub half_views: Vec<(u8, u32)>,
    /// The accesses lowered so, for the log.
    pub half_accesses: u32,
    /// A console wave64 compute program run as two host waves of 32 that meet at a group
    /// barrier around its LDS accesses (`lower::Lower::split_lds`): the meetings made, and
    /// those left out where no LDS write can lie since the halves last met
    /// (`lower::lds_left_out`). Zero for every other program.
    pub lds_meetings: [u32; 2],
    /// The tables' constant views the program reads, each one it loads from
    /// a fixed place in a table ([`SLOT_TABLES`]): root parameter, dword of
    /// the view in its table, the end of the bytes it reads there at
    /// offsets fixed in its code, and the number of its reads at offsets
    /// the code computes. For the host's diagnostics: the reads past a
    /// view's size.
    pub constant_reads: Vec<(u8, u32, u32, u32)>,
    /// The table entries (root parameter, entry) whose dword the program
    /// takes as a view's heap slot alone: it reads the view's descriptor as
    /// numbers (its size), reads or writes the view through a handle that
    /// is no raw shader view's, or (for the programs
    /// `by_hash::BOUNDED_SCALAR_READS` names) needs its bounds for a scalar
    /// buffer read at an offset the code computes. With
    /// [`EVERY_ENTRY`] for the entry: any entry of the table (it reaches
    /// the table for such a use at a place its code does not fix). At
    /// every other entry the host may name a buffer view's bytes where they
    /// lie in place of a view ([`BYTES_IN_HEAP`]): the program makes only
    /// raw handles of it, which take the dword either way, or none.
    pub slot_views: Vec<(u8, u32)>,
    /// Static table-bound constant buffers promoted to native root CBVs
    /// (`b<b_reg>` in [`ROOT_CBV_SPACE`]): `(b_reg, table_root_slot, table_entry_index)`.
    pub promoted_cbvs: Vec<(u8, u8, u32)>,
    /// Static read-only constant-offset table buffer SRVs promoted to native root
    /// SRVs (`t<t_reg>` in [`ROOT_CBV_SPACE`]):
    /// `(t_reg, table_root_slot, table_entry_index, max_bytes)`.
    pub promoted_srvs: Vec<(u8, u8, u32, u32)>,
    /// Static read-only table SRVs (dynamic-offset raw buffers and textures/typed buffers)
    /// promoted to 1-DWORD native root descriptor tables (`t<t_reg>` in
    /// [`PROMOTED_TABLE_SRV_SPACE`]):
    /// `(t_reg, table_root_slot, table_entry_index, dxil_shape)` where `dxil_shape` is
    /// `1,2,4,5,6,7,10,11` with bit `0x80` set for unsigned-integer typed views.
    pub promoted_table_srvs: Vec<(u8, u8, u32, u8)>,
    /// How many of [`Self::promoted_table_srvs`], counted from its end, share
    /// one root descriptor table (a *bundle*, `LARP_BUNDLE_TABLE_SRVS`).
    pub promoted_bundle: u8,
    /// Sampler tables bound as root descriptor tables (`s<s_reg>..` in
    /// [`PROMOTED_TABLE_SRV_SPACE`], `LARP_PROMOTE_SAMPLERS`):
    /// `(first_s_reg, table_root_slot, first_entry, count)`.
    pub promoted_samplers: Vec<(u8, u8, u32, u8)>,
    /// Static table UAVs promoted to a 1-DWORD root descriptor table
    /// (`u<u_reg>` in [`PROMOTED_TABLE_SRV_SPACE`], `LARP_PROMOTE_TABLE_UAVS`):
    /// `(u_reg, table_root_slot, table_entry_index, dxil_shape)`.
    pub promoted_table_uavs: Vec<(u8, u8, u32, u8)>,
    /// Number of planned raw table SRVs (`t0..t(base-1)`) ahead of any promoted
    /// raw table UAVs in `USER_PROMOTED_SRV_SHIFTS`.
    pub raw_uav_shift_base: u8,
    /// True when non-heap [`SLOT_TABLES`] words pack `(shift >> 2)` in bits
    /// `28..29` (`SHIFT_PACK_SHIFT`).
    pub packed_shifts: bool,
    /// (12-19, M5 step 3) True when the program reads a view table's
    /// descriptors as the game's own records from the fed heap view and decodes
    /// them itself (`LARP_DIRECT_TABLES`, [`direct`]): it reads no list
    /// ([`SLOT_TABLES`] is not in [`Self::root_srvs`] for them), and a table's
    /// user-data dword is the table's title address less the fed view's first.
    /// False for every translation made without the switch.
    pub direct_tables: bool,
}

/// The entry of [`HostShader::slot_views`] that stands for every entry of
/// its table.
pub const EVERY_ENTRY: u32 = u32::MAX;

/// The most DWORDs a D3D12 root signature holds.
pub const ROOT_SIGNATURE_DWORDS: u32 = 64;

/// The most root-signature DWORDs one stage's parameters may take while it
/// carries promoted bindings (`LARP_ROOT_BUDGET_GUARD`).
pub fn stage_root_cap(stage: HwStage) -> u32 {
    match stage {
        HwStage::Cs => ROOT_SIGNATURE_DWORDS,
        HwStage::Ps => 36,
        _ => 28,
    }
}

/// The root-signature DWORDs of one stage's parameters as `larp-gpu`
/// declares them (`pipeline/host.rs`).
pub fn root_dwords_of(user_dwords: u32, root_cbvs: &[u8], root_srvs: &[u8], root_uavs: &[u8], tables: u32) -> u32 {
    let srvs: u32 = root_srvs.iter().map(|&s| if s == SLOT_TABLES { 1 } else { 2 }).sum();
    let uavs: u32 = root_uavs.iter().map(|&s| if s < 64 { 1 } else { 2 }).sum();
    user_dwords + 2 * root_cbvs.len() as u32 + srvs + uavs + tables
}

impl HostShader {
    /// Size of the user-data buffer the shader declares, in dwords (a
    /// multiple of 4; 0 when it reads none). Root constants must cover it.
    pub fn user_data_dwords(&self) -> u32 {
        let n = self
            .user_data
            .iter()
            .map(|u| u.index + 1)
            .max()
            .unwrap_or(0);
        n.next_multiple_of(4)
    }

    /// The root-signature DWORDs this stage's parameters take ([`root_dwords_of`]).
    pub fn root_dwords(&self) -> u32 {
        root_dwords_of(
            self.user_data_dwords(),
            &self.root_cbvs,
            &self.root_srvs,
            &self.root_uavs,
            promoted_tables_of(
                self.promoted_table_srvs.len(),
                self.promoted_bundle,
                self.promoted_samplers.len(),
                self.promoted_table_uavs.len(),
            ),
        )
    }

    /// The entries of [`Self::promoted_table_srvs`] that have a root
    /// descriptor table each, and those of the bundle ([`Self::promoted_bundle`]).
    pub fn table_srv_split(&self) -> (&[(u8, u8, u32, u8)], &[(u8, u8, u32, u8)]) {
        let n = self.promoted_table_srvs.len();
        let bundled = bundle_len(n, self.promoted_bundle);
        self.promoted_table_srvs.split_at(n - bundled)
    }

    /// The bundle's range: its first register and its descriptor count.
    pub fn bundle_range(&self) -> Option<(u8, u8)> {
        let (_, bundled) = self.table_srv_split();
        let (first, last) = (bundled.first()?.0, bundled.last()?.0);
        Some((first, last.checked_sub(first)?.checked_add(1)?))
    }

    /// Whether any binding of the stage was promoted out of its tables.
    pub fn has_promotions(&self) -> bool {
        !(self.promoted_cbvs.is_empty()
            && self.promoted_srvs.is_empty()
            && self.promoted_table_srvs.is_empty()
            && self.promoted_samplers.is_empty()
            && self.promoted_table_uavs.is_empty())
    }
}

/// How many of `n` promoted table SRVs a bundle of `bundle` holds.
pub fn bundle_len(n: usize, bundle: u8) -> usize {
    let b = usize::from(bundle).min(n);
    if b >= 2 { b } else { 0 }
}

/// The root descriptor tables the promoted bindings take, a DWORD each.
pub fn promoted_tables_of(table_srvs: usize, bundle: u8, samplers: usize, table_uavs: usize) -> u32 {
    let bundled = bundle_len(table_srvs, bundle);
    (table_srvs - bundled + usize::from(bundled != 0) + samplers + usize::from(table_uavs != 0)) as u32
}

/// One dword of user data and the root parameter that fills it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserData {
    /// Dword in the user-data buffer (the console's user-data index).
    pub index: u32,
    /// Root parameter index in the title's root signature.
    pub slot: u8,
    /// `Constants` or `Table` (see the module notes for the value).
    pub root: RootType,
    /// Dword within the parameter.
    pub dword: u32,
}

/// Translates the vertex, pixel, compute or mesh program of a console
/// shader container.
pub fn translate(container: &[u8]) -> Result<HostShader, ShaderError> {
    let first = translate_for_host(container);
    // A host whose widest waves are 64 lanes (AMD RDNA) runs waves of 32 too: a program that
    // does not translate for 64 lanes is translated once more with the forms for 32 lanes,
    // the ones tested on NVIDIA. Every program that translates stays as it was.
    if matches!(first, Err(ShaderError::Unsupported { .. })) && host_is_amd() && lower::host_runs_wave64() && !host_uses_wave32() {
        if let Ok(shader) = lower::with_forced_wave32(|| translate_for_host(container)) {
            return Ok(shader);
        }
    }
    first
}

/// [`translate`] with the forms of the host's wave size (or those [`lower::with_forced_wave32`]
/// asks for).
fn translate_for_host(container: &[u8]) -> Result<HostShader, ShaderError> {
    let _zone = larp_tracy::zone!("shader: translate");
    let c = Container::parse(container)?;
    let mut native = translated_program(&c)?;
    // The PostFX effects [`with_postfx_strips`] leaves out, in the console code before anything
    // reads it: every form and retry below starts from this program (as Darner's
    // `translate_plain`).
    postfx::apply(&mut native);
    let p = crate::spill::build(&native)?;
    // Host ray queries in place of listed structure walks ([`sites`]); as before if that
    // form does not translate.
    if let Some(q) = sites::substituted(&c, &native, &p) {
        match translate_built(&c, &native, &q) {
            Ok(shader) => return Ok(shader),
            Err(e) => sites::note(by_hash::hash(&c), &format!("translated with its walks: {e}")),
        }
    }
    translate_built(&c, &native, &p)
}

/// A pixel variant paired only with a reduced mesh output signature.
/// Preserve the normal and quad variants' original interpolation and ABI.
pub fn link_pixel(original: &[u8], quad: bool, lean: bool) -> Result<HostShader, ShaderError> {
    lower::with_linked_pixel(|| {
        let emit = || if quad { translate_quad_masked(original) } else { translate(original) };
        if lean { with_promote_cbvs_disabled(emit) } else { emit() }
    })
}

/// The inputs of pixel program `pixel` (a container) with what it reads of each.
fn inputs_read(pixel: &[u8]) -> Result<Vec<container::SigElement>, ShaderError> {
    let ps = Container::parse(pixel)?;
    let mut inputs = Vec::new();
    if let Some(part) = ps.part(FourCC::ISG1) {
        inputs = signature(part.data)?;
        let base = crate::dxbc::u32_at(part.data, 4)? as usize;
        for (i, input) in inputs.iter_mut().enumerate() {
            input.usage = part.data.get(base + 32 * i + 25)
                .ok_or(ShaderError::Malformed("missing pixel usage"))? >> input.col;
        }
    }
    Ok(inputs)
}

/// What [`link_mesh`] makes of mesh program `original` depends on the pixel program through this
/// alone: how much of each of its values that one reads.
pub fn link_key(original: &[u8], pixel: &[u8]) -> Result<u64, ShaderError> {
    let mesh = Container::parse(original)?;
    let outputs = mesh.part(FourCC::OSG1).map_or(Ok(Vec::new()), |part| signature(part.data))?;
    let mut read = blake3::Hasher::new();
    for (id, cols) in lower::linked_exports(&outputs, &inputs_read(pixel)?) {
        read.update(&id.to_le_bytes());
        read.update(&[cols]);
    }
    Ok(u64::from_le_bytes(read.finalize().as_bytes()[..8].try_into().expect("eight of 32 bytes")))
}

/// Oversized mesh stages cache a depth-only form. A color pipeline must
/// link these against its actual pixel signature before PSO creation. Keep
/// the same root ABI and never infer reachability from a shader hash.
pub fn link_mesh(
    original: &[u8], cached: &[u8], pixel: &[u8], lean: bool,
) -> Result<Option<HostShader>, ShaderError> {
    let element_count = |bytes: &[u8]| -> Result<u32, ShaderError> {
        let c = Container::parse(bytes)?;
        c.part(FourCC::OSG1).map_or(Ok(0), |part| crate::dxbc::u32_at(part.data, 0))
    };
    if element_count(original)? <= element_count(cached)? {
        return Ok(None);
    }
    lower::with_mesh_inputs(inputs_read(pixel)?, || {
        let emit = || translate(original);
        if lean { with_promote_cbvs_disabled(emit) } else { emit() }
    }).map(Some)
}

/// [`translate`] of a pixel program's container, as the variant that takes the
/// quad sample mask: the program begins by killing every pixel whose bit of the
/// [`USER_QUAD_MASK`] dword is clear, and is depth-tested after it runs
/// (`lower::with_quad_mask`). Programs of other stages translate as by [`translate`].
pub fn translate_quad_masked(container: &[u8]) -> Result<HostShader, ShaderError> {
    lower::with_quad_mask(|| translate(container))
}

/// [`translate`] of a mesh or pixel program's container, as the half of a pair whose values go from
/// one to the other through memory ([`SLOT_RING`]). An error for a program of another stage, one that
/// hands on or reads no value, a mesh program that writes memory or has values for a whole primitive,
/// and one with values past the rows left for it.
pub fn translate_through_memory(container: &[u8]) -> Result<HostShader, ShaderError> {
    lower::with_ring(|| translate(container))
}

/// The values (dwords) the vertex or mesh program of `container` hands on for a vertex, without the
/// system's: what [`translate_through_memory`] would keep in memory.
pub fn values_handed_on(container: &[u8]) -> u32 {
    let Ok(c) = Container::parse(container) else { return 0 };
    let Some(Ok(outputs)) = c.part(FourCC::OSG1).map(|part| signature(part.data)) else { return 0 };
    outputs.iter().filter(|e| e.kind == 0).map(|e| u32::from(e.cols)).sum()
}

/// The pixel stage of the quad mask variant of a pipeline that has none (depth or
/// stencil only): it reads the position the first stage writes (`first`, its
/// translation's container, at the same row of its signature), kills the pixels
/// whose bit of the [`USER_QUAD_MASK`] dword is clear and writes no target.
pub fn quad_mask_ps(first: &[u8]) -> Result<HostShader, ShaderError> {
    let c = Container::parse(first)?;
    let outputs = match c.part(FourCC::OSG1) {
        Some(part) => signature(part.data)?,
        None => Vec::new(),
    };
    let mut position = outputs
        .into_iter()
        .find(|e| e.kind == 3)
        .ok_or(ShaderError::Malformed("a first stage that writes no position"))?;
    position.interp = 4;
    position.usage = 0;
    let mut s = shader::Shader::new(true);
    s.inputs = vec![position];
    let b = s.entry;
    let h = s.user_data_handle();
    s.user_data = 1;
    let row = s.m.i32(0);
    let r = s.op(b, "cbufferLoadLegacy.i32", bitcode::Attr::ReadOnly, s.t.cbuf_ret, 59, &[h, row]);
    let mask = s.m.extract(b, r, 0);
    s.kill_by_quad_mask(b, 0, mask);
    s.m.terminate(b, bitcode::Term::Ret);
    Ok(HostShader {
        stage: HwStage::Ps,
        dxil: s.finish(),
        user_data: vec![UserData { index: 0, slot: 0, root: RootType::Other(USER_QUAD_MASK), dword: 0 }],
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        promoted_cbvs: Vec::new(),
        promoted_srvs: Vec::new(),
        promoted_table_srvs: Vec::new(),
        promoted_bundle: 0,
        promoted_samplers: Vec::new(),
        promoted_table_uavs: Vec::new(),
        raw_uav_shift_base: 0,
        packed_shifts: false,
        direct_tables: false,
        lds_meetings: [0; 2],
    })
}

/// The program of `c` that [`translate`] translates: its vertex, pixel, compute or mesh
/// program.
fn translated_program(c: &Container) -> Result<NativeProgram, ShaderError> {
    let dxil = c
        .part(FourCC::DXIL)
        .ok_or(ShaderError::Malformed("no DXIL part"))?;
    crate::native_programs(dxil.data)?
        .into_iter()
        .find(|p| {
            matches!(
                p.stage,
                HwStage::Vs | HwStage::Ps | HwStage::Cs | HwStage::Ms
            )
        })
        .ok_or(ShaderError::Unsupported {
            offset: 0,
            what: "a container without a vertex, pixel, compute or mesh program",
        })
}

/// Whether [`translate`] of `container` can differ between builds with and without the
/// `diagnostics` feature: in a diagnostics build, for a program with a site with a candidate body
/// in [`sites`]' table, which such a build counts ([`sites::counted`], for no other program).
/// The translation reads the feature nowhere else but in [`loop_limit`], whose value is a setting
/// of its own. The shader cache keys on it.
pub fn differs_by_diagnostics(container: &[u8]) -> bool {
    sites::counted() && Container::parse(container).is_ok_and(|c| sites::has_bodies(by_hash::hash(&c)))
}

/// [`translate`] of the program built. A pixel program whose killed lanes go on with their
/// quad ([`structure::live_quad_sources`]) and does not translate so is translated with them
/// leaving at the kill ([`structure::without_live_quads`]), as before they went on. With
/// [`no_live_quads`] on, the first form is not tried: such a program is translated with every
/// lane going on past the kill if `LARP_KILLS_GO_ON` takes it ([`kills_go_on`]: an AMD
/// card's default but on RDNA 2, unless turned off), else with the killed lanes leaving at the
/// kill.
fn translate_built(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    FELL_BACK.with(|f| f.set(None));
    if native.stage != HwStage::Ps {
        // Whole-quad mode is a pixel program's: no other stage has a kill that goes on.
        return structure::without_live_quads(|| translate_structured(c, native, p));
    }
    if no_live_quads() {
        if kills_go_on_takes(kills_go_on(), lower::host_is_amd(), kills_go_on_default(), by_hash::hash(c))
            && !structure::live_quad_sources(p).is_empty()
        {
            // Every lane goes on past the kills; a program that does not translate so leaves
            // at them, as one that does not translate in the first form does.
            return match lower::with_kills_going_on(|| translate_structured(c, native, p)) {
                Err(e) => {
                    FELL_BACK.with(|f| f.set(Some(e)));
                    structure::without_live_quads(|| translate_structured(c, native, p))
                }
                r => r,
            };
        }
        return structure::without_live_quads(|| translate_structured(c, native, p));
    }
    match translate_structured(c, native, p) {
        Err(e) if !structure::live_quad_sources(p).is_empty() => {
            FELL_BACK.with(|f| f.set(Some(e)));
            structure::without_live_quads(|| translate_structured(c, native, p))
        }
        r => r,
    }
}

/// Whether killed pixels leave at the kill rather than go on with their quad: on AMD hosts,
/// where the other form lost the device seconds into the world (larp #353, #430; why AMD's
/// driver faults on it is not known). `LARP_NO_LIVE_QUADS`: `1` on, `0` off.
pub fn no_live_quads() -> bool {
    match std::env::var("LARP_NO_LIVE_QUADS").ok().as_deref().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => lower::host_is_amd(),
    }
}

/// [from larp #3535] `LARP_KILLS_GO_ON`: of the pixel programs [`no_live_quads`] takes, those
/// translated with every lane going on past the kill, the killed ones until the export
/// ([`lower::with_kills_going_on`]), instead of with the killed lanes leaving at the kill.
/// `0`, `all`, `rdna-exclusions` or a list of program hashes ([`read_kills_go_on`]). Unset, it takes every such
/// program on an AMD card but an RX 6000 one ([`kills_go_on_default`]); on another card it
/// takes none, whatever it says ([`kills_go_on_takes`]). `0` gives the translations from
/// before this form: the switch to set where the form removes the device.
///
/// With the killed lanes leaving at the kill, the lanes beside them lose their quad partners:
/// the level of detail of a texture sampled past the kill is undefined there, which shows as
/// thin stair-stepped outlines above tree canopies (larp #3027). In this form a lane that goes
/// on keeps its partners, and as in the other form no lane reads the live bits of its quad
/// (`isHelperLane`, quad reads) and none leaves at the kill: the two things the first form
/// does where AMD's Windows driver removed the device (larp #353).
#[derive(Debug, Clone, PartialEq, Eq)]
enum KillsGoOn {
    /// Not set, or not readable: every such program where [`kills_go_on_default`] holds.
    ByHost,
    /// Keep the host policy except on five reported AMD driver hangs.
    RdnaExclusions,
    /// `0`, `off`, `none`, `false`, `no`.
    None,
    /// `1`, `on`, `all`, `true`, `yes`, also as one entry of a list (`all,<hash>`).
    All,
    /// A list of program hashes (16 hex digits each, `0x` before them allowed, by commas), in order.
    Named(Vec<u64>),
}

/// The words for every program and for none, as `LARP_KILLS_GO_ON` takes them (case aside).
const KILLS_GO_ON_ALL: [&str; 5] = ["1", "on", "all", "true", "yes"];
const KILLS_GO_ON_NONE: [&str; 5] = ["0", "off", "none", "false", "no"];

// VGLALALA, vodka-rdna #63 (v1.3.3, retained in v1.4.0). Keep this
// diagnostic opt-in until the driver and foliage comparisons are complete.
const RDNA_DISCARD_PROGRAMS: [u64; 5] = [
    0x35df_f737_5942_8365,
    0x43fc_2af1_f709_20f1,
    0x59b1_ba49_4f18_c894,
    0xb375_6505_5f2f_7d3b,
    0xc10e_7d95_d826_6d2a,
];

/// [`KillsGoOn`] of a `LARP_KILLS_GO_ON` value, and the entries of a list that are no program
/// hash and no word for every program, as written (for the log, [`kills_go_on_unread`]).
fn read_kills_go_on(value: Option<&str>) -> (KillsGoOn, Vec<String>) {
    let v = value.map(str::trim).unwrap_or_default();
    let word = v.to_ascii_lowercase();
    if word.is_empty() {
        return (KillsGoOn::ByHost, Vec::new());
    }
    if word == "rdna-exclusions" {
        return (KillsGoOn::RdnaExclusions, Vec::new());
    }
    if KILLS_GO_ON_NONE.contains(&word.as_str()) {
        return (KillsGoOn::None, Vec::new());
    }
    if KILLS_GO_ON_ALL.contains(&word.as_str()) {
        return (KillsGoOn::All, Vec::new());
    }
    let hash = |h: &str| {
        let digits = h.strip_prefix("0x").or_else(|| h.strip_prefix("0X")).unwrap_or(h);
        (digits.len() == 16).then(|| u64::from_str_radix(digits, 16).ok()).flatten()
    };
    let (mut named, mut unread, mut all) = (Vec::new(), Vec::new(), false);
    for entry in v.split(',').map(str::trim).filter(|h| !h.is_empty()) {
        if KILLS_GO_ON_ALL.contains(&entry.to_ascii_lowercase().as_str()) {
            all = true;
        } else if let Some(h) = hash(entry) {
            named.push(h);
        } else {
            unread.push(entry.to_owned());
        }
    }
    let asked = if all {
        // Every program: the hashes beside it name some of them.
        KillsGoOn::All
    } else if named.is_empty() || !unread.is_empty() {
        // An entry that is no hash: as not set, so the host keeps its default.
        KillsGoOn::ByHost
    } else {
        named.sort_unstable();
        named.dedup();
        KillsGoOn::Named(named)
    };
    (asked, unread)
}

impl KillsGoOn {
    /// Whether the pixel program `hash` has every lane go on past its kills, where `default`
    /// is what unset says ([`kills_go_on_default`]).
    fn takes(&self, default: bool, hash: u64) -> bool {
        match self {
            KillsGoOn::ByHost => default,
            KillsGoOn::RdnaExclusions => default && !RDNA_DISCARD_PROGRAMS.contains(&hash),
            KillsGoOn::None => false,
            KillsGoOn::All => true,
            KillsGoOn::Named(named) => named.binary_search(&hash).is_ok(),
        }
    }

    /// What the translation cache keys: nothing when no program is taken.
    fn key(&self, default: bool) -> Option<String> {
        match self {
            KillsGoOn::ByHost => default.then(|| "all".to_owned()),
            KillsGoOn::RdnaExclusions => default.then(|| "rdna-exclusions".to_owned()),
            KillsGoOn::None => None,
            KillsGoOn::All => Some("all".to_owned()),
            KillsGoOn::Named(named) => {
                Some(named.iter().map(|h| format!("{h:016x}")).collect::<Vec<_>>().join(","))
            }
        }
    }
}

fn kills_go_on_read() -> &'static (KillsGoOn, Vec<String>) {
    static ASKED: std::sync::OnceLock<(KillsGoOn, Vec<String>)> = std::sync::OnceLock::new();
    ASKED.get_or_init(|| read_kills_go_on(std::env::var("LARP_KILLS_GO_ON").ok().as_deref()))
}

fn kills_go_on() -> &'static KillsGoOn {
    &kills_go_on_read().0
}

/// Whether `asked` (`LARP_KILLS_GO_ON`) takes the pixel program `hash`: only on an AMD card
/// (`host`), where unset it says `default` ([`kills_go_on_default`]). The form stands in for
/// the first one, which that host cannot run; another host runs the first form and keeps it,
/// whatever the switch says.
fn kills_go_on_takes(asked: &KillsGoOn, host: bool, default: bool, hash: u64) -> bool {
    host && asked.takes(default, hash)
}

/// Whether `LARP_KILLS_GO_ON` unset takes programs on this host ([`kills_go_on_default_for`]).
/// The host's vendor and family are read at each call (`set_host_amd`, `set_host_rdna2`, when
/// the host device is made), not kept.
fn kills_go_on_default() -> bool {
    kills_go_on_default_for(lower::host_is_amd(), lower::host_is_rdna2())
}

/// [`kills_go_on_default`] of a host by its vendor and whether it is an RX 6000 card: on for
/// AMD cards but those. The AMD build that shipped the form (SousaTrashBin's
/// v1.2.4-amd-full-3) left it off on RDNA 2, where it is not confirmed; there
/// `LARP_KILLS_GO_ON=all` asks for it.
fn kills_go_on_default_for(is_amd: bool, rdna2: bool) -> bool {
    is_amd && !rdna2
}

/// Whether the PCI device id `device` of an AMD (`0x1002`) adapter is an RDNA 2 card (RX 6000,
/// discrete), by the ranges Linux's `amdgpu` lists for its chips: Navi 21 (`0x73A0`-`0x73BF`),
/// Navi 22 (`0x73C0`-`0x73DF`), Navi 23 (`0x73E0`-`0x73FF`) and Navi 24 (`0x7420`-`0x743F`).
/// The RX 7600M XT (`0x73F0`, Navi 33) is an RDNA 3 exception inside the Navi 23 range.
/// The RDNA 2 graphics of APUs (Van Gogh, Rembrandt, Raphael, Mendocino) are not counted.
pub fn rdna2_device(device: u32) -> bool {
    device != 0x73F0 && matches!(device, 0x73A0..=0x73FF | 0x7420..=0x743F)
}

/// The entries of `LARP_KILLS_GO_ON` that were not read (no program hash, no word for every
/// program), as written: for the log, which this crate does not write.
pub fn kills_go_on_unread() -> &'static [String] {
    &kills_go_on_read().1
}

/// `LARP_KILLS_GO_ON` as it comes out on this host, for the translation cache's key and the
/// log: `all` (an AMD card's default included), a list of hashes, or nothing where it changes
/// no translation ([`kills_go_on_key_of`]), so the keys of the hosts and runs it changes
/// nothing for stay as they were.
pub fn kills_go_on_key() -> Option<String> {
    kills_go_on_key_of(no_live_quads(), kills_go_on(), lower::host_is_amd(), kills_go_on_default())
}

/// [`kills_go_on_key`] of the switches as read (`no_live`: [`no_live_quads`], `asked`:
/// `LARP_KILLS_GO_ON`) on a host (`host`: an AMD card; `default`: [`kills_go_on_default`]).
/// The form is for programs [`no_live_quads`] takes ([`translate_built`]), so the key has
/// nothing of the switch where it takes none of them: with `0`, on another card
/// ([`kills_go_on_elsewhere`]), with `LARP_NO_LIVE_QUADS` off, and unset on an RX 6000 card.
fn kills_go_on_key_of(no_live: bool, asked: &KillsGoOn, host: bool, default: bool) -> Option<String> {
    if !host || !no_live {
        return None;
    }
    asked.key(default)
}

/// `LARP_KILLS_GO_ON` as set on a host that does not take it (no AMD card): for the log, so
/// that a switch that changes nothing there says so.
pub fn kills_go_on_elsewhere() -> Option<String> {
    (!lower::host_is_amd()).then(|| kills_go_on().key(false)).flatten()
}

thread_local! {
    /// Why the last [`translate_built`] on this thread left its killed lanes leaving at the
    /// kill, if it did ([`live_quads_fell_back`]).
    static FELL_BACK: std::cell::Cell<Option<ShaderError>> = const { std::cell::Cell::new(None) };
}

/// Whether the last translation on this thread fell back to killed lanes leaving at the kill,
/// with the error of the attempt that had them go on; taken once.
pub fn live_quads_fell_back() -> Option<ShaderError> {
    FELL_BACK.take()
}

/// The kills of the last emission on this thread ([`emit`]) whose branch a lane takes by its
/// quad ([`structure::live_quad_sources`]): those where a quad with no live lane leaves, and
/// those where every lane goes on (the kill sits where a quad's lanes may be apart).
pub fn live_quads_lowered() -> [u32; 2] {
    lower::take_live_quads()
}

/// The kills of `container`'s pixel program whose killed lanes go on with their quad
/// ([`structure::live_quad_sources`]): mask operations whose result an `s_wqm` reads and whose
/// SCC a branch reads. Zero for any other program, and for one that does not build.
pub fn live_quad_kills(container: &[u8]) -> usize {
    let Ok(c) = Container::parse(container) else { return 0 };
    let Ok(native) = translated_program(&c) else { return 0 };
    if native.stage != HwStage::Ps {
        return 0;
    }
    let Ok(p) = crate::spill::build(&native) else { return 0 };
    let sources = structure::live_quad_sources(&p);
    let read: std::collections::HashSet<_> = p
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.name().starts_with("s_cbranch_scc"))
        .filter_map(|i| i.read(ir::Reg::Scc))
        .collect();
    p.blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.write(ir::Reg::Scc).is_some_and(|s| read.contains(&s)))
        .filter(|i| i.writes.iter().any(|&(r, v)| matches!(r, ir::Reg::S(_)) && sources.contains(&v)))
        .count()
}

/// The instructions of `container`'s program that read other lanes as the console's lanes:
/// [pixel reads within a quad, compute samples with implicit derivatives, `ds_bpermute_b32` in a
/// compute wave of 64] ([`lower::lane_reads`]). Zeros for a program that does not build.
pub fn lane_reads(container: &[u8]) -> [usize; 3] {
    let Ok(c) = Container::parse(container) else { return [0; 3] };
    let Ok(native) = translated_program(&c) else { return [0; 3] };
    let Ok(p) = crate::spill::build(&native) else { return [0; 3] };
    lower::lane_reads(&p, native.stage, native.wave64)
}

/// [`translate_built`] of one structurisation.
fn translate_structured(c: &Container, native: &NativeProgram, p: &ir::Program) -> Result<HostShader, ShaderError> {
    // Structurisation first: tracing per-lane descriptors needs it (its
    // failure is reported after the earlier stages').
    let st = structure::structure(p);
    let res = resource::track(p, &native.layout, native.stage, st.as_ref().ok())?;
    let io = io::raise(p, native)?;
    let st = st?;
    emit(c, native, p, &st, &io, &res)
}

/// Emits a program whose earlier stages already ran.
pub fn emit(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    let _zone = larp_tracy::zone!("shader: emit");
    // `LARP_INTERP_HIGH_HALF` (report or 1): the program's f16 interpolations counted once.
    if interphigh::interp_high_half() != interphigh::InterpHigh::Off {
        interphigh::scan(by_hash::hash(c), native.stage, p);
    }
    // `LARP_F16_NATIVE` (report or 1): the narrowings of the form that stands, counted once.
    f16native::begin();
    let gone = by_hash::stripped_gone(c);
    let loops_open = by_hash::loops_open(c);
    let r = ir::with_gone(gone, || {
        ir::with_loops_open(loops_open, || match emit_forms(c, native, p, st, io, res) {
            // A descriptor only measured: once more with eight-dword loads taken for 2D
            // images ([`lower::with_measured_descriptors`]).
            Err(ShaderError::Unsupported { what, .. }) if what == lower::ONLY_DATA => {
                lower::with_measured_descriptors(|| emit_forms(c, native, p, st, io, res))
            }
            r => r,
        })
    });
    if f16native::f16_native() != f16native::F16Native::Off
        && let Ok(shader) = &r
    {
        f16native::settle(by_hash::hash(c), native.stage, &shader.dxil);
    }
    r
}

/// [`emit`]: the forms tried.
fn emit_forms(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<HostShader, ShaderError> {
    // (what an earlier program's lowering on this thread left behind)
    lower::take_needs();
    lower::take_live_quads();
    // the rules of this one program, for every form of it tried below
    let _rules = by_hash::enter(by_hash::rules(c));
    let hash = by_hash::hash(c);
    let _hash = by_hash::enter_hash(hash);
    // and its lowering details by its own hash ([`by_hash::Lowering`])
    let _lowering = by_hash::enter_lowering(by_hash::lowering(c));
    let chosen = choose_form(c, native, p, st, io, res)?;
    // Only the winning attempt matters. For instance, 2cc4c197ee29e291
    // discards an earlier attempt with a divergent barrier.
    let need_pairs = chosen.loop_barriers || chosen.split_lds_atomics;
    let paired = need_pairs.then(|| lane_pairs(c, native, p, Some(res)));
    let hazard = if chosen.loop_barriers {
        "a group barrier in a loop each lane leaves on its own"
    } else {
        "multiple returning LDS counter atomics"
    };
    paired_or_refused_for(Ok(chosen.shader), paired, hash, lower::host_max_wave() == 32, hazard)
}

/// Keep the pairing decisions attached to their form through widening and retries.
/// They need not be serialized or carried across translations on a worker.
struct Form {
    shader: HostShader,
    loop_barriers: bool,
    split_lds_atomics: bool,
}

impl Form {
    fn resolved(shader: HostShader) -> Self {
        Self {
            shader,
            loop_barriers: false,
            split_lds_atomics: false,
        }
    }
}

fn one_console_wave(native: &NativeProgram) -> bool {
    native.wave64
        && matches!(native.io, crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64)
}

/// Adapted from LarpCity #6131 and #6509. Never use a known unsafe split form on a
/// 32-lane host. Preserve the existing fallback on a 64-lane host trying its 32-lane retry.
#[cfg(test)]
fn paired_or_refused(
    chosen: Result<HostShader, ShaderError>,
    paired: Option<Result<(HostShader, Option<u32>), ShaderError>>,
    hash: u64,
    host_wave32: bool,
) -> Result<HostShader, ShaderError> {
    paired_or_refused_for(
        chosen,
        paired,
        hash,
        host_wave32,
        "a group barrier in a loop each lane leaves on its own",
    )
}

fn paired_or_refused_for(
    chosen: Result<HostShader, ShaderError>,
    paired: Option<Result<(HostShader, Option<u32>), ShaderError>>,
    hash: u64,
    host_wave32: bool,
    hazard: &str,
) -> Result<HostShader, ShaderError> {
    let why = match paired {
        None => return chosen,
        Some(Ok((shader, wave))) if wave != Some(64) => return Ok(shader),
        Some(_) if !host_wave32 => return chosen,
        Some(Err(e @ ShaderError::Unsupported { what: lower::ONLY_DATA, .. })) => return Err(e),
        Some(Ok(_)) => "the paired form asks for 64-lane waves".to_owned(),
        Some(Err(e)) => e.to_string(),
    };
    Err(ShaderError::Unsupported {
        offset: 0,
        what: kept_text(format!(
            "program {hash:016x}: {hazard}, in a group of one \
             console wave run as two 32-lane host waves; lane pairs refused: {why}"
        )),
    })
}

/// `text` as the `&'static str` a [`ShaderError`] holds: each distinct text is allocated once
/// and kept for the life of the process (one per program [`paired_or_refused`] refuses).
fn kept_text(text: String) -> &'static str {
    static KEPT: std::sync::Mutex<std::collections::BTreeSet<&'static str>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let mut kept = KEPT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&known) = kept.get(text.as_str()) {
        return known;
    }
    let new: &'static str = Box::leak(text.into_boxed_str());
    kept.insert(new);
    new
}

/// A descriptor used only as data is the one refusal that `emit` retries with
/// measured descriptors. Preserve its original location across unsuccessful forms.
fn lane_pair_data_refusal(
    paired: &Result<(HostShader, Option<u32>), ShaderError>,
) -> Option<(usize, &'static str)> {
    match paired {
        Err(ShaderError::Unsupported { offset, what }) if *what == lower::ONLY_DATA => Some((*offset, *what)),
        _ => None,
    }
}

fn settled<T>(r: Result<T, ShaderError>, paired_err: Option<(usize, &'static str)>) -> Result<T, ShaderError> {
    match (r, paired_err) {
        (Err(ShaderError::Unsupported { .. }), Some((offset, what))) => Err(ShaderError::Unsupported { offset, what }),
        (r, _) => r,
    }
}

fn choose_form(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<Form, ShaderError> {
    // A program named in [`by_hash`]: each host wave as a wave of its own, where its wave-wide
    // values are the allocation idiom's ([`lower::wave_local`]), before the form that has the
    // two host waves exchange them.
    if by_hash::rule(c) == Some(by_hash::Rule::LocalWaves)
        && native.stage == HwStage::Cs
        && native.wave64
        && host_uses_wave32()
        && lower::wave_local(p, st).is_ok()
    {
        let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
        if matches!(&local, Ok((_, wave)) if *wave != Some(64)) {
            return local.map(|(shader, _)| shader);
        }
    }
    let original = emit_program(c, native, p, st, io, res);
    let original_needs = lower::take_needs();
    // A console wave64 compute program on a host of 32-lane waves that
    // still needs 64 lanes, or whose cross-lane code sits where not every
    // lane runs: once more with its early-outs left out
    // ([`ir::without_early_outs`]), which is what usually keeps the whole
    // body from being a block every lane runs.
    let stuck = match &original {
        Ok((_, wave)) => *wave == Some(64),
        Err(ShaderError::Unsupported { what, .. }) => lower::needs_every_lane(what),
        Err(_) => false,
    };
    // (a mask with lanes elsewhere is only helped by the exact forms: not by each half-wave
    // on its own)
    let exact_only = matches!(&original, Err(ShaderError::Unsupported { what, .. }) if *what == lower::MASK_ELSEWHERE);
    let mut paired_err = None;
    if stuck && native.stage == HwStage::Cs && native.wave64 && host_uses_wave32() {
        let done = |r: &Result<(Form, Option<u32>), ShaderError>| matches!(r, Ok((_, wave)) if *wave != Some(64));
        // A program named in [`by_hash`]: as the console runs it, two console lanes to a
        // host thread ([`lane_pairs`]).
        if by_hash::rule(c) == Some(by_hash::Rule::LanePairs) {
            let paired = lane_pairs(c, native, p, None);
            if matches!(&paired, Ok((_, wave)) if *wave != Some(64)) {
                return paired.map(|(shader, _)| Form::resolved(shader));
            }
            paired_err = lane_pair_data_refusal(&paired);
        }
        // Each host wave as a wave of its own (`lower::with_local_waves`),
        // for programs still stopped where not every lane runs. Where the
        // wave operations are the allocation idiom ([`lower::wave_local`])
        // that is exact. Other programs are taken the same way last of all,
        // each half-wave giving its own results (approximate: a tile-wide
        // result becomes two half-tile ones).
        let idiom = |p: &ir::Program, st: &structure::Structured| match lower::wave_local(p, st) {
            Ok(()) => true,
            Err(_) => false,
        };
        // The program in two other forms: without its early-outs, and
        // without any branch that only skips code no lane is left for.
        let form = |p: Option<ir::Program>| {
            p.and_then(|p| {
                let st = structure::structure(&p).ok()?;
                let io = io::raise(&p, native).ok()?;
                let res = resource::track(&p, &native.layout, native.stage, Some(&st)).ok()?;
                Some((p, st, io, res))
            })
        };
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), and the two host
        // waves exchange there.
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWide) {
            let again = widen(c, native, p, false);
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        // A program named in [`by_hash`]: as the console runs it. No skip is left out (a
        // lane the console keeps out of a region stays out of it), the per-lane branches
        // around its cross-lane code are the whole wave's ([`widen`]), the two host waves
        // exchange there, and first-lane reads of values made of scalars need no exchange
        // ([`lower::with_made`]).
        if by_hash::rule(c) == Some(by_hash::Rule::WaveWideMade) {
            let again = lower::with_made(|| widen(c, native, p, false));
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        let forms = [form(ir::without_early_outs(p)), form(ir::without_skips(p, false))];
        for f in &forms {
            if let Some((p, st, io, res)) = f {
                let again = emit_program(c, native, p, st, io, res);
                if done(&again) {
                    return again.map(|(shader, _)| shader);
                }
            }
        }
        // exact first: each host wave on its own where that is exact (the idiom, every
        // form; no barriers), then the other exact forms; then approximate
        for exact in [true, false] {
            if !exact {
                // Before anything approximate, the exact forms that cost group barriers.
                // Every skip left out that the code after it cannot see
                // ([`ir::without_skips`], `deep`): most of the body is then code every
                // lane runs, where the two host waves can exchange.
                let deep = form(ir::without_skips(p, true));
                if let Some((p, st, io, res)) = &deep {
                    let again = emit_program(c, native, p, st, io, res);
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
                // A program named in [`by_hash`]: as the console runs it. The branches around
                // its wave-wide values are taken by the whole console wave ([`widen`], on the
                // program as it is: no skip is left out, so a wave with no lane left for a
                // region stays out of it as on the console), and the two host waves exchange
                // those values there.
                if by_hash::rule(c) == Some(by_hash::Rule::ConsoleBranches) {
                    let again = lower::with_console_branches(|| widen(c, native, p, true));
                    if done(&again) {
                        return again.map(|(shader, _)| shader);
                    }
                }
            }
            if exact_only {
                continue;
            }
            // The program as it is before its other forms: a host wave on
            // its own may leave at an early-out as the console's wave does,
            // so nothing is gained by leaving the early-outs out, and
            // without them the lanes and groups the console drops after a
            // few loads walk every loop on whatever their records hold
            // (CS_Prop_BatchCull and CS_Tree_BatchCull: counts and offsets
            // read from the heap, in loops nested three deep).
            if idiom(p, st) == exact {
                let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                if done(&local) {
                    return local.map(|(shader, _)| shader);
                }
            }
            for f in &forms {
                if let Some((p, st, io, res)) = f
                    && idiom(p, st) == exact
                {
                    let local = lower::with_local_waves(|| emit_program(c, native, p, st, io, res));
                    if done(&local) {
                        return local.map(|(shader, _)| shader);
                    }
                }
            }
        }
        if !exact_only {
            // Last: every mask and lane read per host wave.
            for f in &forms {
                if let Some((p, st, io, res)) = f {
                    let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
                    if done(&local) {
                        return local.map(|(shader, _)| shader);
                    }
                }
            }
            let local = lower::with_local_waves_any(|| emit_program(c, native, p, st, io, res));
            if done(&local) {
                return local.map(|(shader, _)| shader);
            }
        }
        // Last of all: the per-lane branches around the places still stopped taken as the
        // console takes them, by the whole wave at once ([`widen`]), at two group barriers per
        // such branch, for a program every other form left at 64 lanes. It comes after every
        // other form because it puts group barriers inside branches and loops, and four runs
        // lost the card in a submission of two programs that had just moved to it
        // (`ptfx_CS_lightAtlas_Sprite` and `_Trail`); those programs are taken by an earlier
        // form and never get here. A program left at 64 lanes is refused by a host of 32-lane
        // waves (its pipeline fails, E_INVALIDARG on an RTX 5070), so it never runs either
        // way. On an RTX 5070 this brings `CS_Tiling_Generate_Opaque` and `CS_Visibility` to
        // 32 lanes.
        let deep = form(ir::without_skips(p, true));
        let bases = [
            deep.as_ref().map(|f| &f.0),
            forms[1].as_ref().map(|f| &f.0),
            forms[0].as_ref().map(|f| &f.0),
            Some(p),
        ];
        if let Some(base) = bases.into_iter().flatten().next() {
            let again = widen(c, native, base, false);
            if done(&again) {
                return again.map(|(shader, _)| shader);
            }
        }
        if matches!(&original, Ok((_, Some(64)))) {
            if ir::stall_guard_off() {
                ir::note_still_wide();
            } else {
                // Decide on lane pairing once, after selecting the winning retry.
                // Otherwise a refused pairing here can be hidden by the original
                // wave64 form, even when the refusal would trigger a descriptor retry.
                let (again, wide) = ir::without_stall_guard(|| {
                    lower::take_needs();
                    lower::take_live_quads();
                    choose_form(c, native, p, st, io, res)
                });
                if again.is_ok() && !wide {
                    return again;
                }
            }
        }
    }
    // SCC of a mask operation joined with a scalar test behind a per-lane skip (the 32-lane
    // trace programs), or a scalar descriptor joined there (`lower::Lower::split_join`): right
    // once the wave takes that skip together ([`widen_seeded`]; the lowering has named the
    // skipped blocks).
    let mut deferred_split_joins = false;
    let original = match original {
        Err(ShaderError::Unsupported { offset, what })
            if native.stage == HwStage::Cs && what == lower::LANE_MASK =>
        {
            let again = widen_seeded(
                c,
                native,
                p,
                st,
                io,
                res,
                Err(ShaderError::Unsupported { offset, what }),
                &original_needs,
            );
            match again {
                Ok(_) => again,
                Err(ShaderError::Unsupported { what: w, .. })
                    if w != lower::LANE_MASK && !threading::constant_edges(p, st).is_empty() =>
                {
                    deferred_split_joins = true;
                    again
                }
                // (a descriptor joined after a per-lane skip: each lane's own, non-uniform,
                // rather than no translation)
                Err(_) => lower::with_split_joins(|| emit_program(c, native, p, st, io, res)),
            }
        }
        other => other,
    };
    let original = original.map(|(shader, _)| shader);
    // Retry unsupported programs only. Threading can separate an unknown
    // register value from its apparent use on a mutually exclusive path.
    if !matches!(original, Err(ShaderError::Unsupported { .. })) {
        return settled(original, paired_err);
    }
    let edges = threading::constant_edges(p, st);
    if edges.is_empty() {
        return settled(original, paired_err);
    }
    let threaded = (|| -> Result<Form, ShaderError> {
        let tp = ir::thread_edges(p, &edges)?;
        let tst = structure::structure(&tp)?;
        let tio = io::raise(&tp, native)?;
        let tres = resource::track(&tp, &native.layout, native.stage, Some(&tst))?;
        lower::take_needs();
        let attempt = emit_program(c, native, &tp, &tst, &tio, &tres);
        let tneeds = lower::take_needs();
        let out = match attempt {
            // (a descriptor joined after a per-lane skip, as above: widened where possible in a
            // compute program, else each lane's own rather than no translation)
            Err(ShaderError::Unsupported { offset, what }) if what == lower::LANE_MASK => {
                if native.stage == HwStage::Cs {
                    widen_seeded(
                        c,
                        native,
                        &tp,
                        &tst,
                        &tio,
                        &tres,
                        Err(ShaderError::Unsupported { offset, what }),
                        &tneeds,
                    )
                    .or_else(|_| {
                        lower::with_split_joins(|| emit_program(c, native, &tp, &tst, &tio, &tres))
                    })
                } else {
                    lower::with_split_joins(|| emit_program(c, native, &tp, &tst, &tio, &tres))
                }
            }
            r => r,
        };
        out.map(|(shader, _)| shader)
    })();
    if threaded.is_err() && deferred_split_joins {
        let split = lower::with_split_joins(|| emit_program(c, native, p, st, io, res));
        return settled(split.map(|(shader, _)| shader), paired_err);
    }
    settled(threaded, paired_err)
}

#[cfg(test)]
thread_local! {
    /// How many branches the last [`widen`] on this thread took wave-wide, for tests.
    pub(super) static WIDENED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many widened `emit_program` iterations the last [`widen`] on this thread ran, for tests.
    pub(super) static WIDEN_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What [`widen`] stops with for a group barrier in a widened branch's region in a thread group
/// of several console waves.
const BARRIER_IN_WIDE: ShaderError = ShaderError::Unsupported {
    offset: 0,
    what: "a group barrier in a wave-wide branch in a thread group of several console waves",
};

/// Whether a group barrier (`s_barrier`) of `p` stands in the region of one of the branches
/// `wide` names (closing those IR blocks); where the regions are not known (an indirect exit),
/// whether `p` has a group barrier at all.
fn barrier_in_wide(
    p: &ir::Program,
    st: &structure::Structured,
    wide: &std::collections::HashSet<usize>,
) -> bool {
    let barrier = |blk: &ir::Block| blk.insts.iter().any(|i| i.name() == "s_barrier");
    if wide.is_empty() || !p.blocks.iter().any(barrier) {
        return false;
    }
    let Some(regions) = lower::branch_regions(st, true) else {
        return true;
    };
    regions.iter().filter(|(b, _)| wide.contains(b)).any(|(_, region)| {
        region
            .iter()
            .enumerate()
            .any(|(blk, &inside)| inside && p.blocks.get(blk).is_some_and(barrier))
    })
}

/// `p` (a console wave64 compute program on a host of 32-lane waves) with the per-lane
/// branches around its cross-lane code taken wave-wide ([`structure::structure_wide`]): the
/// lowering names the blocks where the two host waves must meet and could not
/// (`lower::take_needs`), the branches whose regions hold them are widened, and so on until
/// it translates or a branch cannot be widened. Only where a thread group is one console
/// wave: with several, the waves of a group would decide differently and a barrier inside
/// such a branch would wait for threads that never come.
///
/// A program whose console waves are the host's (the first arm below) is taken wave-wide in
/// a group of several waves too: each wave then takes a widened branch on its own, as the
/// console's waves do, and nothing has the waves meet. That holds only while no group
/// barrier (`s_barrier`) of the program stands in a widened branch's region: a wave that does
/// not enter would leave the others waiting there. Such a program is not widened
/// ([`BARRIER_IN_WIDE`]); `emit_forms` then goes on with the program's other forms.
///
/// `per_lane_resources`: the resources are tracked on the per-lane form of the program
/// instead of the widened one. A waterfall loop is proven on what a lane knows where it
/// enters the loop ([`resource::track`]); inside a widened branch a lane knows nothing of
/// its own EXEC bit, the proof fails, and the loop's first-lane read would be exchanged
/// between the host waves inside a loop each lane leaves on its own. The loop is the same
/// console code either way: a lane in EXEC is served on the pass that reads its own value,
/// and a lane outside EXEC (which the per-lane form does not bring there) has every
/// instruction of the loop masked off and leaves after one pass.
fn widen_can_run(native: &NativeProgram) -> Result<(), ShaderError> {
    const NOT: ShaderError = ShaderError::Unsupported {
        offset: 0,
        what: "wave-wide branches in a thread group of several console waves",
    };
    match native.io {
        // (a program whose waves are the host's meets no one: no barrier, any group)
        crate::native::StageIo::Cs(_) if !(native.wave64 && host_uses_wave32()) => Ok(()),
        crate::native::StageIo::Cs(cs) if cs.threads.iter().product::<u32>() == 64 => Ok(()),
        _ => Err(NOT),
    }
}

/// [`widen`] seeded from an already-run per-lane attempt `(st, io, res)` that left `initial_needs`:
/// skips re-running the un-widened `wide = {}` iteration and reuses `io`.
#[allow(clippy::too_many_arguments)]
fn widen_seeded(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
    initial: Result<(Form, Option<u32>), ShaderError>,
    initial_needs: &[usize],
) -> Result<(Form, Option<u32>), ShaderError> {
    widen_can_run(native)?;
    if initial_needs.is_empty() {
        #[cfg(test)]
        {
            WIDENED.set(0);
            WIDEN_PASSES.set(0);
        }
        return initial;
    }
    let wide: std::collections::HashSet<usize> =
        lower::branches_around_of(p, st, res, initial_needs)
            .unwrap_or_default()
            .into_iter()
            .collect();
    if wide.is_empty() {
        #[cfg(test)]
        {
            WIDENED.set(0);
            WIDEN_PASSES.set(0);
        }
        return initial;
    }
    widen_loop(c, native, p, io, None, wide)
}

fn widen(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    per_lane_resources: bool,
) -> Result<(Form, Option<u32>), ShaderError> {
    widen_can_run(native)?;
    let io = io::raise(p, native)?;
    let per_lane = if per_lane_resources {
        let st = structure::structure(p)?;
        Some(resource::track(p, &native.layout, native.stage, Some(&st))?)
    } else {
        None
    };
    widen_loop(
        c,
        native,
        p,
        &io,
        per_lane.as_ref(),
        std::collections::HashSet::new(),
    )
}

fn widen_loop(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    io: &io::Io,
    per_lane: Option<&resource::Resources>,
    mut wide: std::collections::HashSet<usize>,
) -> Result<(Form, Option<u32>), ShaderError> {
    // (a thread group of several console waves: see above)
    let several_waves = match native.io {
        crate::native::StageIo::Cs(cs) => {
            cs.threads.iter().product::<u32>() > if native.wave64 { 64 } else { 32 }
        }
        _ => false,
    };
    #[cfg(test)]
    let mut passes = 0usize;
    loop {
        #[cfg(test)]
        {
            passes += 1;
        }
        let st = structure::structure_wide(p, &wide)?;
        if several_waves && barrier_in_wide(p, &st, &wide) {
            return Err(BARRIER_IN_WIDE);
        }
        let tracked;
        let res = match per_lane {
            Some(res) => res,
            None => {
                tracked = resource::track(p, &native.layout, native.stage, Some(&st))?;
                &tracked
            }
        };
        lower::take_needs();
        let r = emit_program(c, native, p, &st, io, res);
        let needs = lower::take_needs();
        // (or translated for 64-lane waves still: shared memory read and written where not
        // every lane runs, whose blocks the lowering names too)
        let stuck = !needs.is_empty()
            && (matches!(&r, Err(ShaderError::Unsupported { what, .. })
                if lower::needs_every_lane(what) || *what == lower::LANE_MASK)
                || matches!(&r, Ok((_, Some(64)))));
        if !stuck {
            // The console-wave form ([`lower::with_made`]) gives every thread the console
            // wave's scalars only if none written where some lanes run is read where the
            // others run too (a thread that skipped the writer would hold another value):
            // refused otherwise.
            if lower::made_on() && r.is_ok() {
                let escapes = lower::scalar_escapes(p, &st);
                if escapes.is_none_or(|e| !e.is_empty()) {
                    return Err(ShaderError::Unsupported {
                        offset: 0,
                        what: "a scalar written where some lanes run, read where the others run",
                    });
                }
            }
            #[cfg(test)]
            {
                WIDENED.set(wide.len());
                WIDEN_PASSES.set(passes);
            }
            return r;
        }
        let more: Vec<usize> = lower::branches_around_of(p, &st, res, &needs)
            .unwrap_or_default()
            .into_iter()
            .filter(|b| !wide.contains(b))
            .collect();
        if more.is_empty() {
            #[cfg(test)]
            {
                WIDENED.set(wide.len());
                WIDEN_PASSES.set(passes);
            }
            return r;
        }
        wide.extend(more);
    }
}

/// The bits of a corner's vertex index in a mesh primitive export. The hardware's export
/// gives each corner ten bits: a 9-bit index and above it the corner's edge flag (bits 9,
/// 19 and 29), which is no part of the index. `LARP_MESH_EDGE_FLAGS=1` reads it so;
/// without it all ten bits are taken as the index, and a primitive with an edge flag set
/// names a vertex past the declared count and is culled.
fn corner_index_mask() -> u32 {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("LARP_MESH_EDGE_FLAGS").is_some_and(|v| v == "1")) {
        0x1FF
    } else {
        0x3FF
    }
}

/// A console wave64 compute program for a host of 32-lane waves, exact and without a group
/// barrier in its body: the program as the console runs it, each host thread running two
/// console lanes.
///
/// Every branch on a lane mask is taken by the whole wave ([`structure::structure_wide`]
/// with all of them), so the lanes of a wave stay together from the first instruction to the
/// last as on the console, EXEC is a guard on each vector instruction, and a scalar register
/// holds the wave's one value. Lowered as for a host of 64-lane waves, that is the console's
/// program lane for lane. [`lower::with_lane_pairs`] then gives each host thread lanes `n` and
/// `n + 32` of a console wave: a host wave of 32 holds all 64, and a ballot, a reduction, a
/// first-lane read is the console wave's without anything crossing between host waves.
///
/// For a thread group of whole console waves that uses no group memory (the console waves of
/// a group then share nothing; each is a host wave of the group's `threads / 2` host
/// threads). A single console wave may also use group memory, since both lanes
/// of each pair access it in console instruction order within one host wave.
///
/// `own`: the resources as traced for lanes that take their own paths, for a program whose
/// descriptors cannot be traced here. Reaching a block says nothing of a lane where the lanes
/// stay together, so a descriptor the code keeps in VGPRs, written behind a branch and read
/// behind the same one, looks like one some of its readers did not write. What a lane holds
/// does not depend on the form, so the proof on its own path serves, as in [`widen`], where
/// lowering can go by it ([`resource::Resources::hold_together`]).
fn lane_pairs(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    own: Option<&resource::Resources>,
) -> Result<(HostShader, Option<u32>), ShaderError> {
    let per_lane = structure::structure(p)?;
    let wide: std::collections::HashSet<usize> =
        (0..p.blocks.len()).filter(|&b| per_lane.wave_any.get(b).copied().flatten().is_some()).collect();
    let st = structure::structure_wide(p, &wide)?;
    let io = io::raise(p, native)?;
    let res = match (
        resource::track(p, &native.layout, native.stage, Some(&st)),
        own,
    ) {
        (Ok(res), _) => res,
        (Err(_), Some(own)) => own.hold_together(p, &native.layout, native.stage, &per_lane)?,
        (Err(refused), None) => return Err(refused),
    };
    lower::take_needs();
    let r = lower::with_lane_pairs(|| emit_program(c, native, p, &st, &io, &res));
    lower::take_needs();
    r.map(|(form, wave)| (form.shader, wave))
}

/// The translated program, and the wave size it requires of the host.
fn emit_program(
    c: &Container,
    native: &NativeProgram,
    p: &ir::Program,
    st: &structure::Structured,
    io: &io::Io,
    res: &resource::Resources,
) -> Result<(Form, Option<u32>), ShaderError> {
    let sig = |fourcc| -> Result<Vec<container::SigElement>, ShaderError> {
        match c.part(fourcc) {
            Some(part) => signature(part.data),
            None => Ok(Vec::new()),
        }
    };
    let pixel = native.stage == HwStage::Ps;
    let mut inputs = sig(FourCC::ISG1)?;
    let mut outputs = sig(FourCC::OSG1)?;
    // Interpolation as the console container's PSV0 declares it, falling back
    // to DXC's defaults when no PSV0 is present; pixel inputs that are read
    // also get the mode their barycentrics say.
    let psv_modes = c
        .part(FourCC::PSV0)
        .and_then(|p| psv_interps(p.data, pixel));
    let interpolated = if pixel { &mut inputs } else { &mut outputs };
    for e in interpolated {
        let from_psv = psv_modes.as_ref().and_then(|m| {
            let key = match e.row {
                Some(r) => (true, r, e.col, 0),
                None => (false, 0, 0, e.kind),
            };
            m.get(&key).copied().filter(|&mode| mode != 0)
        });
        e.interp = from_psv.unwrap_or(match (e.kind, e.comp) {
            (3, _) => 4,
            // Constant, as DXC declares it (the AMD compiler crashed on a
            // front face without a mode).
            (13, _) => 1,
            // Until a read says which mode (`lower`).
            (28, _) => 2,
            (0 | 6 | 7, 9) => 2,
            (0, _) => 1,
            _ => 0,
        });
    }
    // With a conservative depth output (SV_DepthLessEqual, GreaterEqual) DXIL
    // wants the position centroid (or per sample), as DXC declares it then.
    if pixel && outputs.iter().any(|e| matches!(e.kind, 18 | 19)) {
        for e in inputs.iter_mut().filter(|e| e.kind == 3) {
            if !matches!(e.interp, 5 | 7) {
                e.interp = 5;
            }
        }
    }
    // Per-primitive outputs are constant. The console never exports a
    // primitive id or cull flag a mesh shader writes (it culls with the
    // primitive export), so those rows are left out.
    let mut prims = sig(FourCC::PSG1)?;
    prims.retain(|e| !matches!(e.kind, 10 | 30));
    for e in &mut prims {
        e.interp = 1;
    }
    // A mesh group's id arrives multiplied by max(threads, vertices,
    // primitives) (the code divides by that); the thread count is in PSV0
    // from runtime info version 2 on.
    // shortcut: older containers fall back to the group's lane count, right
    // when the HLSL group fills its waves (the title's do).
    let mesh_stride = match &native.io {
        crate::native::StageIo::Ms(ms) => {
            let psv = c.part(FourCC::PSV0).map(|p| p.data);
            let threads = psv
                .filter(|d| crate::dxbc::u32_at(d, 0).is_ok_and(|n| n >= 48))
                .and_then(|d| crate::dxbc::u32_at(d, 4 + 36).ok());
            threads.map_or(ms.threads, |t| {
                t.max(ms.max_vertices).max(ms.max_primitives)
            })
        }
        _ => 0,
    };
    let parts = lower::Parts {
        native,
        p,
        st,
        io,
        res,
        inputs,
        outputs,
        prims,
        mesh_stride,
    };
    let idle_lds = by_hash::idle_lds_reads(c);
    let mut l = lower::with_idle_lds_reads(idle_lds, || lower::lower(&parts))?;
    let decode_samplers = |samplers: &[[u32; 4]], cmp: u64| -> Vec<StaticSampler> {
        samplers
            .iter()
            .enumerate()
            .map(|(n, &w)| {
                let mut s = StaticSampler::from_words(w);
                if cmp >> n & 1 != 0 {
                    s.filter |= 0x80;
                }
                s
            })
            .collect()
    };
    let mut static_samplers = decode_samplers(&l.samplers, l.cmp_samplers);
    // Unified root signatures (`LARP_UNIFIED_ROOTS`) declare every title sampler at
    // its `TITLE_SAMPLERS` index: lower the program again with its samplers bound
    // at those registers. Off (the default), nothing here runs.
    if unified_roots_enabled()
        && let Some(regs) = canonical_sampler_regs(&static_samplers)
        && regs.iter().enumerate().any(|(n, &r)| r != n as u32)
    {
        // The first lowering's side state on this thread is forgotten: only the
        // remapped one stands.
        lower::take_needs();
        lower::take_live_quads();
        l = shader::with_sampler_regs(&regs, || lower::with_idle_lds_reads(idle_lds, || lower::lower(&parts)))?;
        static_samplers = decode_samplers(&l.samplers, l.cmp_samplers);
    }
    f16native::attempt(&l.dxil, std::mem::take(&mut l.f16_sites));
    let wave_size = l.wave_size;
    let shader = HostShader {
        stage: native.stage,
        dxil: l.dxil,
        user_data: l.user_data,
        static_samplers,
        samplers: l.samplers,
        root_cbvs: l.root_cbvs,
        root_srvs: l.root_srvs,
        root_uavs: l.root_uavs,
        root_indexed_views: res.root_indexed_views.clone(),
        half_views: l.half_views,
        half_accesses: l.half_accesses,
        lds_meetings: l.lds_meetings,
        constant_reads: l.constant_reads,
        slot_views: l.slot_views,
        promoted_cbvs: l.promoted_cbvs,
        promoted_srvs: l.promoted_srvs,
        promoted_table_srvs: l.promoted_table_srvs,
        promoted_bundle: l.promoted_bundle,
        promoted_samplers: l.promoted_samplers,
        promoted_table_uavs: l.promoted_table_uavs,
        raw_uav_shift_base: l.raw_uav_shift_base,
        packed_shifts: l.packed_shifts,
        direct_tables: lower::direct_tables_enabled(),
    };
    // 12-20 N5 begin
    // 12-20 (n5e). Only the old path binds a view by an index it works out at
    // bind time; the native form computes that index in the shader, so the
    // note of it is dropped (it is no reason to refuse the form).
    let mut shader = shader;
    if NATIVE_BIND.get() {
        shader.root_indexed_views.clear();
    }
    // 12-20. Each range the program declares must fit a checked table
    // of the right kind. A range starting inside a slot has no host index.
    if NATIVE_BIND.get() {
        use crate::native::ResourceType;
        for r in native.used.iter().filter(|r| r.root == RootType::Table) {
            let (kind, any, step) = match r.kind {
                ResourceType::Sampler => (USER_NATIVE_SAMPLERS, USER_NATIVE_SAMPLERS_ANY, 4),
                ResourceType::Cbv | ResourceType::Srv | ResourceType::Uav => (USER_NATIVE_VIEWS, USER_NATIVE_VIEWS_ANY, 8),
                ResourceType::Other(_) => return Err(ShaderError::Unsupported { offset: 0, what: "unknown native table range" }),
            };
            // 12-20 (step 4). A table read by a computed index has no span, only its word.
            // 12-20 (fixa). The check follows the reads, not the declarations: a range no
            // read reaches through the native index (declared but unread, or read only as
            // data, e.g. its base as a number) has no word for its slot and binds nothing,
            // so it is no reason to refuse; a range that is read has its word, whose span
            // covers every fixed read (`native_word`), and a fixed read off a whole
            // descriptor is refused where it is made (`native_index`). Only a range whose
            // slot has a word yet starts off a whole descriptor below every read is left.
            let words: Vec<&UserData> = shader
                .user_data
                .iter()
                .filter(|u| u.slot == r.slot && (u.root == RootType::Other(kind) || u.root == RootType::Other(any)))
                .collect();
            if words.is_empty() {
                continue;
            }
            let computed = words.iter().any(|u| u.root == RootType::Other(any));
            let spans = words.iter().any(|u| u.root == RootType::Other(kind) && u.dword > r.table_offset_dwords / step);
            if !computed && !spans && !r.table_offset_dwords.is_multiple_of(step) {
                return Err(ShaderError::Unsupported { offset: 0, what: "unmapped native table range" });
            }
        }
    }
    // 12-20. Every root buffer must come from a title descriptor, but for
    // the window of native memory. The refusal says which rule it broke.
    if NATIVE_BIND.get()
        && let Some(what) = native_refusal(&shader, &native.layout)
    {
        return Err(ShaderError::Unsupported { offset: 0, what });
    }
    // 12-20 N5 end
    Ok((
        Form {
            shader,
            loop_barriers: l.loop_barriers,
            split_lds_atomics: l.split_lds_atomics,
        },
        wave_size,
    ))
}

/// Per-element interpolation modes from a console container's `PSV0` part,
/// keyed by `(allocated, row, col, unallocated_kind)`.
fn psv_interps(
    d: &[u8],
    inputs: bool,
) -> Option<std::collections::HashMap<(bool, u32, u8, u8), u8>> {
    use crate::dxbc::u32_at;
    let info_sz = u32_at(d, 0).ok()? as usize;
    if info_sz < 36 || 4 + info_sz > d.len() {
        return None;
    }
    let in_el = usize::from(*d.get(4 + 28)?);
    let out_el = usize::from(*d.get(4 + 29)?);
    let mut pos = 4 + info_sz;
    let res_cnt = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if res_cnt > 0 {
        let res_sz = u32_at(d, pos).ok()? as usize;
        pos = pos.checked_add(4)?.checked_add(res_cnt.checked_mul(res_sz)?)?;
    }
    let str_len = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(str_len)?;
    let idx_cnt = u32_at(d, pos).ok()? as usize;
    pos = pos.checked_add(4)?.checked_add(idx_cnt.checked_mul(4)?)?;
    if pos >= d.len() {
        return Some(std::collections::HashMap::new());
    }
    let el_sz = u32_at(d, pos).ok()? as usize;
    pos += 4;
    if el_sz < 14 {
        return None;
    }
    let (start, count) = if inputs { (0, in_el) } else { (in_el, out_el) };
    let end = start.checked_add(count)?;
    if pos.checked_add(end.checked_mul(el_sz)?)? > d.len() {
        return None;
    }
    let mut out = std::collections::HashMap::with_capacity(count);
    for k in start..end {
        let e = &d[pos + k * el_sz..pos + (k + 1) * el_sz];
        let alloc = e[10] >> 6 & 1 != 0;
        let key = if alloc {
            (true, u32::from(e[9]), (e[10] >> 4) & 3, 0)
        } else {
            (false, 0, 0, e[11])
        };
        out.insert(key, e[13]);
    }
    Some(out)
}

/// The rows of an `ISG1`/`OSG1` part.
fn signature(part: &[u8]) -> Result<Vec<container::SigElement>, ShaderError> {
    use crate::dxbc::u32_at;
    let count = u32_at(part, 0)? as usize;
    let base = u32_at(part, 4)? as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = base + 32 * i;
        let name_at = u32_at(part, at + 4)? as usize;
        let name = part
            .get(name_at..)
            .and_then(|s| s.split(|&b| b == 0).next())
            .ok_or(ShaderError::Malformed("signature name out of bounds"))?;
        let mask = *part
            .get(at + 24)
            .ok_or(ShaderError::Malformed("truncated"))?;
        if u32_at(part, at + 28)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a minimum-precision signature element",
            });
        }
        if u32_at(part, at)? != 0 {
            return Err(ShaderError::Unsupported {
                offset: 0,
                what: "a signature element of another stream",
            });
        }
        let kind = match u32_at(part, at + 12)? {
            0 => 0,
            1 => 3,
            2 => 6,
            3 => 7,
            4 => 4,
            5 => 5,
            6 => 1,
            7 => 10,
            8 => 2,
            9 => 13,
            10 => 12,
            64 => 16,
            65 => 17,
            66 => 14,
            67 => 19,
            68 => 18,
            69 => 20,
            70 => 15,
            23 => 28, // barycentrics
            25 => 30, // cull primitive
            _ => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: "a system value in the signature",
                });
            }
        };
        // 16-bit elements are declared 32-bit; reading or writing one
        // converts (16-bit values travel packed on the console).
        let raw = u32_at(part, at + 16)?;
        let comp = match (kind, raw) {
            // DXIL declares the front face a uint (the validator insists).
            (13, _) => 5,
            (_, 1 | 4) => 5,
            (_, 2 | 5) => 4,
            (_, 3 | 6) => 9,
            (_, c) => {
                return Err(ShaderError::Unsupported {
                    offset: 0,
                    what: match c {
                        0 => "a signature element of unknown type",
                        _ => "a 64-bit signature element",
                    },
                });
            }
        };
        let register = u32_at(part, at + 20)?;
        out.push(container::SigElement {
            name: String::from_utf8_lossy(name).into_owned(),
            index: u32_at(part, at + 8)?,
            kind,
            comp,
            interp: 0,
            row: (register != u32::MAX).then_some(register),
            col: mask.trailing_zeros().min(3) as u8,
            cols: mask.count_ones().max(1) as u8,
            usage: 0,
            half: (4..=6).contains(&raw),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod kills_go_on_tests {
    use super::{KillsGoOn, kills_go_on_default_for, kills_go_on_key_of, kills_go_on_takes, rdna2_device, read_kills_go_on};

    const A: u64 = 0xc10e_7d95_d826_6d2a;
    const B: u64 = 0x43fc_2af1_f709_20f1;

    #[test]
    fn rdna_exclusions_only_change_the_five_programs_on_an_enabled_amd_host() {
        let (policy, unread) = read_kills_go_on(Some(" RDNA-exclusions "));
        assert!(unread.is_empty());
        assert_eq!(policy, KillsGoOn::RdnaExclusions);
        for hash in super::RDNA_DISCARD_PROGRAMS {
            assert!(kills_go_on_takes(&KillsGoOn::ByHost, true, true, hash));
            assert!(!kills_go_on_takes(&policy, true, true, hash));
            assert!(kills_go_on_takes(&KillsGoOn::All, true, true, hash));
            assert!(kills_go_on_takes(&KillsGoOn::Named(vec![hash]), true, true, hash));
        }
        let other = A + 1;
        assert!(kills_go_on_takes(&policy, true, true, other));
        assert!(!kills_go_on_takes(&policy, true, false, other));
        assert!(!kills_go_on_takes(&policy, false, true, other));
        assert_eq!(kills_go_on_key_of(true, &policy, true, true).as_deref(), Some("rdna-exclusions"));
        assert_eq!(kills_go_on_key_of(false, &policy, true, true), None);
        assert_eq!(kills_go_on_key_of(true, &policy, false, true), None);
        assert_eq!(kills_go_on_key_of(true, &policy, true, false), None);
    }

    /// `LARP_KILLS_GO_ON` unset takes every program on an AMD host (but an RX 6000 one), and
    /// the cache keys `all` there. `0` and its other words take none and are in no key, so a
    /// run with them is translated as before the form. A list takes the programs it names.
    #[test]
    fn kills_go_on_is_an_amd_hosts_default_and_zero_turns_it_off() {
        for unset in [None, Some(""), Some("  ")] {
            let (asked, unread) = read_kills_go_on(unset);
            assert_eq!(asked, KillsGoOn::ByHost, "{unset:?}");
            assert!(unread.is_empty(), "{unset:?}");
            assert!(kills_go_on_takes(&asked, true, true, A) && kills_go_on_takes(&asked, true, true, B), "{unset:?}");
            assert_eq!(asked.key(true).as_deref(), Some("all"), "{unset:?}");
        }
        for off in ["0", "off", " NONE ", "false", "no"] {
            let (asked, unread) = read_kills_go_on(Some(off));
            assert_eq!(asked, KillsGoOn::None, "{off:?}");
            assert!(unread.is_empty(), "{off:?}");
            for (host, default) in [(false, false), (true, false), (true, true)] {
                assert!(
                    !kills_go_on_takes(&asked, host, default, A) && !kills_go_on_takes(&asked, host, default, B),
                    "{off:?} host={host} default={default}"
                );
                assert_eq!(asked.key(default), None, "{off:?} default={default}");
            }
        }
        let (asked, _) = read_kills_go_on(Some("0xC10E7D95D8266D2A"));
        assert_eq!(asked, KillsGoOn::Named(vec![A]));
        assert!(kills_go_on_takes(&asked, true, true, A) && !kills_go_on_takes(&asked, true, true, B));
        let (asked, _) = read_kills_go_on(Some(" C10E7D95D8266D2A , 0x43fc2af1f70920f1,c10e7d95d8266d2a,"));
        assert_eq!(asked, KillsGoOn::Named(vec![B, A]));
        for all in ["1", "on", "All", " YES ", "all,c10e7d95d8266d2a", "yes,0x43fc2af1f70920f1"] {
            assert_eq!(read_kills_go_on(Some(all)).0, KillsGoOn::All, "{all:?}");
        }
    }

    /// `LARP_KILLS_GO_ON` picks among the programs `LARP_NO_LIVE_QUADS` takes. Where that takes
    /// none (`LARP_NO_LIVE_QUADS=0`) no translation changes with it, so the cache's key has
    /// nothing of it, unset or set: setting it there translates no shader again. Where
    /// `LARP_NO_LIVE_QUADS` is on, the key is the switch as read.
    #[test]
    fn kills_go_on_is_in_no_key_where_no_live_quads_takes_no_program() {
        let read = |value: Option<&str>| read_kills_go_on(value).0;
        let key = |no_live: bool, value: Option<&str>, host: bool| kills_go_on_key_of(no_live, &read(value), host, host);
        for value in [None, Some("all"), Some("0"), Some("c10e7d95d8266d2a"), Some("of")] {
            assert_eq!(key(false, value, true), None, "{value:?}");
        }
        assert_eq!(key(true, None, true).as_deref(), Some("all"));
        assert_eq!(key(true, Some("all"), true).as_deref(), Some("all"));
        assert_eq!(key(true, Some("0"), true), None);
        let list = key(true, Some("c10e7d95d8266d2a,0x43FC2AF1F70920F1"), true);
        assert_eq!(list.as_deref(), Some("43fc2af1f70920f1,c10e7d95d8266d2a"));
        for value in [None, Some("all"), Some("c10e7d95d8266d2a")] {
            assert_eq!(key(true, value, false), None, "{value:?}");
        }
    }

    /// On an RX 6000 card (RDNA 2) the form is not confirmed: unset takes no program there and
    /// the cache's key has nothing of it, so the translations are the ones from before the form.
    /// Asked for there (`all`, a list), it is taken as on another AMD card.
    #[test]
    fn kills_go_on_is_off_on_rdna2_unless_asked_for() {
        let read = |value: Option<&str>| read_kills_go_on(value).0;
        assert!(kills_go_on_default_for(true, false));
        assert!(!kills_go_on_default_for(true, true));
        assert!(!kills_go_on_default_for(false, false) && !kills_go_on_default_for(false, true));
        let default = kills_go_on_default_for(true, true);
        let key = |value: Option<&str>| kills_go_on_key_of(true, &read(value), true, default);
        for value in [None, Some(""), Some("0"), Some("of")] {
            assert_eq!(key(value), None, "{value:?}");
            assert!(!kills_go_on_takes(&read(value), true, default, A), "{value:?}");
        }
        assert_eq!(key(Some("all")).as_deref(), Some("all"));
        assert_eq!(key(Some("1")).as_deref(), Some("all"));
        assert_eq!(key(Some("c10e7d95d8266d2a")).as_deref(), Some("c10e7d95d8266d2a"));
        // What the key says is what is taken.
        for (value, takes) in [(None, false), (Some("0"), false), (Some("all"), true), (Some("c10e7d95d8266d2a"), true)] {
            assert_eq!(kills_go_on_takes(&read(value), true, default, A), takes, "{value:?}");
            assert_eq!(key(value).is_some(), takes, "{value:?}");
        }
        assert!(!kills_go_on_takes(&read(Some("c10e7d95d8266d2a")), true, default, B));
    }

    /// `LARP_KILLS_GO_ON` is for an AMD card: on another host it takes no program, unset and
    /// `all` included, so the translations of that host are the ones it has without the form.
    #[test]
    fn kills_go_on_takes_programs_on_an_amd_host_only() {
        for value in [None, Some("all"), Some("1"), Some("c10e7d95d8266d2a"), Some("all,c10e7d95d8266d2a")] {
            let (asked, _) = read_kills_go_on(value);
            assert!(kills_go_on_takes(&asked, true, true, A), "{value:?}");
            for default in [false, true] {
                assert!(
                    !kills_go_on_takes(&asked, false, default, A) && !kills_go_on_takes(&asked, false, default, B),
                    "{value:?}"
                );
            }
        }
    }

    /// A value of `LARP_KILLS_GO_ON` with an entry that is no hash (a mistyped `off` too) is
    /// read as unset, so an AMD host keeps its default, and the entry is named as written for
    /// the log: the mistake is not passed over in silence.
    #[test]
    fn kills_go_on_names_the_entries_it_did_not_read() {
        for (value, entry) in [("of", "of"), ("c10e7d95d8266d2a, XYZ", "XYZ"), ("c10e7d95", "c10e7d95")] {
            let (asked, unread) = read_kills_go_on(Some(value));
            assert_eq!(asked, KillsGoOn::ByHost, "{value:?}");
            assert_eq!(unread, [entry], "{value:?}");
            assert!(kills_go_on_takes(&asked, true, true, A) && !kills_go_on_takes(&asked, false, true, A), "{value:?}");
        }
        let (asked, unread) = read_kills_go_on(Some("all,Junk"));
        assert_eq!(asked, KillsGoOn::All);
        assert_eq!(unread, ["Junk"]);
    }

    /// RX 6000 cards by their device ids, and the cards beside them that are not.
    #[test]
    fn rdna2_cards_are_told_by_device_id() {
        // RX 6950 XT, 6900 XT, 6800 (Navi 21); 6700 XT (Navi 22); 6600 XT, 6600 (Navi 23);
        // 6500 XT, 6400 (Navi 24); the ends of the ranges.
        for rdna2 in [0x73A5, 0x73BF, 0x73AB, 0x73DF, 0x73FF, 0x73EF, 0x743F, 0x7422, 0x73A0, 0x7420] {
            assert!(rdna2_device(rdna2), "{rdna2:#06x}");
        }
        // RX 5700 XT (RDNA 1), 7900 XTX, 7800 XT, 7600 (RDNA 3), 9070 XT (RDNA 4), Raphael's
        // graphics; the ids just outside the ranges.
        for other in [0x731F, 0x744C, 0x747E, 0x7480, 0x73F0, 0x7550, 0x164E, 0x739F, 0x7400, 0x741F, 0x7440] {
            assert!(!rdna2_device(other), "{other:#06x}");
        }
    }
}

#[cfg(test)]
mod title_sampler_tests {
    use super::*;

    #[test]
    fn title_samplers_round_trip_and_reject_duplicates_or_unlisted() {
        let distinct: std::collections::HashSet<_> = TITLE_SAMPLERS.iter().collect();
        assert_eq!(distinct.len(), TITLE_SAMPLERS.len());
        for (i, w) in TITLE_SAMPLERS.iter().enumerate() {
            let s = title_static_sampler(w);
            assert_eq!(title_sampler_words(&s), *w);
            assert_eq!(title_sampler_index(&s), Some(i as u32));
        }
        assert_eq!(canonical_sampler_regs(&[]), Some(Vec::new()));
        let s4 = title_static_sampler(&TITLE_SAMPLERS[4]);
        let s0 = title_static_sampler(&TITLE_SAMPLERS[0]);
        assert_eq!(canonical_sampler_regs(&[s4, s0]), Some(vec![4, 0]));
        assert_eq!(canonical_sampler_regs(&[s4, s4]), None);
        let mut unlisted = s0;
        unlisted.mip_lod_bias = 0.25;
        assert_eq!(title_sampler_index(&unlisted), None);
        assert_eq!(canonical_sampler_regs(&[s0, unlisted]), None);
    }
}

#[cfg(test)]
mod paired_retry_tests {
    use super::*;

    /// A minimal translated program: what these decisions weigh is which result the program
    /// carries, not what it holds.
    fn host_shader() -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: Vec::new(),
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0; 2],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            promoted_cbvs: Vec::new(),
            promoted_srvs: Vec::new(),
            promoted_table_srvs: Vec::new(),
            promoted_bundle: 0,
            promoted_samplers: Vec::new(),
            promoted_table_uavs: Vec::new(),
            raw_uav_shift_base: 0,
            packed_shifts: false,
            direct_tables: false,
        }
    }

    /// What the lane-pair capture keeps: a refusal naming a descriptor read only as data
    /// ([`lower::ONLY_DATA`]) -- the one refusal [`emit`] retries with
    /// [`lower::with_measured_descriptors`] -- at the place it was refused at. Every other
    /// refusal names nothing that retry acts on, and a success refuses nothing, so neither
    /// is kept.
    #[test]
    fn lane_pair_capture_keeps_only_data_at_its_place() {
        let data_refused = Err(ShaderError::Unsupported {
            offset: 0x2F,
            what: lower::ONLY_DATA,
        });
        assert_eq!(
            lane_pair_data_refusal(&data_refused),
            Some((0x2F, lower::ONLY_DATA)),
            "the data refusal is kept, at the place it was refused at",
        );
        // Another refusal names nothing the retry acts on.
        let other_refused = Err(ShaderError::Unsupported {
            offset: 0x18,
            what: lower::MASK_ELSEWHERE,
        });
        assert_eq!(
            lane_pair_data_refusal(&other_refused),
            None,
            "a refusal naming anything else is not kept",
        );
        // A success refuses nothing.
        let done = Ok((host_shader(), Some(32)));
        assert_eq!(lane_pair_data_refusal(&done), None, "a success refuses nothing");
    }

    /// The final form's own refusal, for the [`settled`] tests.
    fn own_refusal() -> Result<HostShader, ShaderError> {
        Err(ShaderError::Unsupported {
            offset: 0x18,
            what: lower::MASK_ELSEWHERE,
        })
    }

    /// The final result with the lane-pair refusal preferred: the [`lower::ONLY_DATA`]
    /// refusal stands in for the final form's own refusal -- [`emit`] retries it
    /// alone, and `MEASURED` is set only there -- at the place the lane-pair form was
    /// refused at. Everything else stands as it is.
    #[test]
    fn settled_prefers_the_lane_pair_data_refusal() {
        let paired = Some((0x2F, lower::ONLY_DATA));
        // The retry acts on the lane-pair refusal, so it is the one that stands.
        assert_eq!(
            settled(own_refusal(), paired),
            Err(ShaderError::Unsupported {
                offset: 0x2F,
                what: lower::ONLY_DATA,
            }),
            "the lane-pair data refusal stands, at its own place",
        );
        // With no lane-pair refusal, the final form's own refusal stands as it is.
        assert_eq!(
            settled(own_refusal(), None),
            own_refusal(),
            "with nothing to prefer, the final form's refusal stands",
        );
        // A success is never stood in for.
        assert_eq!(settled(Ok(host_shader()), paired), Ok(host_shader()), "a success stands");
        // The retry acts on an `Unsupported` refusal alone: any other result stands as it is.
        assert_eq!(
            settled::<HostShader>(
                Err(ShaderError::Isa {
                    offset: 0x4,
                    reason: "bad isa",
                }),
                paired,
            ),
            Err(ShaderError::Isa {
                offset: 0x4,
                reason: "bad isa",
            }),
            "a refusal that is not `Unsupported` stands",
        );
    }
    #[test]
    fn emit_forms_preserves_only_data_refusal_for_measured_retry() {
        let paired = Some(Err(ShaderError::Unsupported {
            offset: 0x2F,
            what: lower::ONLY_DATA,
        }));
        assert_eq!(
            paired_or_refused(Ok(host_shader()), paired, 0x1234, true),
            Err(ShaderError::Unsupported {
                offset: 0x2F,
                what: lower::ONLY_DATA,
            }),
            "emit_forms must preserve the paired form data-only refusal for the measured retry",
        );
    }

    #[test]
    fn emit_forms_keeps_wave64_fallback_when_lane_pair_data_is_refused() {
        let paired = Some(Err(ShaderError::Unsupported {
            offset: 0x2F,
            what: lower::ONLY_DATA,
        }));
        let result = paired_or_refused(Ok(host_shader()), paired, 0x1234, false);
        assert!(matches!(result, Ok(shader) if shader.stage == HwStage::Cs));
    }
}

#[cfg(test)]
mod mesh_ls32_switch_tests {
    use super::*;

    #[test]
    fn mesh_ls32_defaults_off_and_honors_auto_and_all() {
        assert_eq!(parse_mesh_ls32(None), MeshLs32::Off);
        assert_eq!(parse_mesh_ls32(Some("")), MeshLs32::Off);
        assert_eq!(parse_mesh_ls32(Some("0")), MeshLs32::Off);
        assert_eq!(parse_mesh_ls32(Some("off")), MeshLs32::Off);
        assert_eq!(parse_mesh_ls32(Some("FALSE")), MeshLs32::Off);
        assert_eq!(parse_mesh_ls32(Some(" no ")), MeshLs32::Off);
        assert_eq!(parse_mesh_ls32(Some("invalid")), MeshLs32::Off);

        assert_eq!(parse_mesh_ls32(Some("auto")), MeshLs32::Auto);
        assert_eq!(parse_mesh_ls32(Some(" AUTO ")), MeshLs32::Auto);
        assert_eq!(parse_mesh_ls32(Some("1")), MeshLs32::Auto);
        assert_eq!(parse_mesh_ls32(Some("on")), MeshLs32::Auto);
        assert_eq!(parse_mesh_ls32(Some("TRUE")), MeshLs32::Auto);
        assert_eq!(parse_mesh_ls32(Some(" yes ")), MeshLs32::Auto);

        assert_eq!(parse_mesh_ls32(Some("all")), MeshLs32::All);
        assert_eq!(parse_mesh_ls32(Some(" ALL ")), MeshLs32::All);

        struct Reset(Option<MeshLs32>);
        impl Drop for Reset {
            fn drop(&mut self) {
                TEST_MESH_LS32.set(self.0);
            }
        }
        let _guard = Reset(TEST_MESH_LS32.get());
        TEST_MESH_LS32.set(Some(MeshLs32::Off));
        assert_eq!(mesh_ls32(), MeshLs32::Off);
        TEST_MESH_LS32.set(Some(MeshLs32::Auto));
        assert_eq!(mesh_ls32(), MeshLs32::Auto);
        TEST_MESH_LS32.set(Some(MeshLs32::All));
        assert_eq!(mesh_ls32(), MeshLs32::All);
    }
}
