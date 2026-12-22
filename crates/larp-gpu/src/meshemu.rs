// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Cards without mesh shaders (GTX 10 / Pascal, GTX 9 / Maxwell, Volta):
//! the mesh shader patch's `d3d12.dll` beside `larp.exe`.
//!
//! The title draws its world with mesh shaders. A card without them has
//! every mesh pipeline refused (`crate::pipeline::host`), and nothing of
//! the world is drawn. The mesh shader patch (a GPL-3.0 build of
//! JimmyMcThiccus/ff7-rebirth-mesh-shaderless-patch, the one AMRIATO ships
//! beside its exe: `d3d12.dll` plus its `meshemu\` folder with
//! `tools\meshemu-conv.exe`) sits in front of Windows' `d3d12.dll`, reports
//! mesh shaders, and runs each mesh draw as a compute pass that writes an
//! index buffer, a barrier, and an indexed draw whose vertex shader is the
//! mesh program again: three steps that each wait for the one before, for
//! every mesh draw, thousands of times a frame. The patch is loaded before
//! ours by the usual DLL search (the exe's folder first) and keeps the
//! Agility SDK export of `larp.exe` working, since it forwards to the
//! system `d3d12.dll`.
//!
//! What this module adds:
//! * knowing that the patch is there: the log says so, a refused mesh
//!   pipeline says where to put the patch, and the GPU hangs measured on a
//!   GTX 1080 under that patch are avoided ([`pascal_left_out`]);
//! * the patch's "corner" draws for indirect mesh dispatches (ported from
//!   AMRIATO 0.8q, `victory-gpu` `meshemu.rs` and `indirect::batch`). For
//!   most programs the patch has a conversion to one vertex shader run per
//!   corner of each primitive slot, so a mesh dispatch becomes
//!   `DrawInstanced(vertices, groups)`, one step that waits for nothing. A
//!   direct dispatch the patch converts itself. An indirect one it cannot:
//!   the group count is in a buffer, and a draw record is four words where
//!   a mesh record is three. So [`Batch`] converts the records on the card,
//!   many executions per pass and one wait per pass, and the execution is
//!   recorded with a draw signature while the mesh pipeline is bound: the
//!   patch puts its corner pipeline there. `LARP_MESH_CORNER=0`: not asked,
//!   every mesh draw goes the patch's three-step way.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, s};

use crate::host::{HostList, host};

/// The patch's module: the `d3d12.dll` beside the exe, by its full path
/// (the patch loads Windows' own `d3d12.dll` too, under the same name).
/// Asked once the device is made, long after the patch is loaded.
fn export(name: &std::ffi::CStr) -> Option<usize> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    let beside = std::env::current_exe().ok()?.with_file_name("d3d12.dll");
    let wide: Vec<u16> = beside.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a module of this process by its full path (no reference
    // taken); a plain export lookup.
    unsafe {
        let module = GetModuleHandleW(wide.as_ptr());
        if module.is_null() {
            return None;
        }
        GetProcAddress(module, name.as_ptr().cast()).map(|f| f as usize)
    }
}

/// Whether the loaded `d3d12.dll` is the mesh shader patch (it exports
/// `MeshemuSkips`). Asked once the device is made.
pub(crate) fn patch() -> bool {
    static PATCH: OnceLock<bool> = OnceLock::new();
    *PATCH.get_or_init(|| {
        let found = export(c"MeshemuSkips").is_some();
        tracing::info!(
            patch = found,
            "mesh shaders: the mesh shader patch's d3d12.dll (cards without mesh shaders) is {}",
            if found { "loaded: mesh draws are emulated" } else { "not loaded" }
        );
        found
    })
}

/// Compute programs that hung a GTX 1080 under the mesh shader patch at the
/// same points of the story in every run ("Graphics TEX Exception: TEX
/// LAYOUT", nvlddmkm event 13, DEVICE_HUNG): the prison cutscene about 70 s
/// in, and the robbery about 13 minutes in. Measured with AMRIATO 0.8q on
/// 2026-12-04; nothing was seen missing without them over 25 minutes.
/// Their neighbour `9146291b38ea9ce1` must stay: without it the characters'
/// bodies are not drawn.
const PASCAL_HANGS: [&str; 2] = ["0452fc2d2e2fc4c3", "fc5e66f8f873d3bb"];

/// Whether `hash` is one of [`PASCAL_HANGS`] and is left out: only with the
/// mesh shader patch loaded (the cards that need it are the cards these
/// hang), unless `LARP_PASCAL_HANGS=1` keeps them.
pub(crate) fn pascal_left_out(hash: &str) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    if *KEEP.get_or_init(|| std::env::var_os("LARP_PASCAL_HANGS").is_some_and(|v| v == "1")) {
        return false;
    }
    PASCAL_HANGS.iter().any(|h| h.eq_ignore_ascii_case(hash)) && patch()
}

type Ask = unsafe extern "C" fn(*mut std::ffi::c_void) -> u32;

/// The patch's `MeshemuCorner`, once its module is loaded; none without the
/// patch, with an older one, or with `LARP_MESH_CORNER=0`.
fn ask() -> Option<Ask> {
    static FOUND: OnceLock<usize> = OnceLock::new();
    let found = *FOUND.get_or_init(|| {
        if std::env::var_os("LARP_MESH_CORNER").is_some_and(|v| v == "0") || !patch() {
            return 0;
        }
        let f = export(c"MeshemuCorner").unwrap_or(0);
        tracing::info!(
            found = f != 0,
            "indirect mesh draws in one step where the mesh shader patch has a corner conversion (its \
             meshemu\\corner.txt; LARP_MESH_CORNER=0: not asked)"
        );
        f
    });
    // SAFETY: the address of the export, of that type.
    (found != 0).then(|| unsafe { std::mem::transmute::<usize, Ask>(found) })
}

/// The vertices a group of `pso`'s corner draw, 0 if the patch draws it the
/// three-step way (no patch, no conversion yet, or switched off).
pub(crate) fn corner(pso: &ID3D12PipelineState) -> u32 {
    match ask() {
        // SAFETY: the patch's function, with a pipeline it made.
        Some(f) => unsafe { f(pso.as_raw()) },
        None => 0,
    }
}

/// Indirect mesh executions recorded as corner draws, and passes that
/// converted their records, since the start.
pub(crate) static DRAWN: AtomicU64 = AtomicU64::new(0);
pub(crate) static PASSES: AtomicU64 = AtomicU64::new(0);

/// The jobs of one pass.
const JOBS: u32 = 256;
/// The bytes of its table in upload memory: the count, 12 bytes of
/// nothing, then 16 a job.
const TABLE: u64 = 16 + 16 * JOBS as u64;
/// The bytes of a converted record's place: one draw record.
pub(crate) const SLOT: u32 = 16;
/// The host copies one pass can read.
const SOURCES: usize = 4;

/// The conversion pass. Per job: the source (0-3), the record's word in
/// it, the word of its place in the pass's output, the vertices a group.
/// A record over the most a dispatch runs is a slot the title has not
/// filled (it leaves all ones there): it draws nothing, as the argument
/// clamp makes it (`crate::indirect`). Mesh dispatches of the console's are
/// one-dimensional. Written for both compilers `D3DCompile` may be (no
/// byte-address methods, no embedded root signature).
const SOURCE: &str = r#"
StructuredBuffer<uint> src0 : register(t0);
StructuredBuffer<uint> src1 : register(t1);
StructuredBuffer<uint> src2 : register(t2);
StructuredBuffer<uint> src3 : register(t3);
StructuredBuffer<uint> jobs : register(t4);
RWStructuredBuffer<uint> dst : register(u0);
uint load(uint source, uint at) {
    if (source == 0) return src0[at];
    if (source == 1) return src1[at];
    if (source == 2) return src2[at];
    return src3[at];
}
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint count = jobs[0];
    if (id.x >= count) {
        return;
    }
    uint at = 4u + id.x * 4u;
    uint source = jobs[at];
    uint word = jobs[at + 1u];
    uint place = jobs[at + 2u];
    uint vertices = jobs[at + 3u];
    uint x = load(source, word);
    uint y = load(source, word + 1u);
    uint z = load(source, word + 2u);
    if (x > 65535u) {
        x = 0;
    }
    uint groups = x * min(y, 1u) * min(z, 1u);
    dst[place] = groups == 0 ? 0 : vertices;
    dst[place + 1u] = groups;
    dst[place + 2u] = 0;
    dst[place + 3u] = 0;
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| match make() {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::warn!(error = %e, "corner draws: the conversion pass is not made; indirect mesh draws go the three-step way");
            None
        }
    })
    .as_ref()
}

fn make() -> windows::core::Result<Pass> {
    let device = &host().ok_or_else(windows::core::Error::empty)?.device;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            s!("corner"),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                std::slice::from_raw_parts(errors.GetBufferPointer().cast::<u8>(), errors.GetBufferSize())
            };
            tracing::warn!("corner draws: the pass did not compile: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    let srv = |register| crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, register);
    let root = crate::host::root_signature_from_params(
        device,
        &[srv(0), srv(1), srv(2), srv(3), srv(4), crate::host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0)],
    )?;
    // SAFETY: the blob's own bytes.
    unsafe {
        let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
        let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
            ..Default::default()
        })?;
        Ok(Pass { root, pso })
    }
}

/// The host copies indirect records were read from last: what a pass opens
/// with besides the one of the execution that opens it, as the executions
/// after it may read theirs from another one.
static RECENT: std::sync::Mutex<Vec<std::sync::Weak<crate::shadow::Shadow>>> = std::sync::Mutex::new(Vec::new());

/// [`RECENT`] that live, `first` put in front of them; the others.
fn recent(first: &std::sync::Arc<crate::shadow::Shadow>) -> Vec<(u64, ID3D12Resource)> {
    let mut copies = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    let live: Vec<_> =
        copies.iter().filter_map(std::sync::Weak::upgrade).filter(|c| c.id() != first.id()).collect();
    *copies = std::iter::once(first).chain(&live).take(SOURCES).map(std::sync::Arc::downgrade).collect();
    live.iter().map(|c| (c.id(), c.buffer.clone())).collect()
}

/// The records converted by one pass: its table in upload memory, which the
/// CPU goes on filling while the list is recorded (the pass is as wide as
/// the table, its threads past the count do nothing), and where the
/// converted records are.
pub(crate) struct Batch {
    /// The table (CPU address, [`TABLE`] bytes, alive until the list's
    /// reset).
    table: usize,
    /// The buffer and the offset of the first converted record.
    pub(crate) scratch: ID3D12Resource,
    base: u64,
    /// The host copies the pass reads, by number (0: none).
    sources: [u64; SOURCES],
    /// The jobs so far: (source, word, vertices).
    known: Vec<(u32, u32, u32)>,
}

// SAFETY: the table is the list's own upload memory; D3D12 objects are
// free-threaded. A batch lives in the draw state of one list.
unsafe impl Send for Batch {}

impl Batch {
    /// Opens a batch in `list`: records the pass, which converts the
    /// records of the executions recorded after it, of `first`'s host copy
    /// and of the recent ones. Replaces the list's compute root signature
    /// and pipeline (the caller binds its own after). `None` without the
    /// pass, or without room.
    pub(crate) fn open(list: &HostList, first: &std::sync::Arc<crate::shadow::Shadow>) -> Option<Batch> {
        let p = pass()?;
        let (jobs_gpu, jobs) = list.scratch(TABLE)?;
        let (scratch, base) = list.indirect_slot(u64::from(JOBS) * u64::from(SLOT))?;
        let gpu = |b: &ID3D12Resource| {
            // SAFETY: a live buffer.
            Some(unsafe { b.GetGPUVirtualAddress() }).filter(|at| at.is_multiple_of(4))
        };
        // A source there is none of is the first again, which no job names.
        let mut ids = [0u64; SOURCES];
        let mut sources = [gpu(&first.buffer)?; SOURCES];
        ids[0] = first.id();
        for (i, (id, buffer)) in recent(first).iter().take(SOURCES - 1).enumerate() {
            if let Some(at) = gpu(buffer) {
                // Read only if a job names it; kept alive for the list.
                list.keep(buffer);
                (ids[i + 1], sources[i + 1]) = (*id, at);
            }
        }
        // SAFETY: the list's own upload memory, written before it runs.
        unsafe { jobs.cast::<u32>().write_volatile(0) };
        let out = gpu(&scratch)? + base;
        // SAFETY: an open list; our root signature and pipeline; live
        // buffers. The sources are read in the common state, ordered after
        // their writers by the title's barrier to execute-indirect (widened
        // to compute reads, `crate::barriers`); the place is the list's
        // indirect scratch, which no earlier execution of the list fetches
        // (`HostList::indirect_slot`).
        unsafe {
            let l = &list.list;
            l.SetComputeRootSignature(&p.root);
            l.SetPipelineState(&p.pso);
            for (i, source) in sources.into_iter().enumerate() {
                l.SetComputeRootShaderResourceView(i as u32, source);
            }
            l.SetComputeRootShaderResourceView(4, jobs_gpu);
            l.SetComputeRootUnorderedAccessView(5, out);
            l.Dispatch(JOBS / 64, 1, 1);
        }
        crate::barriers::wait(list, crate::barriers::Wait::ClampAfter);
        let passes = PASSES.fetch_add(1, Ordering::Relaxed) + 1;
        if passes.is_power_of_two() || passes.is_multiple_of(50_000) {
            let drawn = DRAWN.load(Ordering::Relaxed);
            tracing::info!(
                passes,
                drawn,
                per_pass = %format!("{:.1}", drawn as f64 / passes as f64),
                "corner draws: indirect mesh records converted on the card, one wait a pass"
            );
        }
        Some(Batch { table: jobs as usize, scratch, base, sources: ids, known: Vec::with_capacity(32) })
    }

    /// Where, in [`Batch::scratch`], the draw record of the mesh record at
    /// `offset` of the host copy `id` is once the pass has run, drawn as
    /// `vertices` vertices an instance and an instance a group: a job is
    /// added if there is none. `None` if the pass cannot read that copy or
    /// has no room left.
    pub(crate) fn place(&mut self, id: u64, offset: u64, vertices: u32) -> Option<u64> {
        let source = self.sources.iter().position(|&s| s == id)? as u32;
        let word = u32::try_from(offset / 4).ok().filter(|_| offset.is_multiple_of(4))?;
        word.checked_add(3)?;
        let key = (source, word, vertices);
        let place = |i: usize| self.base + i as u64 * u64::from(SLOT);
        if let Some(i) = self.known.iter().position(|k| *k == key) {
            return Some(place(i));
        }
        let i = self.known.len();
        if i == JOBS as usize {
            return None;
        }
        let out_word = u32::try_from(i as u64 * u64::from(SLOT) / 4).ok()?;
        self.known.push(key);
        let table = self.table as *mut u32;
        // SAFETY: inside the table: fewer than [`JOBS`] jobs before it
        // ([`Batch::open`]).
        unsafe {
            let to = table.add(4 + 4 * i);
            to.write_volatile(source);
            to.add(1).write_volatile(word);
            to.add(2).write_volatile(out_word);
            to.add(3).write_volatile(vertices);
            table.write_volatile(i as u32 + 1);
        }
        Some(place(i))
    }
}

#[cfg(test)]
mod tests {
    use super::{JOBS, PASCAL_HANGS, SLOT, TABLE};

    #[test]
    fn the_hangs_are_shader_hashes() {
        for h in PASCAL_HANGS {
            assert_eq!(h.len(), 16);
            assert!(h.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn a_pass_covers_its_table() {
        assert_eq!(JOBS % 64, 0);
        assert_eq!(TABLE, 16 + 16 * u64::from(JOBS));
        assert_eq!(SLOT, 16);
    }
}
