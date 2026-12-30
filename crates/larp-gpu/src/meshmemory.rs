//! What mesh programs hand to their pixel programs through the card's memory instead of through the
//! card's own room for mesh outputs (`LARP_MESH_MEMORY`, opt-in, NVIDIA only).
//!
//! An NVIDIA card keeps all a mesh group hands on, at the size its program declares, in a small memory
//! of the shader unit for as long as the group runs. The title's programs declare 128 vertices with 25
//! to 62 values each: 12 to 32 KB, one or two groups a unit at a time, each waiting for its reads of
//! memory while the unit stands. On an RTX 5070 a frame's 26,000 groups (3.3 million triangles) took
//! 5 to 6 ms so, at half the card's power.
//!
//! So a pipeline of a mesh and a pixel program can have a second form (`crate::pipeline::memory_pipeline`,
//! `larp_shader::emit::translate_through_memory`): the mesh program writes a record of each vertex into
//! the one buffer made here, and hands on the position and the record's address; the pixel program reads
//! its triangle's three records and weighs them. The rest of the pipeline, and what it draws, is the same.
//! The plain form is drawn with until the second one is made, and wherever there is none: a program
//! that is replaced, writes memory or hands on few values ([`worth`]).

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

/// The buffer the records go into, and its address.
struct Buffer {
    _buffer: ID3D12Resource,
    gpu: u64,
}

// SAFETY: a D3D12 resource is free-threaded, and nothing changes the pair once made.
unsafe impl Send for Buffer {}
// SAFETY: as above.
unsafe impl Sync for Buffer {}

/// The buffer's address, made at the first ask and kept for the process. `None` where it could not be:
/// nothing is then drawn with the second form. (A new buffer holds zeros: the count in its first dword
/// begins there.)
pub(crate) fn address() -> Option<u64> {
    static MADE: OnceLock<Option<Buffer>> = OnceLock::new();
    MADE.get_or_init(|| {
        let size = larp_shader::emit::RING_SIZE;
        let buffer = crate::host::host()?.uav_buffer(crate::hostmem::Pool::Bind, size)?;
        crate::host::name(&buffer, || "mesh values through memory".to_owned());
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        tracing::info!(mb = size >> 20, "mesh values through memory (LARP_MESH_MEMORY): the buffer is made");
        Some(Buffer { _buffer: buffer, gpu })
    })
    .as_ref()
    .map(|b| b.gpu)
}

/// Whether `LARP_MESH_MEMORY` asks for the second forms to be made, on a card that gains by them. (With
/// `LARP_UNIFIED_ROOTS` they take the root signature every mesh pipeline shares; without it one of their
/// own, as the plain forms do, with the promoted bindings kept.)
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("LARP_MESH_MEMORY").is_ok_and(|v| matches!(v.trim(), "1" | "on"));
        let on = asked && larp_shader::emit::host_nvidia();
        if asked {
            tracing::info!(on, least = least(), shared_roots = larp_shader::emit::unified_roots_enabled(), "mesh values through memory (LARP_MESH_MEMORY): pipelines get a second form");
        }
        on
    })
}

/// Whether draws take the second form where it is made: while [`on`]. (Our line can flip it in one run,
/// `LARP_AB=<seconds>,LARP_MESH_MEMORY`; this build has no such flips, so it is always so.)
pub(crate) fn drawn() -> bool {
    true
}

/// The least values a vertex a mesh program has to hand on for the second form to be worth it
/// (`LARP_MESH_MEMORY_LEAST`). Below it the groups run as fast in the first: depth and shadow passes hand
/// on 4 to 9.
fn least() -> u32 {
    static LEAST: OnceLock<u32> = OnceLock::new();
    *LEAST.get_or_init(|| std::env::var("LARP_MESH_MEMORY_LEAST").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(12))
}

/// Whether a mesh program that hands on `values` a vertex is worth a second form.
pub(crate) fn worth(values: u32) -> bool {
    on() && values >= least()
}
