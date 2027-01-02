// SPDX-License-Identifier: GPL-3.0-or-later
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer)
//! A DXIL vertex, pixel, compute or mesh shader under construction: the module,
//! the `dx.op` declarations it calls, its signatures and bound resources,
//! and the metadata and container that wrap it up (SM 6.6, validator 1.6).

use super::bitcode::{Attr, Md, Module, Ty, V};
use super::container::{self, Binding, Psv, SigElement};

mod nonuniform;

#[cfg(test)]
thread_local! {
    /// `(sampler, nonuniform)` of each view-heap handle made on this thread
    /// ([`Shader::heap_handle`]), for tests.
    pub(crate) static HEAP_HANDLES: std::cell::RefCell<Vec<(bool, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Where the shader reads its user data: `b0` in this space.
pub const USER_DATA_SPACE: u32 = 0;
/// Where immediate samplers are bound: `s<n>` in this space.
pub const SAMPLER_SPACE: u32 = 0;
/// Where root CBVs and SRVs are bound: `b<root parameter index>` and
/// `t<root parameter index>` in this space.
pub const ROOT_CBV_SPACE: u32 = 1;
/// Where Tier-3 promoted 1-DWORD root descriptor table SRVs (dynamic-offset raw
/// buffers and static-table textures/typed buffers) are bound: `t0..` in this space.
pub const PROMOTED_TABLE_SRV_SPACE: u32 = 2;
/// First shader register (`b<PROMOTED_CBV_BASE>` in [`ROOT_CBV_SPACE`]) used
/// for static table-bound constant buffers promoted to native root CBVs
/// (`LARP_PROMOTE_CBVS`).
pub const PROMOTED_CBV_BASE: u8 = 128;
/// First shader register (`t<PROMOTED_SRV_BASE>` in [`ROOT_CBV_SPACE`]) used
/// for static read-only raw/structured table buffer SRVs promoted to native
/// root SRVs (`LARP_PROMOTE_SRVS`).
pub const PROMOTED_SRV_BASE: u8 = 128;
/// Bit position in a non-heap [`SLOT_TABLES`] word where `shift >> 2` (`0..=3`,
/// for raw buffer view shifts 0, 4, 8 or 12) is packed when `HostShader::packed_shifts`
/// is true (`LARP_PACKED_SHIFTS`).
pub const SHIFT_PACK_SHIFT: u32 = 28;
/// Mask stripping [`BYTES_IN_HEAP`] and packed shift bits (`28..=31`) from a
/// [`SLOT_TABLES`] word to recover the clean host view-heap slot index.
pub const TABLE_SLOT_MASK: u32 = 0x0fff_ffff;

/// The root SRV `t<SLOT_STRIDES>` in [`ROOT_CBV_SPACE`] of a shader that
/// reads buffers through descriptors it picks from the view heap at an
/// index it computes (SM 6.6 dynamic resources): a raw buffer of
/// [`SLOT_STRIDES_COUNT`] dwords the host keeps, dword `i` the bytes per
/// element of the buffer view at heap slot `i` (0: none or not a buffer,
/// [`SLOT_STRIDE_CBV`]: a constant buffer on Radeon).
/// The console's descriptor holds that stride and its hardware multiplies
/// the element index by it; the program's code does not say it, and the
/// used-resource list only names what tables hold. A shader that has this
/// root SRV also tells the host that the buffer views of the whole heap
/// must be ready when it runs, not only those its tables name.
pub const SLOT_STRIDES: u8 = 255;
/// Dwords of the [`SLOT_STRIDES`] buffer: heap indices are clamped to it.
pub const SLOT_STRIDES_COUNT: u32 = 1 << 21;
/// Low bits of each [`SLOT_STRIDES`] dword holding the element stride.
pub const VIEW_STRIDE_BITS: u32 = (1 << 30) - 1;
/// A genuine Radeon CBV must be distinct from a texture or null slot.
/// This value survives the stride mask, leaves both format flags clear,
/// and lies above the D3D12 maximum buffer element stride (2048).
pub const SLOT_STRIDE_CBV: u32 = VIEW_STRIDE_BITS;
/// High bit of a [`SLOT_STRIDES`] dword: typed integer buffer view (`UINT`/`SINT`).
pub const VIEW_INTEGER: u32 = 1 << 31;
/// With [`VIEW_INTEGER`]: a signed (`SINT`) integer buffer format.
pub const VIEW_SIGNED: u32 = 1 << 30;

/// The root SRV `t<SLOT_SHIFTS>` in [`ROOT_CBV_SPACE`] of a shader that
/// reads a buffer through a descriptor from a table or the view heap: a raw
/// buffer of [`SLOT_STRIDES_COUNT`] dwords the host keeps, dword `i` the
/// bytes (0, 4, 8 or 12) by which the raw view at host view heap slot `i`
/// begins before the console's view it was made from (0 for any other
/// kind of view). D3D12 requires a raw view to begin on 16 bytes; the
/// console's untyped views (structured and raw) begin on any dword (the
/// instance culling's index lists), so the host makes each from
/// the 16 bytes at or below its start. The shader adds the dword to every
/// byte offset through such a view, except where the sum passes 2^32 (an
/// offset the console finds outside the view stays outside it), and takes
/// it from the bytes a size query reports. Root views have their own
/// dword for it ([`USER_VIEW_BIAS`]).
///
/// A slot that shows a host ray-tracing structure has [`SHIFT_STRUCTURE`]
/// there instead.
pub const SLOT_SHIFTS: u8 = 253;

/// The [`SLOT_SHIFTS`] dword of a host view heap slot that shows a host
/// ray-tracing structure (`larp_gpu::rt::show`), and of no other slot. A
/// replacement that picks a structure from the view heap by a slot it reads
/// from memory (a light record's) traces only a slot with it
/// (`shaders/replace/trace_shadow_rays.hlsli` `shows_structure`): any other
/// descriptor read as a structure is undefined, and on AMD RDNA 2 the walk
/// took its bytes as a node address, page-faulted in the descriptor range
/// and removed the device, or never ended and hung the GPU, at the world's
/// first frames. No raw read goes through such a slot, so no offset takes it.
pub const SHIFT_STRUCTURE: u32 = 0x80;

/// `t<SLOT_TABLES>` in [`ROOT_CBV_SPACE`] is a raw buffer of host view
/// slots the host binds for the stage: a view table's user-data dword is
/// the byte offset of the table's list there times 8, and the descriptor at
/// byte `b` of the table (its address as the console code computes it) is
/// the view at the heap slot in dword `b / 32` of the list. A stage that
/// reads a view table's descriptor lists the slot in
/// [`super::HostShader::root_srvs`]. Sampler tables are not read through
/// lists.
///
/// The dword of a constant view says where its constants lie, and the
/// shader reads them as raw bytes: with [`CONSTANTS_IN_HEAP`] set, at the
/// offset in its low 28 bits, in units of 16 bytes, of the raw view at
/// heap slot [`heap_view_slot`]; otherwise at byte 0 of the raw view at the
/// heap slot the dword names.
///
/// The dword of a buffer view may say the same of the view's bytes
/// ([`BYTES_IN_HEAP`]), except where the shader takes the dword as a slot
/// alone ([`super::HostShader::slot_views`]): the host then makes no view
/// of them.
pub const SLOT_TABLES: u8 = 252;

/// The bit of a constant view's dword in a table's list ([`SLOT_TABLES`])
/// that says its constants lie in title memory the card reads in place.
pub const CONSTANTS_IN_HEAP: u32 = 1 << 31;

/// The bit of a buffer view's dword in a table's list ([`SLOT_TABLES`])
/// that says its bytes lie in title memory the card reads in place, in the
/// form of [`CONSTANTS_IN_HEAP`]: the view's first byte is at the offset in
/// the dword's low 28 bits, in units of 16 bytes, of the raw view at heap
/// slot [`heap_view_slot`]. The view has no end there: a read past its
/// bytes reads what lies after them in the title's memory. At no entry of
/// [`super::HostShader::slot_views`].
pub const BYTES_IN_HEAP: u32 = CONSTANTS_IN_HEAP;

/// The most bytes the view at [`heap_view_slot`] may show: a list's dword
/// names an offset in 28 bits of 16 bytes ([`CONSTANTS_IN_HEAP`]), and the
/// translation keeps the byte offset of every raw load below 2^31 - 64.
pub const CONSTANTS_REACH: u64 = 0x7fff_0000;

/// The view-heap slot of the raw view of the title memory the card reads
/// in place (the title's graphics heap), which a table's constants are
/// read through by offset ([`CONSTANTS_IN_HEAP`]): the first slot past the
/// null slot that ends the title's slots ([`view_title_limit`]), the same
/// in every shader translated under one limit. The host makes the view
/// there once and never again.
pub fn heap_view_slot() -> u32 {
    view_title_limit() + 1
}

/// Entries of the loop report's buffer ([`loop_report_slot`]), a power of
/// two; an entry is four dwords.
pub const LOOP_REPORT_ENTRIES: u32 = 1 << 16;

/// The view-heap slot of the loop report's buffer ([`super::loop_report`]):
/// the slot after [`heap_view_slot`], the same in every shader translated
/// under one limit. The host shows the buffer there, writable; where it
/// does not, the slot is null and the stores do nothing.
pub fn loop_report_slot() -> u32 {
    heap_view_slot() + 1
}

/// What the loop at console offset `offset` of program `hash` stores when a
/// lane of it is stopped by the iteration limit: the entry it stores to,
/// and the entry's dwords (the hash's halves, the offset, and the three
/// exclusive-ored with a mark, by which [`loop_report_read`] tells an entry
/// two programs wrote at once from a whole one).
pub fn loop_report_entry(hash: u64, offset: u32) -> (u32, [u32; 4]) {
    let (hi, lo) = ((hash >> 32) as u32, hash as u32);
    let entry = (lo ^ offset.wrapping_mul(0x9e37_79b1)) & (LOOP_REPORT_ENTRIES - 1);
    (entry, [hi, lo, offset, hi ^ lo ^ offset ^ LOOP_REPORT_MARK])
}

const LOOP_REPORT_MARK: u32 = 0x4c4f_4f50;

/// The program and loop offset of a loop report entry, if it is whole
/// ([`loop_report_entry`]).
pub fn loop_report_read(d: [u32; 4]) -> Option<(u64, u32)> {
    (d[3] == d[0] ^ d[1] ^ d[2] ^ LOOP_REPORT_MARK).then(|| (u64::from(d[0]) << 32 | u64::from(d[1]), d[2]))
}

/// Buckets of the mesh count report's buffer ([`mesh_report_slot`]): a
/// group adds to bucket `group id & 63`, which keeps the atomics apart.
pub const MESH_REPORT_BUCKETS: u32 = 64;
/// Dwords of one bucket of the mesh count report: the cells of
/// [`mesh_report_cell`], the rest unused.
pub const MESH_REPORT_DWORDS: u32 = 16;

/// The cells of a bucket of the mesh count report (`LARP_MESH_EXACT=report`
/// or `verify`, [`super::mesh_exact`]): dword offsets in the bucket, each a
/// running sum (u32, wrapping) the host reads and differences.
pub mod mesh_report_cell {
    /// Groups of programs with a count plan, thread 0 of each.
    pub const GROUPS: u32 = 0;
    /// The program's own vertex count (clamped to the declared maximum).
    pub const VERTICES: u32 = 1;
    /// The declared maximum vertex count (what the host is told today).
    pub const VERTICES_DECLARED: u32 = 2;
    /// The program's own primitive count (clamped).
    pub const PRIMITIVES: u32 = 3;
    /// The declared maximum primitive count.
    pub const PRIMITIVES_DECLARED: u32 = 4;
    /// Verify: a count above the declared maximum before the clamp.
    pub const OVER_MAX: u32 = 5;
    /// Verify: a host wave whose lanes hold different counts.
    pub const UNEQUAL: u32 = 6;
    /// Verify: a lane at or past the primitive count exported a primitive that is not culled.
    pub const CUT_PRIMITIVES: u32 = 7;
    /// Verify: a lane at or past the vertex count exported a position.
    pub const CUT_VERTICES: u32 = 8;
    /// Verify: a primitive that is not culled names a vertex at or past the vertex count.
    pub const CUT_INDICES: u32 = 9;
    /// Groups of mesh programs without a count plan (the fallback class).
    pub const FALLBACK_GROUPS: u32 = 10;
    /// Cells in use.
    pub const USED: u32 = 11;
}

/// The view-heap slot of the mesh count report's buffer: two past
/// [`heap_view_slot`] (the slot after the loop report's), the same in every
/// shader translated under one limit. The host shows the buffer there,
/// writable; where it does not, the slot is null and the adds do nothing.
pub fn mesh_report_slot() -> u32 {
    heap_view_slot() + 2
}

/// (12-19, M5 step 1) Entries of each card-side directory the direct table
/// decode reads ([`super::direct`]): the kept-view keys of table entries and
/// of placed-table entries, one qword each. An index past it has no key
/// there, and a program reading it reads zero (the views have a size): the
/// record is not decodable and takes the null slot.
pub const DIRECT_DIRECTORY_ENTRIES: u32 = 1 << 20;

/// The view-heap slots of the direct decode's card-side directories, after
/// [`mesh_report_slot`], the same in every shader translated under one
/// limit; each a raw view the host shows only with `LARP_DIRECT_DIRECTORY=1`
/// (else the slot is null): the keys of the table's entries, the keys of the
/// placed table's entries, the serial of the frame set that owns each staging
/// slot, and four qwords of constants (the first staging slot's heap index,
/// the null slot, and the first and end title address of the heap view).
pub fn direct_table_slot() -> u32 {
    heap_view_slot() + 3
}

/// See [`direct_table_slot`].
pub fn direct_placed_slot() -> u32 {
    heap_view_slot() + 4
}

/// See [`direct_table_slot`].
pub fn direct_owner_slot() -> u32 {
    heap_view_slot() + 5
}

/// See [`direct_table_slot`].
pub fn direct_constants_slot() -> u32 {
    heap_view_slot() + 6
}

/// How many slots from [`heap_view_slot`] the host keeps for itself in a
/// view heap with the directory shown: through [`direct_constants_slot`].
pub const DIRECT_FIXED_SLOTS: u32 = 7;

/// (12-20, M5 step 8, `LARP_DIRECT_VERIFY_GPU=1`) Entries of the verify ring ([`direct_verify_slot`]), a
/// power of two; an entry is four dwords ([`direct_verify_read`]). A record's entry is chosen by where the
/// record lies, so the ring holds the latest sampled read of each of that many places at most. Entry 0 of
/// the buffer (one more than this many) is the sink the draws that were not sampled write to.
pub const DIRECT_VERIFY_ENTRIES: u32 = 1 << 16;

/// The view-heap slot of the verify ring: the slot after [`direct_constants_slot`], the same in every shader
/// translated under one limit. The host shows the buffer there, writable, only with
/// `LARP_DIRECT_VERIFY_GPU=1` (else the slot is null and the stores do nothing).
pub fn direct_verify_slot() -> u32 {
    heap_view_slot() + 7
}

/// How many slots from [`heap_view_slot`] the host keeps for itself in a view heap with the directory and
/// the verify ring shown: through [`direct_verify_slot`].
pub const DIRECT_VERIFY_FIXED_SLOTS: u32 = 8;

/// A verify ring entry's record byte, decoded word, record dword 1 and generation (dword 2), as the decode
/// stores them ([`Shader::direct_verify_report`]): none for an entry never written. The first dword has bit 0
/// set (a record lies on 32 bytes), so a written entry is never all zeros.
pub fn direct_verify_read(d: [u32; 4]) -> Option<(u32, u32, u32, u32)> {
    (d[0] & 1 != 0).then(|| (d[0] & !1, d[1], d[2], d[3]))
}

/// The buffer of the values a mesh program hands to its pixel program through memory
/// ([`super::translate_through_memory`]): the root UAV `u<SLOT_RING>` in [`ROOT_CBV_SPACE`] of the
/// mesh program, the root SRV `t<SLOT_RING>` there of the pixel program.
///
/// NVIDIA's cards keep all a mesh group hands on, at its declared size, in a small memory of the
/// shader unit for as long as the group runs: at 40 values a vertex and 128 vertices that is 20 KB,
/// one or two groups a unit, and every wait for memory stalls it. Measured on an RTX 5070 in a program
/// of its own (groups of 128 vertices, 36 to 52 values a vertex, 8 to 24 reads a vertex behind
/// branches): 2.7 to 5.9 times the groups a second with the values in memory. So the program writes a
/// record of each vertex there, its values at the rows and columns its signature gives them, and
/// hands on the position, the clip distances and where the record lies (`super::lower`'s `record_row`);
/// the pixel program reads the records of the triangle's corners and weighs them itself.
///
/// Dword 0 counts the bytes ever taken; a record lies past [`RING_START`] at the count's low bits. The
/// buffer is reused from its start when the count passes [`RING_BYTES`]: far more than the card can
/// have between a mesh group and the last pixel of its triangles.
pub const SLOT_RING: u8 = 247;
// (a slot the host takes for another of its views gets that view's address: the pixel programs read
// a ray-tracing structure for their values while this was 251)
const _: () = {
    use super::sites::{RTAS_VIEWS, SLOT_RTAS};
    assert!(SLOT_RING < SLOT_RTAS || SLOT_RING >= SLOT_RTAS + RTAS_VIEWS);
    assert!(SLOT_RING != SLOT_TABLES && SLOT_RING != SLOT_SHIFTS && SLOT_RING != SLOT_MEMORY && SLOT_RING != SLOT_STRIDES);
};
/// The root SRV `t<SLOT_WORDS>` in [`ROOT_CBV_SPACE`] of a compute shader that reads its lists of words
/// at a root address where it names the entry (`LARP_HEAP_AT_ROOT=words`, [`super::heap_at_root`]): the
/// bytes of `t<`[`SLOT_TABLES`]`>`, from the same first byte (`super::bitcode::heap_root` says why).
/// Listed beside it, never alone.
pub const SLOT_WORDS: u8 = 245;
const _: () = {
    use super::sites::SLOT_RTAS;
    assert!(SLOT_WORDS < SLOT_RING && SLOT_WORDS < SLOT_RTAS && SLOT_WORDS < SLOT_TABLES);
};
/// The bytes of records before the buffer starts over: a power of two.
pub const RING_BYTES: u32 = 1 << 27;
/// Where the records begin: past dword 0, and past every row of a signature (a record's address names
/// its row 0, which is not stored when no value has it).
pub const RING_START: u32 = 1024;
/// The buffer's size: one wave's records more than [`RING_BYTES`], as the last taken may begin right
/// before it.
pub const RING_SIZE: u64 = RING_START as u64 + RING_BYTES as u64 + (256 << 10);
/// The calls that write the records, under the names they have until the module is finished, and their
/// own. The clean-up and the passes of a mesh program (`bitcode::opt`) leave alone
/// what may read memory the program writes; nothing a mesh program of the title reads lies in this
/// buffer, so the calls go by as what they stand for, mesh outputs.
pub(crate) const RING_CALLS: [(&str, &str); 3] = [
    ("dx.op.storeVertexOutputRecord.i32", "dx.op.rawBufferStore.i32"),
    ("dx.op.storeVertexOutputRoom.i32", "dx.op.atomicBinOp.i32"),
    ("dx.op.storeVertexOutputDone", "dx.op.barrier"),
];

/// Title memory by address (`resource::MEMORY`): console code reads and
/// writes through raw 40-bit addresses it takes from root constants,
/// descriptors and other memory (the ray-tracing structure builder and the
/// programs that walk its structures). The host keeps copies of the title
/// memory shaders use; a shader with such an access finds the copy by the
/// address:
///
/// - the root SRV `t<SLOT_MEMORY>` in [`ROOT_CBV_SPACE`] is a directory of
///   [`MEMORY_PAGES`] entries of two dwords, one per 64 KiB of title
///   address space: the number of the host copy holding that page (0: none
///   yet) and the page's byte offset in that copy;
/// - copy `n` is the raw buffer view at view-heap slot `base + n`, `base`
///   the user-data dword of kind [`USER_MEMORY_BASE`]; slot `base` itself
///   reads zeros and drops writes;
/// - the root UAV `u<SLOT_FAULTS>` takes the page numbers of accesses that
///   found no copy ([`MEMORY_FAULTS`] dwords, dword 0 a sink), which the
///   host reads afterwards to make those copies for the frames to come.
pub const SLOT_MEMORY: u8 = 254;
/// See [`SLOT_MEMORY`].
pub const SLOT_FAULTS: u8 = 253;
/// Entries of the [`SLOT_MEMORY`] directory: title addresses below 128 GiB.
pub const MEMORY_PAGES: u32 = 1 << 21;
/// Dwords of the [`SLOT_FAULTS`] buffer.
pub const MEMORY_FAULTS: u32 = 4096;
/// `RootType::Other` code of a user-data dword the host computes: the view
/// heap slot of the memory copies' views ([`SLOT_MEMORY`]).
pub const USER_MEMORY_BASE: u32 = 0x100;
/// `RootType::Other` code of a user-data dword the host computes: the low
/// 32 bits of the title address of the buffer view at dword `dword` of the
/// descriptor table of root parameter `slot`; [`USER_VIEW_ADDRESS`] + 1:
/// its bits from 32 up. (Console code reads the address out of a buffer
/// descriptor and uses it as a pointer.)
pub const USER_VIEW_ADDRESS: u32 = 0x101;
/// `RootType::Other` code of a user-data dword the host computes: the
/// bytes (0 to 15) by which the raw view the host binds for the root view
/// of root parameter `slot` begins before the title's address. A raw view
/// begins on 16 bytes of its host buffer; the console's root views begin
/// anywhere (the structure builder's counters sit at addresses ending in
/// 4 and c). The shader adds the dword to every byte offset through that
/// view. Asked for every root UAV, and for the root SRVs of programs with
/// a spilled user-data table.
pub const USER_VIEW_BIAS: u32 = 0x103;
/// `RootType::Other` code of a user-data dword the host sets: the number of
/// the first thread group in x. The console dispatches any number of groups
/// in one dimension; the host at most 65,535, so a larger dispatch runs in
/// parts, each with the groups before it here. Asked for by compute programs
/// that are told the x number alone (the one-dimensional ones).
pub const USER_GROUP_BASE: u32 = 0x104;
/// `RootType::Other` code of a user-data dword the host sets: the pixels of
/// a 2 x 2 quad the draw enables (the title's quad sample mask), bit
/// `(x & 1) | (y & 1) << 1` for the pixel at window position (x, y). Asked
/// for by the quad mask variant of a pixel program
/// (`super::translate_quad_masked`) and by the pixel stage a pipeline
/// without one gets in its variant (`super::quad_mask_ps`).
/// (`sites::USER_RTAS` takes 0x105 to 0x108.)
pub const USER_QUAD_MASK: u32 = 0x109;
/// `RootType::Other` code of a user-data dword the host sets to 0. On NVIDIA,
/// every other user-data read of a graphics stage adds it to its row
/// (`lower.rs` `user_at`, `user_zero_wanted`), and so does every read of a table's
/// constant buffer promoted to a root CBV ([`Shader::row_zero`]), so the
/// row is one the driver cannot know when it compiles the program: NVIDIA
/// drivers (seen on generations 20 to 50, drivers 566 to 621) return stale
/// values for some reads of root constants at a row the code names, in pixel
/// programs of mesh-shader pipelines (objects drawn black or flashing), and of
/// promoted constant buffers (clothing, facades and shadows that flicker). The
/// same rows read at an unknown row are always right. Ported from LarpCity #2811
/// and VODKA v0.9.0 (b66448fd9, #3894), GPL-3.0-or-later.
pub const USER_ZERO: u32 = 0x10a;
/// `RootType::Other` code of a packed 32-bit user-data dword holding 2-bit
/// `(bias >> 2)` alignment shifts (`0, 4, 8, or 12` bytes) for up to 16
/// promoted static table root SRVs (`t<PROMOTED_SRV_BASE + k>`).
pub const USER_PROMOTED_SRV_SHIFTS: u32 = 0x10b;

/// `ShaderFlags` bits (metadata) and their `SFI0` feature bits.
pub(crate) mod flags {
    pub const RAW_BUFFERS: u64 = 1 << 4;
    pub const DOUBLES: u64 = 1 << 2;
    /// ForceEarlyDepthStencil (no `SFI0` bit).
    pub const EARLY_DEPTH: u64 = 1 << 3;
    pub const STENCIL_REF: u64 = 1 << 11;
    pub const TYPED_UAV_LOADS: u64 = 1 << 13;
    pub const UAVS_64: u64 = 1 << 15;
    /// A writable view declared in a stage that is neither pixel nor compute.
    pub const UAVS_AT_EVERY_STAGE: u64 = 1 << 16;
    pub const WAVE_OPS: u64 = 1 << 19;
    pub const BARYCENTRICS: u64 = 1 << 22;
    pub const LOW_PRECISION_PRESENT: u64 = 1 << 5;
    pub const NATIVE_LOW_PRECISION: u64 = 1 << 23;
    pub const INT64: u64 = 1 << 20;
    pub const ATOMIC_TYPED64: u64 = 1 << 27;
    pub const ATOMIC_HEAP64: u64 = 1 << 32;
    /// Inline ray queries (`crate::emit::sites`).
    pub const RAYTRACING_TIER_1_1: u64 = 1 << 25;
    /// Rasterizer-ordered views (`Shader::ordered_views`).
    pub const ROVS: u64 = 1 << 18;
    pub const RESOURCE_HEAP: u64 = 1 << 30;
    pub const SAMPLER_HEAP: u64 = 1 << 31;
}

pub(crate) struct Types {
    pub void: Ty,
    pub i1: Ty,
    pub i32: Ty,
    pub f32: Ty,
    pub handle: Ty,
    pub props: Ty,
    pub bind: Ty,
    pub cbuf_ret: Ty,
    pub res_ret: Ty,
}

/// What a mesh shader declares beyond its thread-group size.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Mesh {
    pub max_vertices: u32,
    pub max_primitives: u32,
    /// 1 lines, 2 triangles.
    pub topology: u8,
}

/// What a geometry shader declares: triangles in, triangle strips out on
/// stream 0, one instance.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Geometry {
    pub max_vertices: u32,
}

/// The null slot every host view heap keeps at its end (0: no limit). Shaders translated while
/// it is set read that slot for any view index at or past it. A read past a heap's end is
/// undefined: a host that caps its heap (NVIDIA at 1 000 000 views; a retail game's heap is
/// larger) hung its GPU (GPU-based validation: "descriptor heap index out of bounds"), and AMD
/// RDNA3 took a page fault and removed the device.
static VIEW_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// See [`VIEW_LIMIT`]: `null_slot` is the last slot of the host's view heap, kept null.
pub fn set_view_heap_limit(null_slot: u32) {
    VIEW_LIMIT.store(null_slot, std::sync::atomic::Ordering::Relaxed);
}

/// See [`VIEW_LIMIT`]: the null slot shaders translated now clamp view indices to (0: none).
pub fn view_heap_limit() -> u32 {
    VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

/// The end of the title's slots in the host's view heap, itself a null
/// slot (0: none). The host's own regions lie past it,
/// so an index a program computes into the heap (root type `ResourceHeap`)
/// is clamped to it; indices read from a table's list are not.
static TITLE_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// See [`TITLE_LIMIT`].
pub fn set_view_title_limit(null_slot: u32) {
    TITLE_LIMIT.store(null_slot, std::sync::atomic::Ordering::Relaxed);
}

/// See [`TITLE_LIMIT`].
pub fn view_title_limit() -> u32 {
    TITLE_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) struct Shader {
    pub m: Module,
    pub t: Types,
    pub pixel: bool,
    pub inputs: Vec<SigElement>,
    pub outputs: Vec<SigElement>,
    /// A mesh shader's per-primitive outputs.
    pub prims: Vec<SigElement>,
    /// A mesh shader (`threads` is its thread-group size).
    pub mesh: Option<Mesh>,
    /// A geometry shader (the rectangle stage, `rect.rs`); `pixel` is false.
    pub geometry: Option<Geometry>,
    /// Dwords of user data the shader reads (0: no user-data buffer).
    pub user_data: u32,
    /// Immediate samplers, bound as `s0..` in [`SAMPLER_SPACE`] (or at the
    /// canonical registers in [`Self::sampler_regs`] when non-empty).
    pub samplers: u32,
    /// Canonical static sampler register `s<reg>` for each immediate sampler
    /// `0..self.samplers`, when remapped to [`super::TITLE_SAMPLERS`] indices
    /// (empty: sequential `0..`).
    pub sampler_regs: Vec<u32>,
    /// Bit n: immediate sampler n is a comparison sampler.
    pub cmp_samplers: u64,
    /// User-data dword that holds the host's zero (`USER_ZERO`) to add to every read of a
    /// promoted constant buffer after optimization passes (`promoted_rows.rs`).
    pub row_zero: Option<u32>,
    /// Root CBVs read, by root parameter index, with their handles.
    pub root_cbvs: Vec<(u8, V)>,
    /// Root SRVs (raw buffers) read, likewise.
    pub root_srvs: Vec<(u8, V)>,
    /// Tier-3 promoted 1-DWORD descriptor-table SRVs in [`PROMOTED_TABLE_SRV_SPACE`].
    pub table_srvs: Vec<(u8, u8, u8, V)>,
    /// Promoted table samplers in [`PROMOTED_TABLE_SRV_SPACE`].
    pub table_samplers: Vec<(u8, bool, V)>,
    /// Promoted table UAVs in [`PROMOTED_TABLE_SRV_SPACE`].
    pub table_uavs: Vec<(u8, u8, u8, V)>,
    /// Root UAVs (raw buffers) read or written, likewise.
    pub root_uavs: Vec<(u8, V)>,
    /// NVAPI shader extension UAV (`u127, space99`): `(counter, stores)` handles for op98.
    nvapi_handles: Option<(V, V)>,
    /// The stage's lists of words are read at a root address ([`SLOT_WORDS`]) where the program names
    /// the entry (`LARP_HEAP_AT_ROOT=words`): declared when finished.
    pub words_at_root: bool,
    pub flags: u64,
    /// Every UAV heap handle is rasterizer ordered (`by_hash::ORDERED_VIEWS`).
    pub ordered_views: bool,
    /// Quad-masked pixel shader variant (`lower::QUAD_MASK`): injects `discard`.
    pub quad_mask: bool,
    /// Every UAV globally coherent (`lower::coherent_views_enabled`).
    pub coherent_views: bool,
    /// A compute shader with this thread-group size.
    pub threads: Option<[u32; 3]>,
    /// The wave size a compute shader requires (`WaveSize`).
    pub wave_size: Option<u32>,
    /// Thread-group shared memory, in dwords.
    pub lds_dwords: u32,
    lds: Option<V>,
    /// Dedicated wave64->2xWave32 half-exchange shared memory (`@exch`), in dwords.
    pub exch_dwords: u32,
    exch: Option<V>,
    main: V,
    pub entry: usize,
}

impl Shader {
    /// Whether a compute shader's thread group is declared as one row (see
    /// [`Shader::host_threads`]).
    pub fn flat_group(&self) -> bool {
        match (self.threads, self.wave_size, self.mesh) {
            (Some(t), Some(wave), None) => {
                wave != 0 && t[0] % wave != 0 && t.iter().product::<u32>() % wave == 0
            }
            _ => false,
        }
    }

    /// The thread group the DXIL declares: the console's, except that a
    /// compute shader requiring a wave size its group's width is not a
    /// multiple of (8x4 threads in waves of 32) declares the same threads
    /// in one row, and takes each thread's place in the console's group
    /// from its flat index.
    ///
    /// Such a shader takes a host wave to hold a wave-aligned run of the
    /// group's flat thread indices (`Lower::thread_id`). D3D12 drivers form
    /// waves that way. Vulkan promises full subgroups only to a compute
    /// shader whose group width is a multiple of the subgroup size, and
    /// vkd3d-proton asks for them only then (`state.c`: `cs_workgroup_size[0]
    /// % subgroup_size_alignment`); otherwise the lanes of a wave are the
    /// driver's choice, two threads can take the same place in the group,
    /// and the title's ray-tracing programs, which keep a stack per thread
    /// in shared memory, never finish (seen
    /// under Proton on an NVIDIA GPU: the submission stood on
    /// the card until the title's watchdog ended the run).
    pub fn host_threads(&self) -> Option<[u32; 3]> {
        let t = self.threads?;
        Some(if self.flat_group() { [t.iter().product(), 1, 1] } else { t })
    }

    pub fn new(pixel: bool) -> Self {
        let mut m = Module::default();
        if pixel {
            m.set_pixel_stage();
        }
        let void = m.void();
        let i1 = m.int(1);
        let i8 = m.int(8);
        let i32 = m.int(32);
        let f32 = m.float();
        let i8p = m.ptr(i8);
        let handle = m.named_struct("dx.types.Handle", vec![i8p]);
        let props = m.named_struct("dx.types.ResourceProperties", vec![i32, i32]);
        let bind = m.named_struct("dx.types.ResBind", vec![i32, i32, i32, i8]);
        let cbuf_ret = m.named_struct("dx.types.CBufRet.i32", vec![i32, i32, i32, i32]);
        let res_ret = m.named_struct("dx.types.ResRet.f32", vec![f32, f32, f32, f32, i32]);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let main = m.function("main", main_ty, None, true);
        let entry = m.new_block();
        let sampler_regs = SAMPLER_REGS.with(|r| r.borrow().clone());
        Shader {
            m,
            t: Types {
                void,
                i1,
                i32,
                f32,
                handle,
                props,
                bind,
                cbuf_ret,
                res_ret,
            },
            pixel,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh: None,
            geometry: None,
            user_data: 0,
            samplers: 0,
            sampler_regs,
            cmp_samplers: 0,
            row_zero: None,
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            table_srvs: Vec::new(),
            table_samplers: Vec::new(),
            table_uavs: Vec::new(),
            root_uavs: Vec::new(),
            nvapi_handles: None,
            words_at_root: false,
            flags: 0,
            ordered_views: false,
            quad_mask: false,
            coherent_views: false,
            threads: None,
            wave_size: None,
            lds_dwords: 0,
            lds: None,
            exch_dwords: 0,
            exch: None,
            main,
            entry,
        }
    }

    /// A compute shader written for waves of 64 lanes, rewritten for host waves of 32 whose
    /// threads each carry console lanes `n` and `n + 32` ([`super::bitcode`]'s lane pairs): it
    /// then requires waves of 32 and declares half the console's threads, in one row (a
    /// width that is a multiple of the wave size, so the host fills its waves). A group of
    /// several console waves gets one dword of group memory, from which its host waves take
    /// their console wave's number behind a group barrier of `mode` in the entry block, and
    /// can have no other group memory. A group of one console wave may have it: that group is
    /// one host wave, which holds all of the wave's lanes.
    pub fn pair_lanes(&mut self, mode: u32) -> Result<(), &'static str> {
        let threads = self.threads.map(|t| t.iter().product::<u32>());
        let no_memory = self.lds_dwords == 0
            && self.lds.is_none()
            && self.exch_dwords == 0
            && self.exch.is_none();
        let group = match (threads, self.wave_size, self.mesh) {
            (Some(g), Some(64), None) if g % 64 == 0 && (no_memory || g == 64) => g,
            _ => {
                return Err(
                    "lane pairs: not a compute program of whole 64-lane waves, with group memory only in one wave",
                );
            }
        };
        let counter = if group > 64 {
            self.lds_dwords = 1;
            Some((self.lds(), 0, mode))
        } else {
            None
        };
        self.m.pair_lanes(counter)?;
        self.threads = Some([group / 2, 1, 1]);
        self.wave_size = Some(32);
        self.flags |= flags::WAVE_OPS;
        Ok(())
    }

    /// The thread-group shared memory: `[lds_dwords x i32]` in address
    /// space 3.
    pub fn lds(&mut self) -> V {
        if let Some(g) = self.lds {
            return g;
        }
        let arr = self.m.array(self.lds_dwords, self.t.i32);
        let g = self.m.global("lds", arr, 3);
        self.lds = Some(g);
        g
    }

    /// Dedicated wave64->2xWave32 half-exchange shared memory (`@exch`) in
    /// address space 3, disjoint from title `@lds`. Placeholder `[1 x i32]` is
    /// resized to `[exch_dwords x i32]` in [`Shader::finish`].
    pub fn exch(&mut self) -> V {
        if let Some(g) = self.exch {
            return g;
        }
        let arr = self.m.array(1, self.t.i32);
        let g = self.m.global("exch", arr, 3);
        self.exch = Some(g);
        g
    }

    /// Calls `dx.op.<name>` (class and overload) with `opcode` and `args`.
    pub fn op(
        &mut self,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        self.op_inner(block, name, attr, ret, opcode, args, true)
    }

    /// Calls a `dx.op` without clamping its buffer offset (used for the NVAPI shader
    /// extension UAV counter token).
    pub(super) fn dx_op(
        &mut self,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        self.op_inner(block, name, attr, ret, opcode, args, false)
    }

    /// NVAPI shader extension UAV (`u127 space99`): `(counter, stores)` handles.
    pub(super) fn nvapi_handles(&mut self) -> (V, V) {
        if let Some(handles) = self.nvapi_handles {
            return handles;
        }
        let reg = self.m.i32(super::sites::NVAPI_REGISTER);
        let bind = [reg, reg, self.m.i32(super::sites::NVAPI_SPACE), self.m.i8(1)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let uniform = self.m.bool(false);
        let h = self.op(
            self.entry,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, reg, uniform],
        );
        // RWStructuredBuffer, log2(alignment)=2, stride 256. Only the
        // IncrementCounter annotation carries the HasCounter property.
        let counter = self.annotate(self.entry, h, 0x920c, 256);
        let stores = self.annotate(self.entry, h, 0x120c, 256);
        self.flags |= flags::RAW_BUFFERS;
        self.nvapi_handles = Some((counter, stores));
        (counter, stores)
    }

    /// Calls `dx.op.rawBufferLoad.i32` (opcode 139) returning
    /// `%dx.types.ResRet.i32`. When `proven_in_bounds` is true, the caller has
    /// statically proved `byte_offset <= 0x7fff_ffc0`, so the clamp of
    /// [`Shader::op`] is safely omitted.
    pub fn raw_buffer_load_i32(
        &mut self,
        block: usize,
        handle: V,
        byte_offset: V,
        mask: u8,
        align: u32,
        proven_in_bounds: bool,
    ) -> V {
        let iu = self.m.undef(self.t.i32);
        let m = self.m.i8(mask);
        let a = self.m.i32(align);
        let ret = self.m.named_struct("dx.types.ResRet.i32", vec![self.t.i32; 5]);
        self.op_inner(
            block,
            "rawBufferLoad.i32",
            Attr::ReadOnly,
            ret,
            139,
            &[handle, byte_offset, iu, m, a],
            !proven_in_bounds,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn op_inner(
        &mut self,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
        clamp: bool,
    ) -> V {
        // Only raw buffer opcodes (139/140, cap 0x7fff_ffc0) may omit the
        // clamp when statically proven in bounds; typed ops (68/69, cap
        // 0x07ff_ffff) and atomics (78/79) always stay clamped.
        let clamp = clamp || !matches!(opcode, 139 | 140);
        // A buffer offset or element index stays below 2 GiB of bytes.
        // Offsets the title computes from data wrap to near 2^32 (a record
        // before the first, `(x - 1) * stride`); the console reads zeros
        // there and so does a host that bounds the access, but NVIDIA's
        // card under vkd3d-proton adds such an offset to the buffer's
        // address without bounding it: an MMU fault on memory that is no
        // buffer's, a submission that never ends, and the title's watchdog
        // (its breadcrumbs named a different program every run; the base
        // project's pull requests 526 and 542 measured the same on an RTX
        // 5090). Clamped, the access is still past every host buffer, which
        // is bounded as before.
        let mut bounded_stack = [V::Const(0); 16];
        let bounded_heap: Vec<V>;
        let args = match opcode {
            // rawBufferLoad, rawBufferStore: bytes. bufferLoad, bufferStore:
            // elements of at most 16 bytes. atomicCompareExchange, atomicBinOp:
            // the first coordinate.
            139 | 140 | 68 | 69 | 79 | 78 if clamp => {
                let at = if opcode == 78 { 2 } else { 1 };
                let most = if matches!(opcode, 68 | 69) { 0x07ff_ffff } else { 0x7fff_ffc0 };
                let i32t = self.t.i32;
                if args.len() > at && self.m.type_of(args[at]) == i32t {
                    let last = self.m.i32(most);
                    let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[args[at], last]);
                    if args.len() <= bounded_stack.len() {
                        bounded_stack[..args.len()].copy_from_slice(args);
                        bounded_stack[at] = v;
                        &bounded_stack[..args.len()]
                    } else {
                        let mut all = args.to_vec();
                        all[at] = v;
                        bounded_heap = all;
                        &bounded_heap[..]
                    }
                } else {
                    args
                }
            }
            _ => args,
        };
        let f = if let Some(f) = self.m.existing_dx_op(name, ret, self.t.i32, args) {
            f
        } else {
            let mut params = Vec::with_capacity(1 + args.len());
            params.push(self.t.i32);
            params.extend(args.iter().map(|&a| self.m.type_of(a)));
            let fty = self.m.func_ty(ret, params);
            self.m.ptr(fty);
            self.m
                .function(&format!("dx.op.{name}"), fty, Some(attr), false)
        };
        let mut all = Vec::with_capacity(1 + args.len());
        all.push(self.m.i32(opcode));
        all.extend_from_slice(args);
        self.m.call(block, f, all)
    }

    /// The handle of the user-data constant buffer, made in the entry block.
    pub fn user_data_handle(&mut self) -> V {
        let bind = [
            self.m.i32(0),
            self.m.i32(0),
            self.m.i32(USER_DATA_SPACE),
            self.m.i8(2), // CBV
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let block = self.entry;
        let (i, f) = (self.m.i32(0), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        // The size is known in `finish`, which fixes this placeholder.
        self.annotate(block, h, 13, u32::MAX)
    }

    /// The handle of the root CBV of root parameter `slot`, made in the
    /// entry block.
    pub fn root_cbv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_cbvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(2)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 13, 65536);
        self.root_cbvs.push((slot, h));
        h
    }

    /// The handle of the root SRV (a raw buffer) of root parameter `slot`.
    pub fn root_srv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_srvs.push((slot, h));
        h
    }

    /// The handle of a Tier-3 promoted 1-DWORD descriptor-table SRV `t<slot>` in
    /// [`PROMOTED_TABLE_SRV_SPACE`], annotated with `props`, made in the entry block.
    pub fn table_srv_handle(&mut self, slot: u8, props: (u32, u32)) -> V {
        let shape = (props.0 & 0xFF) as u8;
        let comp_type = if shape == 11 {
            0u8
        } else {
            (props.1 & 0xFF) as u8
        };
        if let Some(&(_, _, _, h)) = self
            .table_srvs
            .iter()
            .find(|r| r.0 == slot && r.1 == shape && r.2 == comp_type)
        {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(PROMOTED_TABLE_SRV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, props.0, props.1);
        if shape == 11 {
            self.flags |= flags::RAW_BUFFERS;
        }
        self.table_srvs.push((slot, shape, comp_type, h));
        h
    }

    /// The handle of promoted table sampler `s<reg>` in [`PROMOTED_TABLE_SRV_SPACE`].
    pub fn table_sampler_handle(&mut self, reg: u8, cmp: bool) -> V {
        if let Some(&(_, _, h)) = self.table_samplers.iter().find(|r| r.0 == reg && r.1 == cmp) {
            return h;
        }
        let r = self.m.i32(u32::from(reg));
        let bind = [r, r, self.m.i32(PROMOTED_TABLE_SRV_SPACE), self.m.i8(3)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 14 | if cmp { 0x8000 } else { 0 }, 0);
        self.table_samplers.push((reg, cmp, h));
        h
    }

    /// The handle of promoted table UAV `u<reg>` in [`PROMOTED_TABLE_SRV_SPACE`].
    pub fn table_uav_handle(&mut self, reg: u8, props: (u32, u32)) -> V {
        let shape = (props.0 & 0xFF) as u8;
        let comp_type = (props.1 & 0xFF) as u8;
        if let Some(&(_, _, _, h)) = self
            .table_uavs
            .iter()
            .find(|r| r.0 == reg && r.1 == shape && r.2 == comp_type)
        {
            return h;
        }
        let r = self.m.i32(u32::from(reg));
        let bind = [r, r, self.m.i32(PROMOTED_TABLE_SRV_SPACE), self.m.i8(1)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, props.0 | 0x1000, props.1);
        if shape == 11 {
            self.flags |= flags::RAW_BUFFERS;
        }
        self.table_uavs.push((reg, shape, comp_type, h));
        h
    }

    /// The handle of the host ray-tracing structure `t<slot>` in [`ROOT_CBV_SPACE`]
    /// (`crate::emit::sites::SLOT_RTAS`), made in the entry block.
    pub fn rtas_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        // (shape 16: a ray-tracing structure)
        let h = self.annotate(block, h, 16, 0);
        self.flags |= flags::RAW_BUFFERS | flags::RAYTRACING_TIER_1_1;
        self.root_srvs.push((slot, h));
        h
    }

    /// The acceleration structure in a directly indexed descriptor heap slot.
    pub fn rtas_heap_handle(&mut self, block: usize, index: V) -> V {
        let h = self.heap_handle(block, index, false, false, (16, 0));
        self.flags |= flags::RAYTRACING_TIER_1_1;
        h
    }

    /// The handle of the root UAV (a raw buffer) of root parameter `slot`:
    /// `u<slot>` in [`ROOT_CBV_SPACE`].
    pub fn root_uav_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_uavs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(1)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_uavs.push((slot, h));
        h
    }

    /// The handle of immediate sampler `n` (a comparison sampler when its
    /// bit in `cmp_samplers` is set). Uses its canonical register from
    /// [`Self::sampler_regs`] when remapped, else `n`.
    pub fn sampler_handle(&mut self, block: usize, n: u32) -> V {
        let reg = self.sampler_regs.get(n as usize).copied().unwrap_or(n);
        let bind = [
            self.m.i32(reg),
            self.m.i32(reg),
            self.m.i32(SAMPLER_SPACE),
            self.m.i8(3), // sampler
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let (i, f) = (self.m.i32(reg), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        let cmp = if self.cmp_samplers >> n & 1 != 0 {
            0x8000
        } else {
            0
        };
        self.annotate(block, h, 14 | cmp, 0)
    }

    pub fn annotate(&mut self, block: usize, h: V, props0: u32, props1: u32) -> V {
        let p = [self.m.i32(props0), self.m.i32(props1)];
        let p = self.m.aggregate(self.t.props, &p);
        self.op(
            block,
            "annotateHandle",
            Attr::ReadNone,
            self.t.handle,
            216,
            &[h, p],
        )
    }

    /// A descriptor heap handle, annotated with `props`; `nonuniform` when
    /// the index may differ between lanes (`NonUniformResourceIndex`).
    pub fn heap_handle(
        &mut self,
        block: usize,
        index: V,
        sampler: bool,
        nonuniform: bool,
        props: (u32, u32),
    ) -> V {
        // 12-20 N5 begin
        // 12-20. The draw checked the entire span against the actual heap.
        // Pass the slot straight through, without the old heap's null clamp.
        if super::NATIVE_BIND.get() {
            return self.indexed_handle(block, index, sampler, nonuniform, props);
        }
        // 12-20 N5 end
        // Decide before lane scalarization so the descriptor index survives on every lane.
        let nonuniform = nonuniform::for_index(index, nonuniform);
        let index = if self.pixel
            && !nonuniform
            && !matches!(index, V::Const(_))
            && !super::lower::in_lane_pairs()
            && super::lower::heap_first_lane_enabled()
        {
            self.flags |= flags::WAVE_OPS;
            let i32t = self.t.i32;
            self.op(block, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[index])
        } else {
            index
        };
        // a view index past the host heap (`set_view_heap_limit`) reads its null slot instead
        let limit = VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed);
        // (as `dx.op.binary` UMin: a compare and select emitted here made the bitcode invalid)
        let index = if !sampler && limit != 0 {
            let null = self.m.i32(limit);
            let i32t = self.t.i32;
            let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, null]);
            v
        } else if sampler {
            // A sampler heap has at most 2,048 samplers on any host: an
            // index past that (a number read from memory the host has not
            // got yet) stays inside the largest heap there is.
            // shortcut: not the bound heap's own count, which a title
            // heap smaller than 2,048 would need.
            let last = self.m.i32(2047);
            let i32t = self.t.i32;
            let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, last]);
            v
        } else {
            index
        };
        // 12-20 N5 begin
        self.indexed_handle(block, index, sampler, nonuniform, props)
    }

    fn indexed_handle(&mut self, block: usize, index: V, sampler: bool, nonuniform: bool, props: (u32, u32)) -> V {
        // 12-20 N5 end
        self.flags |= if sampler {
            flags::SAMPLER_HEAP
        } else {
            flags::RESOURCE_HEAP
        };
        #[cfg(test)]
        HEAP_HANDLES.with(|h| h.borrow_mut().push((sampler, nonuniform)));
        let (s, n) = (self.m.bool(sampler), self.m.bool(nonuniform));
        let h = self.op(
            block,
            "createHandleFromHeap",
            Attr::ReadNone,
            self.t.handle,
            218,
            &[index, s, n],
        );
        // a UAV (bit 12) of a program of ordered views: rasterizer ordered (bit 13)
        let props0 = if self.ordered_views && props.0 & 0x1000 != 0 {
            self.flags |= flags::ROVS;
            props.0 | 0x2000
        } else {
            props.0
        };
        // (bit 14: globally coherent)
        let props0 = if self.coherent_views && props0 & 0x1000 != 0 { props0 | 0x4000 } else { props0 };
        self.annotate(block, h, props0, props.1)
    }

    /// Stores, in `block`, the loop report's entry of the loop at console
    /// offset `offset` of program `hash` ([`loop_report_entry`]) through the
    /// view at [`loop_report_slot`]. Every lane that gets here stores the
    /// same dwords.
    pub fn report_loop(&mut self, block: usize, hash: u64, offset: u32) {
        let (entry, d) = loop_report_entry(hash, offset);
        let slot = self.m.i32(loop_report_slot());
        let (s, n) = (self.m.bool(false), self.m.bool(false));
        let h = self.op(block, "createHandleFromHeap", Attr::ReadNone, self.t.handle, 218, &[slot, s, n]);
        // (a raw buffer, writable)
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RESOURCE_HEAP | flags::RAW_BUFFERS;
        let at = self.m.i32(entry * 16);
        let undef = self.m.undef(self.t.i32);
        let [d0, d1, d2, d3] = d.map(|x| self.m.i32(x));
        let (all, align) = (self.m.i8(15), self.m.i32(4));
        let void = self.t.void;
        self.op(block, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[h, at, undef, d0, d1, d2, d3, all, align]);
    }

    /// (12-20, M5 step 8) Stores, in `block`, one entry of the verify ring ([`direct_verify_slot`]) at byte
    /// `at`: the dwords `d` ([`direct_verify_read`]). Every lane that gets here stores the same dwords.
    /// The buffer is writable and shown only with `LARP_DIRECT_VERIFY_GPU=1`; elsewhere the slot is null
    /// and the store does nothing.
    pub fn direct_verify_report(&mut self, block: usize, at: V, d: [V; 4]) {
        let slot = self.m.i32(direct_verify_slot());
        let (s, n) = (self.m.bool(false), self.m.bool(false));
        let h = self.op(block, "createHandleFromHeap", Attr::ReadNone, self.t.handle, 218, &[slot, s, n]);
        // (a raw buffer, writable)
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RESOURCE_HEAP | flags::RAW_BUFFERS | flags::UAVS_AT_EVERY_STAGE;
        let undef = self.m.undef(self.t.i32);
        let [d0, d1, d2, d3] = d;
        let (all, align) = (self.m.i8(15), self.m.i32(4));
        let void = self.t.void;
        self.op(block, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[h, at, undef, d0, d1, d2, d3, all, align]);
    }

    /// The mesh count report's buffer ([`mesh_report_slot`]) as a writable
    /// raw buffer, made in `block`.
    pub fn mesh_report_handle(&mut self, block: usize) -> V {
        let slot = self.m.i32(mesh_report_slot());
        let (s, n) = (self.m.bool(false), self.m.bool(false));
        let h = self.op(block, "createHandleFromHeap", Attr::ReadNone, self.t.handle, 218, &[slot, s, n]);
        // (a raw buffer, writable)
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RESOURCE_HEAP | flags::RAW_BUFFERS;
        h
    }

    /// (12-19, M5 step 3) The raw buffer the host shows at the fixed view-heap
    /// slot `slot` (the fed heap view, or one of the direct decode's
    /// directories), read only, made in `block`. The index is not clamped to
    /// the title's slots as [`Self::heap_handle`] clamps it: these slots lie
    /// past them, by design. Where the host shows nothing there the slot is
    /// null and every read gives zero.
    pub fn fixed_raw_view(&mut self, block: usize, slot: u32) -> V {
        let slot = self.m.i32(slot);
        let (s, n) = (self.m.bool(false), self.m.bool(false));
        let h = self.op(block, "createHandleFromHeap", Attr::ReadNone, self.t.handle, 218, &[slot, s, n]);
        // (a raw buffer, read only)
        let h = self.annotate(block, h, 11, 0);
        self.flags |= flags::RESOURCE_HEAP | flags::RAW_BUFFERS;
        h
    }

    /// Kills the pixel in `block` when its bit of `mask` (a [`USER_QUAD_MASK`]
    /// dword) is clear: bit `(x & 1) | (y & 1) << 1` of its window position,
    /// read from input element `position` (`SV_Position`, the pixel's
    /// centre). A killed pixel goes on as a helper of its quad: it writes no
    /// target, no depth or stencil and stores nothing.
    pub fn kill_by_quad_mask(&mut self, block: usize, position: usize, mask: V) {
        use super::bitcode::{Bin, Cast, pred};
        self.inputs[position].usage |= 0b11;
        let one = self.m.i32(1);
        let parity = |s: &mut Self, col: u8| {
            let args = [s.m.i32(position as u32), s.m.i32(0), s.m.i8(col), s.m.undef(s.t.i32)];
            let f = s.op(block, "loadInput.f32", Attr::ReadNone, s.t.f32, 4, &args);
            let i = s.m.cast(block, Cast::FpToUi, f, s.t.i32);
            s.m.bin(block, Bin::And, i, one)
        };
        let x = parity(self, 0);
        let y = parity(self, 1);
        let y = self.m.bin(block, Bin::Shl, y, one);
        let bit = self.m.bin(block, Bin::Or, x, y);
        let shifted = self.m.bin(block, Bin::LShr, mask, bit);
        let keep = self.m.bin(block, Bin::And, shifted, one);
        let zero = self.m.i32(0);
        let kill = self.m.cmp(block, pred::EQ, keep, zero);
        self.op(block, "discard", Attr::NoUnwind, self.t.void, 82, &[kill]);
    }

    /// A native DXIL half, declaring support in the container metadata.
    pub fn half(&mut self) -> Ty {
        self.flags |= flags::NATIVE_LOW_PRECISION | flags::LOW_PRECISION_PRESENT;
        self.m.half()
    }

    /// Maximum mesh output storage (bytes) eligible for opt-in adaptive `LARP_MESH_LS32=auto`
    /// (`1`/`on`/`true`/`yes`, [`super::MeshLs32::Auto`]): compact depth/shadow/lightweight
    /// geometry meshes (`<= 8 KiB`) fold cleanly to 1 warp (`[32, 1, 1]`) for higher SM occupancy,
    /// whereas heavy high-attribute G-Buffer / foliage meshes (`> 8 KiB`) remain at `[128, 1, 1]`
    /// so output-buffer-capped SMs keep 4 active warps per workgroup.
    const MESH_LS32_AUTO_MAX_OUTPUT_BYTES: u64 = 8192;

    /// Attempts to fold a proven-safe 1D mesh shader (`threads = 32 * passes`, `passes in 2..=4`)
    /// to single-warp `[32, 1, 1]` execution on 32-lane hosts (`LARP_MESH_LS32`).
    pub(crate) fn try_fold_mesh_wave32(&mut self) -> bool {
        if !super::host_uses_wave32() {
            return false;
        }
        let mode = super::mesh_ls32();
        if mode == super::MeshLs32::Off {
            return false;
        }
        let Some(mesh) = self.mesh else {
            return false;
        };
        if mesh.topology != 2
            || self.lds_dwords != 0
            || self.lds.is_some()
            || self.exch_dwords != 0
            || self.exch.is_some()
        {
            return false;
        }
        if self.wave_size.is_some_and(|w| w != 32) {
            return false;
        }
        let Some([threads, 1, 1]) = self.threads else {
            return false;
        };
        if threads <= 32 || threads % 32 != 0 || threads > 128 {
            return false;
        }
        if mode == super::MeshLs32::Auto {
            let out_bytes = container::mesh_output_bytes(
                &self.outputs,
                &self.prims,
                mesh.max_vertices,
                mesh.max_primitives,
            );
            if out_bytes > Self::MESH_LS32_AUTO_MAX_OUTPUT_BYTES {
                return false;
            }
        }
        let passes = threads / 32;
        if self.m.fold_mesh_wave32(passes, self.t.i32) {
            self.threads = Some([32, 1, 1]);
            true
        } else {
            false
        }
    }

    /// The finished container.
    pub fn finish(mut self) -> Vec<u8> {
        if let Some(g) = self.exch {
            debug_assert!(self.exch_dwords > 0);
            self.m.resize_global_array(g, self.exch_dwords);
        }
        let ud_size = (self.user_data * 4).next_multiple_of(16);
        self.fix_user_data_size(ud_size);
        // The clean-up, before anything is declared about the code: a
        // feature whose last use it removed must not be declared (the
        // validator compares the flags with what the code uses).
        let fast_fp = super::shader_opt() & super::FAST_FP != 0;
        self.m.set_fast_fp(fast_fp);
        let strict_outputs: Vec<u32> = self
            .outputs
            .iter()
            .enumerate()
            .filter(|(_, el)| matches!(el.kind, 3 | 4 | 5 | 17 | 18 | 19))
            .map(|(id, _)| id as u32)
            .collect();
        self.m.set_strict_outputs(strict_outputs);
        self.m.set_allow_fmad_contract(fast_fp);
        if self.root_uavs.len() + self.table_uavs.len() + usize::from(self.nvapi_handles.is_some()) > 8 {
            self.flags |= flags::UAVS_64;
        }
        if self.pixel {
            for i in 0..self.inputs.len() {
                let e = &self.inputs[i];
                if e.usage == 0 && e.kind == 0 && e.row.is_some() {
                    let mode = self.inputs.iter()
                        .find(|other| other.row == e.row && other.usage != 0)
                        .or_else(|| self.inputs.iter().find(|other| other.row == e.row))
                        .map(|other| other.interp);
                    if let Some(mode) = mode {
                        self.inputs[i].interp = mode;
                    }
                }
            }
        }
        let passes = super::shader_opt() & super::bitcode::opt::MODULE;
        if passes != 0 {
            self.m.optimise(passes);
            if (self.threads.is_some() || self.pixel)
                && self.mesh.is_none()
                && self.geometry.is_none()
                && passes & super::bitcode::opt::GUARDS != 0
            {
                self.m.guard_material_work();
            }
            if super::bitcode::verify::verify_enabled() {
                self.m.verify_or_panic("post-opt");
            }
            let used = self.m.usage();
            for (flag, used) in [
                (flags::ROVS, used.rovs),
                (flags::WAVE_OPS, used.wave_ops),
                (flags::INT64, used.int64),
                (flags::NATIVE_LOW_PRECISION | flags::LOW_PRECISION_PRESENT, used.native_low_precision),
                (flags::TYPED_UAV_LOADS, used.typed_uav_loads),
                (flags::RESOURCE_HEAP, used.heap_views),
                (flags::SAMPLER_HEAP, used.heap_samplers),
                (flags::ATOMIC_TYPED64 | flags::ATOMIC_HEAP64, used.atomic64),
            ] {
                if !used {
                    self.flags &= !flag;
                }
            }
            if used.wave_ops {
                self.flags |= flags::WAVE_OPS;
            }
            if self.can_recover_early_depth(&used) && early_depth_recover() {
                self.flags |= flags::EARLY_DEPTH;
            }
        }
        // After the passes, which share, join and place constant reads by the rows the code names.
        if let Some(index) = self.row_zero
            && self.m.reads_promoted_rows()
        {
            self.hide_promoted_rows(index);
        }
        // Values that were to come through memory ([`SLOT_RING`]), none of them read once the dead code
        // is gone: nothing to make the program so for (`Lower::run` refuses it).
        if self.pixel
            && let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == SLOT_RING)
            && !self.m.still_made(h)
        {
            return Vec::new();
        }
        // The stage's lists of words read at a root address where the program names the entry
        // (`LARP_HEAP_AT_ROOT=words`), last: the passes before this know the reads of one buffer by its
        // one handle.
        if self.words_at_root && super::bitcode::heap_root::words_wanted(&self.m) {
            let root = self.root_srv_handle(SLOT_WORDS);
            // (its two instructions, made last: every read of the entry block comes behind them)
            self.m.last_to_front(self.entry, 2);
            super::bitcode::heap_root::words_at_root(&mut self.m, root);
        }
        self.m.rename_calls(&RING_CALLS);
        // `LARP_MESH_LS32`: behind every pass over the code, before what is declared about it (the
        // thread count among it).
        self.try_fold_mesh_wave32();
        self.m.strip_mesh_counts_hint();
        let mut resources = None;
        let mut bindings = Vec::new();
        let i32c = |s: &mut Self, v: u32| {
            let c = s.m.i32(v);
            s.m.md_value(c)
        };
        if self.user_data > 0
            || self.samplers > 0
            || !self.root_cbvs.is_empty()
            || !self.root_srvs.is_empty()
            || !self.table_srvs.is_empty()
            || !self.table_samplers.is_empty()
            || !self.table_uavs.is_empty()
            || !self.root_uavs.is_empty()
        {
            let empty = self.m.md_str("");
            let mut cbvs = None;
            let mut cbv_list = Vec::new();
            if self.user_data > 0 {
                let arr = self.m.array(self.user_data.next_multiple_of(4), self.t.i32);
                let ty = self.m.named_struct("UserData", vec![arr]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let ops = vec![
                    Some(i32c(&mut self, 0)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, USER_DATA_SPACE)),
                    Some(i32c(&mut self, 0)),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, ud_size)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: USER_DATA_SPACE,
                    register: 0,
                    dxil_kind: 13,
                });
            }
            let blob = self.m.array(16384, self.t.i32);
            let ty = self.m.named_struct("RootCbv", vec![blob]);
            let p = self.m.ptr(ty);
            let u = self.m.undef(p);
            for (slot, _) in self.root_cbvs.clone() {
                let ops = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, ROOT_CBV_SPACE)),
                    Some(i32c(&mut self, u32::from(slot))),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, 65536)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: ROOT_CBV_SPACE,
                    register: u32::from(slot),
                    dxil_kind: 13,
                });
            }
            if !cbv_list.is_empty() {
                cbvs = Some(self.m.md_node(cbv_list));
            }
            let mut srvs = None;
            if !self.root_srvs.is_empty() || !self.table_srvs.is_empty() {
                let raw_ty = self
                    .m
                    .named_struct("struct.ByteAddressBuffer", vec![self.t.i32]);
                let raw_p = self.m.ptr(raw_ty);
                let raw_u = self.m.undef(raw_p);
                let mut list = Vec::new();
                for (slot, _) in self.root_srvs.clone() {
                    let id = list.len() as u32;
                    let rtas = super::sites::is_rtas_slot(slot);
                    let (u, shape, extra) = if rtas {
                        let ty = self.m.named_struct("struct.RaytracingAccelerationStructure", vec![self.t.i32]);
                        let p = self.m.ptr(ty);
                        let extra = vec![Some(i32c(&mut self, 0)), Some(i32c(&mut self, 4))];
                        (self.m.undef(p), 16, Some(self.m.md_node(extra)))
                    } else {
                        (raw_u, 11, None)
                    };
                    let ops = vec![
                        Some(i32c(&mut self, id)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, shape)),
                        Some(i32c(&mut self, 0)),
                        extra,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 4,
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: shape,
                    });
                }
                for (slot, shape, comp_type, _) in self.table_srvs.clone() {
                    let id = list.len() as u32;
                    let (u, extra, psv_kind) = if shape == 11 {
                        (raw_u, None, 4u32)
                    } else {
                        let elem = if comp_type == 5 { self.t.i32 } else { self.t.f32 };
                        let vec4 = self.m.vector(4, elem);
                        let cname = match (shape, comp_type) {
                            (1, 5) => "class.Texture1D<vector<uint, 4> >",
                            (1, _) => "class.Texture1D<vector<float, 4> >",
                            (2, 5) => "class.Texture2D<vector<uint, 4> >",
                            (2, _) => "class.Texture2D<vector<float, 4> >",
                            (4, 5) => "class.Texture3D<vector<uint, 4> >",
                            (4, _) => "class.Texture3D<vector<float, 4> >",
                            (5, 5) => "class.TextureCube<vector<uint, 4> >",
                            (5, _) => "class.TextureCube<vector<float, 4> >",
                            (6, 5) => "class.Texture1DArray<vector<uint, 4> >",
                            (6, _) => "class.Texture1DArray<vector<float, 4> >",
                            (7, 5) => "class.Texture2DArray<vector<uint, 4> >",
                            (7, _) => "class.Texture2DArray<vector<float, 4> >",
                            (10, 5) => "class.Buffer<vector<uint, 4> >",
                            _ => "class.Buffer<vector<float, 4> >",
                        };
                        let ty = self.m.named_struct(cname, vec![vec4]);
                        let p = self.m.ptr(ty);
                        let extra = vec![
                            Some(i32c(&mut self, 0)),
                            Some(i32c(&mut self, u32::from(comp_type))),
                        ];
                        (self.m.undef(p), Some(self.m.md_node(extra)), 3u32)
                    };
                    let ops = vec![
                        Some(i32c(&mut self, id)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, PROMOTED_TABLE_SRV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, u32::from(shape))),
                        Some(i32c(&mut self, 0)),
                        extra,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: psv_kind,
                        space: PROMOTED_TABLE_SRV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: u32::from(shape),
                    });
                }
                srvs = Some(self.m.md_node(list));
            }
            let mut uavs = None;
            if !self.root_uavs.is_empty() || !self.table_uavs.is_empty() || self.nvapi_handles.is_some() {
                let no = self.m.bool(false);
                let no = self.m.md_value(no);
                let mut list = Vec::new();
                for (reg, shape, comp_type, _) in self.table_uavs.clone() {
                    let id = list.len() as u32;
                    let (u, extra, psv_kind) = if shape == 11 {
                        let ty = self
                            .m
                            .named_struct("struct.RWByteAddressBuffer", vec![self.t.i32]);
                        let p = self.m.ptr(ty);
                        (self.m.undef(p), None, 7u32)
                    } else {
                        let elem = if comp_type == 5 { self.t.i32 } else { self.t.f32 };
                        let vec4 = self.m.vector(4, elem);
                        let cname = match (shape, comp_type) {
                            (1, 5) => "class.RWTexture1D<vector<uint, 4> >",
                            (1, _) => "class.RWTexture1D<vector<float, 4> >",
                            (4, 5) => "class.RWTexture3D<vector<uint, 4> >",
                            (4, _) => "class.RWTexture3D<vector<float, 4> >",
                            (6, 5) => "class.RWTexture1DArray<vector<uint, 4> >",
                            (6, _) => "class.RWTexture1DArray<vector<float, 4> >",
                            (7, 5) => "class.RWTexture2DArray<vector<uint, 4> >",
                            (7, _) => "class.RWTexture2DArray<vector<float, 4> >",
                            (10, 5) => "class.RWBuffer<vector<uint, 4> >",
                            (10, _) => "class.RWBuffer<vector<float, 4> >",
                            (_, 5) => "class.RWTexture2D<vector<uint, 4> >",
                            _ => "class.RWTexture2D<vector<float, 4> >",
                        };
                        let ty = self.m.named_struct(cname, vec![vec4]);
                        let p = self.m.ptr(ty);
                        let extra = vec![
                            Some(i32c(&mut self, 0)),
                            Some(i32c(&mut self, u32::from(comp_type))),
                        ];
                        (self.m.undef(p), Some(self.m.md_node(extra)), 6u32)
                    };
                    let ops = vec![
                        Some(i32c(&mut self, id)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, PROMOTED_TABLE_SRV_SPACE)),
                        Some(i32c(&mut self, u32::from(reg))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, u32::from(shape))),
                        Some(no),
                        Some(no),
                        Some(no),
                        extra,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: psv_kind,
                        space: PROMOTED_TABLE_SRV_SPACE,
                        register: u32::from(reg),
                        dxil_kind: u32::from(shape),
                    });
                }
                let ty = self
                    .m
                    .named_struct("struct.RWByteAddressBuffer", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let first = list.len();
                for (n, (slot, _)) in self.root_uavs.clone().into_iter().enumerate() {
                    let n = first + n;
                    let ops = vec![
                        Some(i32c(&mut self, n as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, 11)),
                        Some(no),
                        Some(no),
                        Some(no),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 7,
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: 11,
                    });
                }
                if self.nvapi_handles.is_some() {
                    let data = self.m.array(64, self.t.i32);
                    let element = self.m.named_struct("NvMagic", vec![data]);
                    let buffer = self
                        .m
                        .named_struct("class.RWStructuredBuffer<NvMagic>", vec![element]);
                    let ptr = self.m.ptr(buffer);
                    let undef = self.m.undef(ptr);
                    let counter = self.m.bool(true);
                    let extra = vec![Some(i32c(&mut self, 1)), Some(i32c(&mut self, 256))];
                    let extra = self.m.md_node(extra);
                    let ops = vec![
                        Some(i32c(&mut self, list.len() as u32)),
                        Some(self.m.md_value(undef)),
                        Some(empty),
                        Some(i32c(&mut self, super::sites::NVAPI_SPACE)),
                        Some(i32c(&mut self, super::sites::NVAPI_REGISTER)),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, 12)),
                        Some(no),
                        Some(self.m.md_value(counter)),
                        Some(no),
                        Some(extra),
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 9,
                        space: super::sites::NVAPI_SPACE,
                        register: super::sites::NVAPI_REGISTER,
                        dxil_kind: 12,
                    });
                }
                uavs = Some(self.m.md_node(list));
            }
            let mut samplers = None;
            if self.samplers > 0 || !self.table_samplers.is_empty() {
                let ty = self.m.named_struct("struct.SamplerState", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let mut list = Vec::new();
                for n in 0..self.samplers {
                    let reg = self.sampler_regs.get(n as usize).copied().unwrap_or(n);
                    let kind = (self.cmp_samplers >> n & 1) as u32;
                    let ops = vec![
                        Some(i32c(&mut self, n)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, SAMPLER_SPACE)),
                        Some(i32c(&mut self, reg)),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, kind)),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 1,
                        space: SAMPLER_SPACE,
                        register: reg,
                        dxil_kind: 14,
                    });
                }
                let mut declared: Vec<u8> = Vec::new();
                for (reg, cmp, _) in self.table_samplers.clone() {
                    if declared.contains(&reg) {
                        continue;
                    }
                    declared.push(reg);
                    let id = list.len() as u32;
                    let ops = vec![
                        Some(i32c(&mut self, id)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, PROMOTED_TABLE_SRV_SPACE)),
                        Some(i32c(&mut self, u32::from(reg))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, u32::from(cmp))),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 1,
                        space: PROMOTED_TABLE_SRV_SPACE,
                        register: u32::from(reg),
                        dxil_kind: 14,
                    });
                }
                samplers = Some(self.m.md_node(list));
            }
            resources = Some(self.m.md_node(vec![srvs, uavs, cbvs, samplers]));
            bindings.sort_by_key(|b| match b.kind {
                2 => 0,
                1 => 1,
                6 | 7 => 3,
                _ => 2,
            });
        }
        if let Some(r) = resources {
            self.m.named_md("dx.resources", vec![r]);
        }

        let graphics = self.threads.is_none() || self.mesh.is_some();
        let mut view_id_deps: Option<Vec<u128>> = None;
        if graphics {
            let scalars = |els: &[SigElement]| {
                els.iter()
                    .filter_map(|e| e.row.map(|r| r * 4 + u32::from(e.col + e.cols)))
                    .max()
                    .unwrap_or(0)
            };
            let (ni, no) = (scalars(&self.inputs), scalars(&self.outputs));
            if self.mesh.is_none() && self.geometry.is_none() {
                view_id_deps = self.m.view_id_deps(&self.inputs, &self.outputs, ni, no);
            }
            let mut view = vec![ni, no];
            if self.mesh.is_some() {
                view.push(scalars(&self.prims));
            }
            for i in 0..ni {
                for k in 0..no.div_ceil(32) {
                    let word = match view_id_deps.as_deref() {
                        Some(deps) => {
                            ((deps[i as usize] >> (32 * k)) & u128::from(u32::MAX)) as u32
                        }
                        None => {
                            let bits = (no - 32 * k).min(32);
                            if bits == 32 {
                                u32::MAX
                            } else {
                                (1 << bits) - 1
                            }
                        }
                    };
                    view.push(word);
                }
            }
            if self.geometry.is_some() {
                view.extend([0, 0, 0]);
            }
            let arr = self.m.array(view.len() as u32, self.t.i32);
            let elems: Vec<V> = view.iter().map(|&v| self.m.i32(v)).collect();
            let arr = self.m.aggregate(arr, &elems);
            let arr = self.m.md_value(arr);
            let view_node = self.m.md_node(vec![Some(arr)]);
            self.m.named_md("dx.viewIdState", vec![view_node]);
        }

        let sigs = if graphics {
            let ins = self.signature_md(self.inputs.clone());
            let outs = self.signature_md(self.outputs.clone());
            let prims = self.signature_md(self.prims.clone());
            Some(self.m.md_node(vec![ins, outs, prims]))
        } else {
            None
        };
        // A pixel shader with an SV_StencilRef output (as DXC collects it).
        if self.pixel && self.outputs.iter().any(|o| o.kind == 20) {
            self.flags |= flags::STENCIL_REF;
        }
        // Entry properties: shader flags (tag 0), geometry state (1),
        // thread-group size (4), wave size (11).
        let mut props = Vec::new();
        if self.flags != 0 {
            props.push(i32c(&mut self, 0));
            let i64t = self.m.int(64);
            let f = self.m.int_const(i64t, self.flags as i64);
            props.push(self.m.md_value(f));
        }
        if let Some(g) = self.geometry {
            // Input primitive (3: triangles), maximum vertices, stream
            // mask, output topology (5: triangle strips), instances.
            props.push(i32c(&mut self, 1));
            let state = [3, g.max_vertices, 1, 5, 1].map(|n| Some(i32c(&mut self, n)));
            props.push(self.m.md_node(state.to_vec()));
        }
        if let Some(threads) = self.host_threads() {
            let t = threads.map(|n| Some(i32c(&mut self, n)));
            let t = self.m.md_node(t.to_vec());
            match self.mesh {
                // Mesh state (tag 9): threads, maximum vertices and
                // primitives, topology, payload bytes.
                Some(mesh) => {
                    props.push(i32c(&mut self, 9));
                    let state = [
                        mesh.max_vertices,
                        mesh.max_primitives,
                        mesh.topology.into(),
                        0,
                    ]
                    .map(|n| Some(i32c(&mut self, n)));
                    let mut node = vec![Some(t)];
                    node.extend(state);
                    props.push(self.m.md_node(node));
                }
                None => {
                    props.push(i32c(&mut self, 4));
                    props.push(t);
                }
            }
        }
        if let Some(n) = self.wave_size {
            props.push(i32c(&mut self, 11));
            let n = Some(i32c(&mut self, n));
            props.push(self.m.md_node(vec![n]));
        }
        let props =
            (!props.is_empty()).then(|| self.m.md_node(props.into_iter().map(Some).collect()));
        let main = self.m.md_value(self.main);
        let name = self.m.md_str("main");
        let entry = self
            .m
            .md_node(vec![Some(main), Some(name), sigs, resources, props]);

        let ident = self.m.md_str("larp");
        let ident = self.m.md_node(vec![Some(ident)]);
        self.m.named_md("llvm.ident", vec![ident]);
        let one = i32c(&mut self, 1);
        let six = i32c(&mut self, 6);
        let version = self.m.md_node(vec![Some(one), Some(six)]);
        self.m.named_md("dx.version", vec![version]);
        self.m.named_md("dx.valver", vec![version]);
        // Program kinds: 0 pixel, 1 vertex, 2 geometry, 5 compute, 13 mesh.
        let (name, kind) = match (self.threads, self.pixel) {
            _ if self.mesh.is_some() => ("ms", 13u32),
            _ if self.geometry.is_some() => ("gs", 2),
            (Some(_), _) => ("cs", 5u32),
            (None, true) => ("ps", 0),
            (None, false) => ("vs", 1),
        };
        let name = self.m.md_str(name);
        let sm = self.m.md_node(vec![Some(name), Some(six), Some(six)]);
        self.m.named_md("dx.shaderModel", vec![sm]);
        self.m.named_md("dx.entryPoints", vec![entry]);

        // dxil-spirv's structurizer (vkd3d-proton v3.1-83 and later) takes
        // the module as the lowering made it, once every loop has one latch.
        self.m.single_latches();
        self.m.shape_loops();
        let bitcode = self.m.write();
        let mut dxil = Vec::with_capacity(24 + bitcode.len());
        dxil.extend((kind << 16 | 0x66).to_le_bytes());
        dxil.extend((((24 + bitcode.len()) / 4) as u32).to_le_bytes());
        dxil.extend(b"DXIL");
        dxil.extend(0x106u32.to_le_bytes());
        dxil.extend(16u32.to_le_bytes());
        dxil.extend((bitcode.len() as u32).to_le_bytes());
        dxil.extend(&bitcode);

        let mut features = 0u64;
        if self.flags & flags::UAVS_64 != 0 {
            features |= 0x8;
        }
        if self.flags & flags::DOUBLES != 0 {
            features |= 0x1;
        }
        if self.flags & flags::UAVS_AT_EVERY_STAGE != 0 {
            features |= 0x4;
        }
        if self.flags & flags::STENCIL_REF != 0 {
            features |= 0x200;
        }
        if self.flags & flags::TYPED_UAV_LOADS != 0 {
            features |= 0x800;
        }
        if self.flags & flags::ROVS != 0 {
            features |= 0x1000;
        }
        if self.flags & flags::WAVE_OPS != 0 {
            features |= 0x4000;
        }
        if self.flags & flags::INT64 != 0 {
            features |= 0x8000;
        }
        if self.flags & flags::NATIVE_LOW_PRECISION != 0 {
            features |= 0x4_0000;
        }
        if self.flags & flags::BARYCENTRICS != 0 {
            features |= 0x2_0000;
        }
        if self.flags & flags::RESOURCE_HEAP != 0 {
            features |= 0x200_0000;
        }
        if self.flags & flags::SAMPLER_HEAP != 0 {
            features |= 0x400_0000;
        }
        if self.flags & flags::ATOMIC_TYPED64 != 0 {
            features |= 0x40_0000;
        }
        if self.flags & flags::ATOMIC_HEAP64 != 0 {
            features |= 0x1000_0000;
        }
        if self.flags & flags::RAYTRACING_TIER_1_1 != 0 {
            features |= 0x10_0000;
        }
        let sfi0 = features.to_le_bytes();
        let isg1 = program_signature(&self.inputs, true);
        let osg1 = program_signature(&self.outputs, false);
        let flag = if self.pixel {
            self.outputs.iter().any(|o| (17..=19).contains(&o.kind))
        } else {
            self.outputs.iter().any(|o| o.kind == 3)
        };
        let psv0 = container::psv(&Psv {
            stage: kind as u8,
            flag: flag && self.threads.is_none(),
            inputs: &self.inputs,
            outputs: &self.outputs,
            prims: &self.prims,
            mesh: self.mesh.map(|m| (m, self.lds_dwords * 4)),
            geometry: self.geometry.map(|g| g.max_vertices),
            bindings: &bindings,
            threads: self.host_threads().unwrap_or_default(),
            wave_size: self.wave_size,
            deps: view_id_deps.as_deref(),
        });
        let hash = [0u8; 20];
        let psg1 = program_signature(&self.prims, false);
        let mut parts: Vec<(&[u8; 4], &[u8])> =
            vec![(b"SFI0", &sfi0), (b"ISG1", &isg1), (b"OSG1", &osg1)];
        if self.mesh.is_some() {
            parts.push((b"PSG1", &psg1));
        }
        parts.extend([(b"PSV0", &psv0[..]), (b"HASH", &hash), (b"DXIL", &dxil)]);
        container::build(&parts)
    }

    /// Adds user-data dword `index`, the host's zero, to the row of every read of a promoted
    /// constant buffer ([`USER_ZERO`]).
    pub fn hide_promoted_rows(&mut self, index: u32) {
        let block = self.entry;
        let before = self.m.body_len(block);
        let h = self.user_data_handle();
        let row = self.m.i32(index / 4);
        let r = self.op(block, "cbufferLoadLegacy.i32", Attr::ReadOnly, self.t.cbuf_ret, 59, &[h, row]);
        let zero = self.m.extract(block, r, index % 4);
        self.m.hide_promoted_rows(block, before, zero);
    }

    /// The user-data buffer's annotation carries its size, known only now.
    fn can_recover_early_depth(&self, used: &super::bitcode::opt::Usage) -> bool {
        self.pixel
            && !self.quad_mask
            && !used.discard
            && !used.uav_writes
            && !used.rovs
            && !self.outputs.iter().any(|o| matches!(o.kind, 14 | 17 | 18 | 19 | 20))
    }

    fn fix_user_data_size(&mut self, size: u32) {
        let old = [self.m.i32(13), self.m.i32(u32::MAX)];
        let old = self.m.aggregate(self.t.props, &old);
        let new = [self.m.i32(13), self.m.i32(size)];
        let new = self.m.aggregate(self.t.props, &new);
        self.m.replace_const(old, new);
    }

    fn signature_md(&mut self, elements: Vec<SigElement>) -> Option<Md> {
        if elements.is_empty() {
            return None;
        }
        let mut list = Vec::new();
        for (id, e) in elements.iter().enumerate() {
            let c32 = |s: &mut Self, v: u32| {
                let c = s.m.i32(v);
                Some(s.m.md_value(c))
            };
            let c8 = |s: &mut Self, v: u8| {
                let c = s.m.i8(v);
                Some(s.m.md_value(c))
            };
            let idx = c32(self, e.index);
            let indices = Some(self.m.md_node(vec![idx]));
            let usage = if e.usage != 0 {
                let (tag, mask) = (c32(self, 3), c32(self, u32::from(e.usage)));
                Some(self.m.md_node(vec![tag, mask]))
            } else {
                None
            };
            let ops = vec![
                c32(self, id as u32),
                Some(self.m.md_str(&e.name)),
                c8(self, e.comp),
                c8(self, e.kind),
                indices,
                c8(self, e.interp),
                c32(self, 1),
                c8(self, e.cols),
                c32(self, e.row.unwrap_or(u32::MAX)),
                c8(self, if e.row.is_some() { e.col } else { u8::MAX }),
                usage,
            ];
            list.push(Some(self.m.md_node(ops)));
        }
        Some(self.m.md_node(list))
    }
}

fn early_depth_recover() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::lower::env_switch_on("LARP_EARLY_DEPTH_RECOVER"))
}

fn program_signature(elements: &[SigElement], input: bool) -> Vec<u8> {
    let mut signature = container::signature(elements, input);
    const HEADER_SIZE: usize = 8;
    const ROW_SIZE: usize = 32;
    let rows = &mut signature[HEADER_SIZE..HEADER_SIZE + elements.len() * ROW_SIZE];
    let (rows, []) = rows.as_chunks_mut::<ROW_SIZE>() else {
        unreachable!()
    };
    // The validator orders elements packed in the same register by their
    // semantic-name offsets. The names themselves stay in metadata order.
    rows.sort_by_key(|row| {
        let field = |start| u32::from_le_bytes(row[start..start + 4].try_into().unwrap());
        (field(20), field(4))
    });
    signature
}

#[cfg(test)]
#[test]
fn packed_signature_rows_follow_semantic_name_offsets() {
    let element = |name: &str, row, col| SigElement {
        name: name.into(),
        index: 0,
        kind: 0,
        comp: 9,
        interp: 2,
        row: Some(row),
        col,
        cols: 1,
        usage: 1,
        half: false,
    };
    let elements = [
        element("COLUMN_Y", 1, 1),
        element("LATER_REGISTER", 2, 0),
        element("COLUMN_X", 1, 0),
    ];
    for input in [true, false] {
        let sig = program_signature(&elements, input);
        let name_start = 8 + 32 * elements.len();
        let mask = |row: usize| sig[8 + 32 * row + 24];
        let name_offset = |row: usize| {
            let at = 8 + 32 * row + 4;
            u32::from_le_bytes(sig[at..at + 4].try_into().unwrap()) as usize
        };
        assert_eq!([mask(0), mask(1), mask(2)], [2, 1, 1]);
        assert_eq!(name_offset(0), name_start);
        assert_eq!(name_offset(1), name_start + 9 + 15);
        assert_eq!(name_offset(2), name_start + 9);
        assert_eq!(&sig[name_start..], b"COLUMN_Y\0LATER_REGISTER\0COLUMN_X\0");
    }
}

thread_local! {
    /// Canonical static sampler registers applied to any [`Shader`] constructed
    /// inside [`with_sampler_regs`].
    static SAMPLER_REGS: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Runs `f` with `regs` as the canonical static sampler register map (`s<regs[n]>`)
/// for any [`Shader`] constructed during `f`. The map before is back when `f`
/// returns or unwinds.
pub(crate) fn with_sampler_regs<T>(regs: &[u32], f: impl FnOnce() -> T) -> T {
    struct Reset(Vec<u32>);
    impl Drop for Reset {
        fn drop(&mut self) {
            SAMPLER_REGS.with(|r| *r.borrow_mut() = std::mem::take(&mut self.0));
        }
    }
    let prev = SAMPLER_REGS.with(|r| std::mem::replace(&mut *r.borrow_mut(), regs.to_vec()));
    let _reset = Reset(prev);
    f()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emit::bitcode::{Bin, Term};

    fn slow_op(
        s: &mut Shader,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        let mut params = vec![s.t.i32];
        params.extend(args.iter().map(|&a| s.m.type_of(a)));
        let fty = s.m.func_ty(ret, params);
        s.m.ptr(fty);
        let f = s.m.function(&format!("dx.op.{name}"), fty, Some(attr), false);
        let mut all = vec![s.m.i32(opcode)];
        all.extend(args);
        s.m.call(block, f, all)
    }

    fn build_shader(use_fast: bool) -> Vec<u8> {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let h_srv = s.root_srv_handle(0);
        let h_uav = s.root_uav_handle(1);
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let undef = s.m.undef(s.t.i32);
        let four = s.m.i32(4);
        let mask = s.m.i8(15);
        let i32t = s.t.i32;
        let res_ret = s.t.res_ret;
        let voidt = s.t.void;
        let mut acc = zero;
        for step in 0..16u32 {
            let off = s.m.i32(step * 4);
            let loaded = if use_fast {
                s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, res_ret, 139, &[h_srv, off, undef, mask, four])
            } else {
                let last = s.m.i32(0x7fff_ffc0);
                let clamped = slow_op(&mut s, b, "binary.i32", Attr::ReadNone, i32t, 40, &[off, last]);
                slow_op(&mut s, b, "rawBufferLoad.i32", Attr::ReadOnly, res_ret, 139, &[h_srv, clamped, undef, mask, four])
            };
            let v0 = s.m.extract(b, loaded, 0);
            let sum = if use_fast {
                s.op(b, "binary.i32", Attr::ReadNone, i32t, 40, &[v0, acc])
            } else {
                slow_op(&mut s, b, "binary.i32", Attr::ReadNone, i32t, 40, &[v0, acc])
            };
            acc = s.m.bin(b, Bin::Add, sum, one);
        }
        let store_off = s.m.i32(64);
        if use_fast {
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[h_uav, store_off, undef, acc, acc, acc, acc, mask, four]);
        } else {
            let last = s.m.i32(0x7fff_ffc0);
            let clamped = slow_op(&mut s, b, "binary.i32", Attr::ReadNone, i32t, 40, &[store_off, last]);
            slow_op(&mut s, b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[h_uav, clamped, undef, acc, acc, acc, acc, mask, four]);
        }
        s.m.terminate(b, Term::Ret);
        s.finish()
    }

    #[test]
    fn shader_op_fast_path_matches_slow_path_bit_exact() {
        assert_eq!(build_shader(true), build_shader(false));
    }

    #[test]
    fn canonical_sampler_regs_remap_psv0_bindings() {
        let dxil = with_sampler_regs(&[4, 0], || {
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            s.samplers = 2;
            s.cmp_samplers = 1; // sampler 0 is comparison, sampler 1 is normal
            let b = s.entry;
            let _s0 = s.sampler_handle(b, 0);
            let _s1 = s.sampler_handle(b, 1);
            s.m.terminate(b, Term::Ret);
            s.finish()
        });
        let c = crate::dxbc::Container::parse(&dxil).expect("valid container");
        let psv = c.part(crate::dxbc::FourCC::PSV0).expect("PSV0 part").data;
        let word = |at: usize| u32::from_le_bytes(psv[at..at + 4].try_into().unwrap());
        let info = word(0) as usize;
        let count = word(4 + info) as usize;
        let stride = word(8 + info) as usize;
        let mut sampler_regs = Vec::new();
        for i in 0..count {
            let at = 12 + info + i * stride;
            let kind = word(at);
            let space = word(at + 4);
            let lower = word(at + 8);
            let upper = word(at + 12);
            if kind == 1 {
                assert_eq!(space, SAMPLER_SPACE);
                assert_eq!(lower, upper);
                sampler_regs.push(lower);
            }
        }
        assert_eq!(sampler_regs, vec![4, 0]);
    }

    #[test]
    fn early_depth_recover_rejects_discard_uav_rov_depth_export_and_quad_mask() {
        let check = |pixel: bool, quad_mask: bool, configure: fn(&mut Shader, usize), extra_kind: Option<u8>| -> bool {
            let mut s = Shader::new(pixel);
            s.quad_mask = quad_mask;
            let b = s.entry;
            if pixel {
                s.outputs.push(SigElement {
                    name: "SV_Target".into(),
                    index: 0,
                    kind: 0,
                    cols: 4,
                    row: Some(0),
                    col: 0,
                    interp: 0,
                    comp: 3,
                    usage: 0b1111,
                    half: false,
                });
                if let Some(kind) = extra_kind {
                    s.outputs.push(SigElement {
                        name: "SV_Depth".into(),
                        index: 0,
                        kind,
                        cols: 1,
                        row: Some(1),
                        col: 0,
                        interp: 0,
                        comp: 3,
                        usage: 0b0001,
                        half: false,
                    });
                }
            } else {
                s.threads = Some([64, 1, 1]);
            }
            configure(&mut s, b);
            s.m.terminate(b, Term::Ret);
            let used = s.m.usage();
            let recovered = s.can_recover_early_depth(&used);
            let dxbc = s.finish();
            assert_eq!(&dxbc[..4], b"DXBC");
            recovered
        };

        // Clean pixel shader recovers EARLY_DEPTH.
        assert!(check(true, false, |_, _| {}, None));
        // Non-pixel stage never recovers EARLY_DEPTH.
        assert!(!check(false, false, |_, _| {}, None));
        // Quad-masked pixel shader rejects EARLY_DEPTH.
        assert!(!check(true, true, |_, _| {}, None));
        // Discard rejects EARLY_DEPTH.
        assert!(!check(
            true,
            false,
            |s, b| {
                let cond = s.m.bool(true);
                let voidt = s.t.void;
                s.op(b, "discard", Attr::NoUnwind, voidt, 82, &[cond]);
            },
            None,
        ));
        // UAV store rejects EARLY_DEPTH.
        assert!(!check(
            true,
            false,
            |s, b| {
                let h = s.root_uav_handle(0);
                let zero = s.m.i32(0);
                let undef = s.m.undef(s.t.i32);
                let mask = s.m.i8(1);
                let four = s.m.i32(4);
                let voidt = s.t.void;
                s.op(b, "rawBufferStore.i32", Attr::NoUnwind, voidt, 140, &[h, zero, undef, zero, zero, zero, zero, mask, four]);
            },
            None,
        ));
        // ROVs reject EARLY_DEPTH.
        let rov_s = Shader::new(true);
        let mut rov_used = rov_s.m.usage();
        rov_used.rovs = true;
        assert!(!rov_s.can_recover_early_depth(&rov_used));
        // Depth / depth-GE / depth-LE / coverage / stencil-ref exports reject EARLY_DEPTH.
        for kind in [14u8, 17, 18, 19, 20] {
            assert!(!check(true, false, |_, _| {}, Some(kind)), "kind {kind} must reject EARLY_DEPTH");
        }
    }
}

#[cfg(test)]
mod mesh_ls32_tests {
    use super::*;
    use super::super::bitcode::Term;

    #[test]
    fn mesh_ls32_adaptive_folding_and_safety_guards() {
        use super::super::{MeshLs32, TEST_MESH_LS32, lower::TEST_HOST_WAVE32};
        TEST_HOST_WAVE32.set(Some(true));

        struct ResetMode(Option<MeshLs32>);
        impl Drop for ResetMode {
            fn drop(&mut self) {
                TEST_MESH_LS32.set(self.0);
            }
        }
        let _guard = ResetMode(TEST_MESH_LS32.get());

        let make_mesh = |out_rows: u32, with_lds: bool, with_barrier: bool, with_quad: bool, with_uav_store: bool| {
            let mut s = Shader::new(false);
            s.threads = Some([128, 1, 1]);
            s.mesh = Some(Mesh {
                max_vertices: 128,
                max_primitives: 128,
                topology: 2,
            });
            for row in 0..out_rows {
                s.outputs.push(SigElement {
                    name: if row == 0 { "SV_Position".into() } else { "TEXCOORD".into() },
                    index: if row == 0 { 0 } else { row - 1 },
                    kind: if row == 0 { 3 } else { 0 },
                    comp: 9,
                    interp: 0,
                    row: Some(row),
                    col: 0,
                    cols: 4,
                    usage: 0xF,
                    half: false,
                });
            }
            if with_lds {
                s.lds_dwords = 16;
                let _ = s.lds();
            }
            let b = s.entry;
            let void = s.t.void;
            let i32t = s.t.i32;
            let c128 = s.m.i32(128);
            s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[c128, c128]);
            let tid = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
            if with_barrier {
                let m9 = s.m.i32(9);
                s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[m9]);
            }
            if with_quad {
                let lane0 = s.m.i32(0);
                let _ = s.op(b, "quadReadLaneAt.i32", Attr::NoUnwind, i32t, 122, &[tid, lane0]);
            }
            if with_uav_store {
                let uav = s.root_uav_handle(0);
                let zero = s.m.i32(0);
                let undef = s.m.undef(i32t);
                let mask = s.m.i8(1);
                let align = s.m.i32(4);
                s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, tid, undef, undef, undef, mask, align]);
            }
            let z = s.m.i32(0);
            s.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[tid, z, z, z]);
            s.m.terminate(b, Term::Ret);
            s
        };

        // 1. Compact mesh (1 output row = 2048 B <= 8192 B): folds under Auto, keeps [128,1,1] under Off.
        TEST_MESH_LS32.set(Some(MeshLs32::Off));
        let mut s_off = make_mesh(1, false, false, false, false);
        assert!(!s_off.try_fold_mesh_wave32());
        assert_eq!(s_off.threads, Some([128, 1, 1]));

        TEST_MESH_LS32.set(Some(MeshLs32::Auto));
        let mut s_auto = make_mesh(1, false, false, false, false);
        assert!(s_auto.try_fold_mesh_wave32(), "compact safe mesh must fold under Auto");
        assert_eq!(s_auto.threads, Some([32, 1, 1]));
        let (counts_b0, counts_all, flat_calls, reached) = s_auto.m.mesh_fold_summary();
        assert_eq!((counts_b0, counts_all), (1, 1), "setMeshOutputCounts must execute once in block 0");
        assert_eq!(flat_calls, 1, "flattenedThreadIdInGroup must execute once in block 0");
        assert!(reached >= 4, "folded loop must contain outer_entry, loop_header, body, latch, exit");
        let dxil = s_auto.finish();
        assert!(!dxil.is_empty());

        // 2. Heavy foliage/G-Buffer mesh (9 output rows = 18432 B > 8192 B):
        //    Auto keeps [128,1,1] to protect SM warp occupancy; All folds to [32,1,1].
        TEST_MESH_LS32.set(Some(MeshLs32::Auto));
        let mut s_heavy_auto = make_mesh(9, false, false, false, false);
        assert!(!s_heavy_auto.try_fold_mesh_wave32(), "heavy mesh >8KiB must stay [128,1,1] under Auto");
        assert_eq!(s_heavy_auto.threads, Some([128, 1, 1]));

        TEST_MESH_LS32.set(Some(MeshLs32::All));
        let mut s_heavy_all = make_mesh(9, false, false, false, false);
        assert!(s_heavy_all.try_fold_mesh_wave32(), "heavy safe mesh folds under All");
        assert_eq!(s_heavy_all.threads, Some([32, 1, 1]));

        // 2b. OVAT 2B-2 + OVAT 6 (Exp 6G-v2): Single-warp [32,1,1] dynamic SetMeshOutputCounts
        //     with zero-duplication preamble reuse (tid-independent rawBufferLoad executes once).
        {
            let mut s = make_mesh(1, false, false, false, false);
            let b = s.entry;
            let i32t = s.t.i32;
            let srv = s.root_srv_handle(0);
            let k0 = s.m.i32(0);
            let k4 = s.m.i32(4);
            let k127 = s.m.i32(127);
            let k1 = s.m.i32(1);
            let undef = s.m.undef(i32t);
            let mask = s.m.i8(1);
            let hdr = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[srv, k0, undef, mask, k4]);
            let raw_f = s.m.extract(b, hdr, 0);
            let raw = s.m.cast(b, super::super::bitcode::Cast::Bitcast, raw_f, i32t);
            let m = s.m.bin(b, super::super::bitcode::Bin::And, raw, k127);
            let v_dyn = s.m.bin(b, super::super::bitcode::Bin::Add, m, k1);
            let p_dyn = s.m.bin(b, super::super::bitcode::Bin::Add, m, k1);
            let fty = s.m.func_ty(s.t.void, vec![i32t, i32t]);
            s.m.ptr(fty);
            let hint_fn = s.m.function("__amer.meshCountsHint", fty, Some(Attr::NoUnwind), false);
            s.m.call(b, hint_fn, vec![v_dyn, p_dyn]);
            assert!(s.try_fold_mesh_wave32(), "mesh with __amer.meshCountsHint must fold to dynamic [32,1,1]");
            assert_eq!(s.threads, Some([32, 1, 1]));
            let (counts_b0, counts_all, flat_calls, _reached) = s.m.mesh_fold_summary();
            assert_eq!((counts_b0, counts_all), (1, 1), "dynamic setMeshOutputCounts once, in entry preamble");
            assert_eq!(flat_calls, 1, "flattenedThreadIdInGroup once, after preamble");
            assert_eq!(
                s.m.count_dx_op(139),
                1,
                "OVAT 6 (Exp 6G-v2): tid-independent preamble rawBufferLoad must execute once (reused)"
            );
            s.m.strip_mesh_counts_hint();
            s.m.verify().expect("OVAT 6 folded mesh IR must verify cleanly");
            assert!(!s.finish().is_empty());
        }

        // 3. Safety negatives (even under All): LDS, barrier, quad ops, UAV stores,
        //    stateful RayQuery intrinsics, and WaveSize(64) declarations must all be rejected.
        let mut bad_rayquery = make_mesh(1, false, false, false, false);
        {
            let b = bad_rayquery.entry;
            let i32t = bad_rayquery.t.i32;
            let zero = bad_rayquery.m.i32(0);
            // Insert allocateRayQuery (178, Effect::Writes) before Ret.
            let _ = bad_rayquery.op(b, "allocateRayQuery", Attr::NoUnwind, i32t, 178, &[zero]);
        }
        let mut bad_wave64 = make_mesh(1, false, false, false, false);
        bad_wave64.wave_size = Some(64);

        for (label, mut bad) in [
            ("lds", make_mesh(1, true, false, false, false)),
            ("barrier", make_mesh(1, false, true, false, false)),
            ("quad", make_mesh(1, false, false, true, false)),
            ("uav_store", make_mesh(1, false, false, false, true)),
            ("allocateRayQuery", bad_rayquery),
            ("wave_size_64", bad_wave64),
        ] {
            assert!(!bad.try_fold_mesh_wave32(), "{label} mesh must NEVER fold to LS=32");
            assert_eq!(bad.threads, Some([128, 1, 1]), "{label} must preserve threads=[128,1,1]");
        }
    }
}
