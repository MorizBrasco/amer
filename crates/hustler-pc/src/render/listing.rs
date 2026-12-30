//! One frame written down: every draw and dispatch with its programs, what it reads and writes, and the arguments the card really used
//! (`docs/PC_RENDER.md`, "Looking at it").
//!
//! How much is drawn is decided on the card for most of the frame, by programs that write other programs' arguments. A list of our calls says
//! nothing about that, so the arguments are copied in the same command list, right behind the call that used them, and the card counts what
//! became of each draw. At the end of each list the textures it wrote are measured: where a picture is lost, the first list behind which it
//! is gone says so. [`super::sheet`] asks for the frame before its pictures and writes the list beside them.
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;


use super::files::FileTexture;
use super::sheet::{self, Programs, RANGE};
use super::textures::Tex;
use crate::d3d::err;

/// Bytes kept of one call's arguments, and calls with some.
const EACH: u64 = 32;
const MOST: u32 = 1 << 16;
/// Draws that are counted, and the bytes of what the card says of one.
const COUNTED: u32 = 1 << 14;
const SAYS: u64 = size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS1>() as u64;
/// Textures that are measured, over all lists.
const MEASURED: u32 = 1 << 14;
/// Bytes of buffers that are kept of one frame.
const KEPT: u64 = 1 << 30;
/// Bytes of the arguments by the kind of call: draw, indexed draw, dispatch, mesh dispatch.
const BYTES: [u64; 4] = [16, 20, 12, 12];

struct Line {
    /// Which list of ours, and which call in it.
    list: u64,
    call: u32,
    what: String,
    /// The kind of call and the place of its arguments.
    arguments: Option<(usize, u32)>,
    /// The number of the query around it.
    counted: Option<u32>,
}

/// A frame that was written down.
pub(super) struct Listing {
    back: ID3D12Resource,
    lines: Vec<Line>,
    used: u32,
    /// The queries, where their answers go, and how many were asked.
    queries: ID3D12QueryHeap,
    answers: ID3D12Resource,
    asked: u32,
    /// What measures textures: the program, a heap for their views, what it writes and the copy the processor reads.
    program: (ID3D12RootSignature, ID3D12PipelineState),
    views: ID3D12DescriptorHeap,
    found: [ID3D12Resource; 2],
    /// The textures that were, each with the list it was in.
    left: Vec<(u64, Arc<Tex>)>,
    /// The textures of the game's files that were read, by their resource, measured at the end.
    files: Vec<(usize, FileTexture)>,
    /// What programs that are looked at read ([`wanted`]), and which had their turn.
    looked: String,
    seen: Vec<String>,
    /// The numbers of our textures they read or write: the sheet keeps them whole.
    whole: BTreeSet<u32>,
    /// What goes into files beside the list, by what their names end in: copies of buffers, and what the processor had.
    kept: Vec<(String, ID3D12Resource, u64)>,
    laid: Vec<(String, Vec<u8>)>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Listing {}

static ON: AtomicBool = AtomicBool::new(false);
static NOW: Mutex<Option<Listing>> = Mutex::new(None);
static LISTS: AtomicU64 = AtomicU64::new(0);
/// The lists in the order they went to the card's queues since a frame was begun, with the queue. (They go there while the frame is
/// recorded and after that.)
static RAN: Mutex<Option<Vec<(u64, usize)>>> = Mutex::new(None);
static FOLLOWS: AtomicBool = AtomicBool::new(false);

/// Whether what is recorded now is to be written down.
#[inline]
pub(super) fn on() -> bool {
    ON.load(Relaxed)
}

/// The number of a list that begins.
#[inline]
pub(super) fn number() -> u64 {
    LISTS.fetch_add(1, Relaxed)
}

/// List `number` goes to a queue of the card.
#[inline]
pub(super) fn ran(number: u64, queue: usize) {
    if FOLLOWS.load(Relaxed)
        && let Some(all) = RAN.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
    {
        all.push((number, queue));
    }
}

/// The textures somebody watches, by number: `LARP_PC_RENDER_WATCH=<width>x<height>x<format of the card's>` has every call logged that writes such
/// a one, in every frame. (What a texture shows may have been drawn long before the frame that is written down.)
static WATCHED: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());
static WATCHES: AtomicBool = AtomicBool::new(false);

/// Whether there is any such texture.
#[inline]
pub(super) fn watches() -> bool {
    WATCHES.load(Relaxed)
}

/// A texture was made.
pub(super) fn made(id: u32, width: u64, height: u32, format: u32) {
    static WANTED: OnceLock<Option<[u64; 3]>> = OnceLock::new();
    let wanted = WANTED.get_or_init(|| {
        let of = std::env::var("LARP_PC_RENDER_WATCH").ok()?;
        of.split('x').filter_map(|n| n.trim().parse().ok()).collect::<Vec<u64>>().try_into().ok()
    });
    if *wanted == Some([width, height.into(), format.into()]) {
        WATCHED.lock().unwrap_or_else(|e| e.into_inner()).insert(id);
        WATCHES.store(true, Relaxed);
        tracing::info!("PC renderer: watched: tex{id} was made");
    }
}

/// Whether it is one of them.
pub(super) fn watched(id: u32) -> bool {
    WATCHED.lock().unwrap_or_else(|e| e.into_inner()).contains(&id)
}

/// Whether what a draw or dispatch reads is wanted byte by byte: one of its programs is named in `LARP_PC_RENDER_LOOK`, and had no turn in
/// this frame. `names`: as [`super::programs::Program::names`] gives them.
pub(super) fn wanted(names: &str) -> bool {
    static NAMED: OnceLock<Vec<String>> = OnceLock::new();
    let named = NAMED.get_or_init(|| {
        let of = std::env::var("LARP_PC_RENDER_LOOK").unwrap_or_default();
        of.split(|c: char| !c.is_ascii_hexdigit()).filter(|h| h.len() == 16).map(str::to_ascii_lowercase).collect()
    });
    let Some(name) = named.iter().find(|h| names.contains(h.as_str())) else { return false };
    let mut now = NOW.lock().unwrap_or_else(|e| e.into_inner());
    let Some(l) = now.as_mut().filter(|l| !l.seen.contains(name)) else { return false };
    l.seen.push(name.clone());
    true
}

/// Keeps what such a program reads: its call as it is written down, and the bytes of its buffers. Its textures are kept whole too.
pub(super) fn look(call: &str, bytes: &str) {
    if let Some(l) = NOW.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        l.looked.push_str(&format!("{call}\n{bytes}\n"));
        l.whole.extend(textures_in(call));
    }
}

/// Whether all that rays can hit is wanted some time: `LARP_PC_RENDER_LOOK` says `rays`, among others.
pub(super) fn follows_rays() -> bool {
    static NAMED: OnceLock<bool> = OnceLock::new();
    let named = || std::env::var("LARP_PC_RENDER_LOOK").is_ok_and(|v| v.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "rays"));
    *NAMED.get_or_init(named)
}

/// Whether it is wanted of this frame.
pub(super) fn rays() -> bool {
    on() && follows_rays()
}

/// Keeps bytes of a buffer as they are at this point of a list, for a file whose name ends in `end`.
///
/// # Safety
/// `list` is open, and its global barriers may be used; the buffer can be copied from and lives until the card is through.
pub(super) unsafe fn keep(list: &ID3D12GraphicsCommandList7, device: &ID3D12Device, end: String, from: &ID3D12Resource, at: u64, bytes: u64) {
    let mut now = NOW.lock().unwrap_or_else(|e| e.into_inner());
    let Some(l) = now.as_mut() else { return };
    let had: u64 = l.kept.iter().map(|(.., n)| n).sum();
    if bytes == 0 || had + bytes > KEPT || l.kept.iter().any(|(e, ..)| *e == end) {
        return;
    }
    match sheet::buffer(device, bytes, D3D12_HEAP_TYPE_READBACK) {
        Ok(to) => {
            let all = D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                SyncAfter: D3D12_BARRIER_SYNC_ALL,
                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
            };
            let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &all } };
            // SAFETY: the caller's list and buffer; the barrier lives for the calls; the copy is kept until the card is through ([`end`]).
            unsafe {
                list.Barrier(&[group]);
                list.CopyBufferRegion(&to, 0, from, at, bytes);
                list.Barrier(&[group]);
            }
            l.kept.push((end, to, bytes));
        }
        Err(why) => tracing::warn!("PC renderer: {end} is not kept: {why}"),
    }
}

/// Keeps what the processor has, for a file whose name ends in `end`.
pub(super) fn lay(end: String, bytes: Vec<u8>) {
    if let Some(l) = NOW.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        && l.laid.iter().all(|(e, _)| *e != end)
    {
        l.laid.push((end, bytes));
    }
}

/// The numbers of the textures a call names.
fn textures_in(call: &str) -> impl Iterator<Item = u32> {
    call.split("tex").skip(1).filter_map(|t| t.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok())
}

/// A name for a texture of the game's files; it is measured at the frame's end.
pub(super) fn file(t: &FileTexture) -> String {
    let at = t.resource().as_raw() as usize;
    let mut now = NOW.lock().unwrap_or_else(|e| e.into_inner());
    let Some(l) = now.as_mut() else { return "file".into() };
    let n = l.files.iter().position(|(f, _)| *f == at).unwrap_or_else(|| {
        l.files.push((at, t.clone()));
        l.files.len() - 1
    });
    format!("file{n}")
}

/// From now on it is written down.
pub(super) fn begin(device: &ID3D12Device, programs: &Programs) -> Result<(), String> {
    let desc = D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS1, Count: COUNTED, NodeMask: 0 };
    let mut queries: Option<ID3D12QueryHeap> = None;
    // SAFETY: a plain creation.
    unsafe { device.CreateQueryHeap(&desc, &mut queries) }.map_err(err("queries for a frame's list"))?;
    let queries = queries.ok_or("no queries for a frame's list")?;
    let desc = D3D12_DESCRIPTOR_HEAP_DESC {
        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
        NumDescriptors: MEASURED,
        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
        NodeMask: 0,
    };
    // SAFETY: a plain creation.
    let views = unsafe { device.CreateDescriptorHeap(&desc) }.map_err(err("views for a frame's list"))?;
    let buffer = |bytes, kind| sheet::buffer(device, bytes, kind);
    let range = RANGE * u64::from(MEASURED);
    let new = Listing {
        back: buffer(EACH * u64::from(MOST), D3D12_HEAP_TYPE_READBACK)?,
        lines: Vec::new(),
        used: 0,
        queries,
        answers: buffer(SAYS * u64::from(COUNTED), D3D12_HEAP_TYPE_READBACK)?,
        asked: 0,
        program: (programs.signature.clone(), programs.range.clone()),
        views,
        found: [buffer(range, D3D12_HEAP_TYPE_DEFAULT)?, buffer(range, D3D12_HEAP_TYPE_READBACK)?],
        left: Vec::new(),
        files: Vec::new(),
        looked: String::new(),
        seen: Vec::new(),
        whole: BTreeSet::new(),
        kept: Vec::new(),
        laid: Vec::new(),
    };
    *NOW.lock().unwrap_or_else(|e| e.into_inner()) = Some(new);
    *RAN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Vec::new());
    FOLLOWS.store(true, Relaxed);
    ON.store(true, Relaxed);
    Ok(())
}

/// No more of it. The list may be written when the card is through with what was recorded so far.
pub(super) fn end() -> Option<Listing> {
    ON.store(false, Relaxed);
    NOW.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Has the card count what becomes of the draw that is recorded next; [`counted`] ends it.
///
/// # Safety
/// `list` is open, and one that draws.
pub(super) unsafe fn count(list: &ID3D12GraphicsCommandList7) -> Option<u32> {
    let mut now = NOW.lock().unwrap_or_else(|e| e.into_inner());
    let l = now.as_mut().filter(|l| l.asked < COUNTED)?;
    let n = l.asked;
    l.asked += 1;
    // SAFETY: the caller's list; each query is asked once.
    unsafe { list.BeginQuery(&l.queries, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, n) };
    Some(n)
}

/// # Safety
/// The list of [`count`], which gave `n`.
pub(super) unsafe fn counted(list: &ID3D12GraphicsCommandList7, n: u32) {
    if let Some(l) = NOW.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        // SAFETY: the caller's.
        unsafe { list.EndQuery(&l.queries, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, n) };
    }
}

/// Measures what a list left in textures.
///
/// # Safety
/// The list is open and at its end (its heaps, root signature and program change), the textures are at home in it.
pub(super) unsafe fn left(number: u64, list: &ID3D12GraphicsCommandList7, device: &ID3D12Device, textures: Vec<Arc<Tex>>) {
    let mut now = NOW.lock().unwrap_or_else(|e| e.into_inner());
    let Some(l) = now.as_mut() else { return };
    // SAFETY: the caller's; the views are new places of the heap; everything is kept until the card is through ([`end`]).
    unsafe {
        l.measures(list);
        let start = l.views.GetCPUDescriptorHandleForHeapStart();
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        for t in textures {
            let n = l.left.len() as u32;
            if n == MEASURED {
                return;
            }
            let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + step * n as usize };
            let Some([kind, width, height, slice, channels, plain]) = sheet::look_at(device, &t, at) else { continue };
            list.SetComputeRoot32BitConstants(2, 10, [n, kind, width, height, slice, channels, plain, 0, 0, n].as_ptr().cast(), 0);
            list.Dispatch(1, 1, 1);
            l.left.push((number, t));
        }
    }
}

/// Writes a call down. `arguments`: the kind of a call that has them from the card, and the buffer and place they lie in. `counted`: the
/// number [`count`] gave.
///
/// # Safety
/// `list` is open and records the call just before this.
pub(super) unsafe fn say(
    number: u64,
    call: u32,
    what: String,
    list: &ID3D12GraphicsCommandList7,
    arguments: Option<(usize, &ID3D12Resource, u64)>,
    counted: Option<u32>,
) {
    let mut now = NOW.lock().unwrap_or_else(|e| e.into_inner());
    let Some(l) = now.as_mut() else { return };
    let arguments = arguments.filter(|_| l.used < MOST).map(|(kind, buffer, at)| {
        let place = l.used;
        l.used += 1;
        let all = D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
            AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
        };
        let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &all } };
        // SAFETY: the caller's list; the barrier lives for the calls; the buffer is kept until the card is through ([`end`]).
        unsafe {
            list.Barrier(&[group]);
            list.CopyBufferRegion(&l.back, EACH * u64::from(place), buffer, at, BYTES[kind]);
            list.Barrier(&[group]);
        }
        (kind, place)
    });
    l.lines.push(Line { list: number, call, what, arguments, counted });
}

impl Listing {
    /// Makes a list ready for the program that measures.
    ///
    /// # Safety
    /// `list` is open; its heaps, root signature and program may change.
    unsafe fn measures(&self, list: &ID3D12GraphicsCommandList7) {
        // SAFETY: the caller's; everything is kept until the card is through ([`end`]).
        unsafe {
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetComputeRootSignature(&self.program.0);
            list.SetPipelineState(&self.program.1);
            // (The picture is the other program's.)
            (0..2).for_each(|n| list.SetComputeRootUnorderedAccessView(n, self.found[0].GetGPUVirtualAddress()));
        }
    }

    /// Whether a texture of ours is to be kept whole.
    pub(super) fn whole(&self, id: u32) -> bool {
        self.whole.contains(&id)
    }

    /// What the programs that are looked at read, if there were any.
    pub(super) fn looked(&self) -> Option<&str> {
        (!self.looked.is_empty()).then_some(self.looked.as_str())
    }

    /// Fetches what was counted and measured, and measures the textures of the game's files that were read.
    ///
    /// # Safety
    /// `list` runs behind the whole frame.
    pub(super) unsafe fn resolve(&self, list: &ID3D12GraphicsCommandList7, device: &ID3D12Device) {
        // (Behind the measurements of the lists.)
        // SAFETY: as in [`left`].
        unsafe {
            self.measures(list);
            let start = self.views.GetCPUDescriptorHandleForHeapStart();
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            for ((_, t), n) in self.files.iter().zip(self.left.len() as u32..MEASURED) {
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + step * n as usize };
                let Some([kind, width, height, slice, channels, plain]) = sheet::look_at_file(device, t, at) else { continue };
                list.SetComputeRoot32BitConstants(2, 10, [n, kind, width, height, slice, channels, plain, 0, 0, n].as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
            }
            let all = D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                SyncAfter: D3D12_BARRIER_SYNC_ALL,
                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
            };
            let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &all } };
            list.Barrier(&[group]);
        }
        if self.asked != 0 {
            // SAFETY: the caller's; both live until the card is through ([`Self::text`]).
            unsafe { list.ResolveQueryData(&self.queries, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, 0, self.asked, &self.answers, 0) };
        }
        // SAFETY: as above.
        unsafe { list.CopyBufferRegion(&self.found[1], 0, &self.found[0], 0, RANGE * u64::from(MEASURED)) };
    }

    /// Hands out what goes into files of its own: what their names end in, and the bytes. (The card is through with the frame.)
    pub(super) fn files(&self, mut file: impl FnMut(&str, &[u8]) -> Result<(), String>) -> Result<(), String> {
        for (end, bytes) in &self.laid {
            file(end, bytes)?;
        }
        for (end, buffer, bytes) in &self.kept {
            let mut p = std::ptr::null_mut();
            // SAFETY: a readback buffer of that many bytes nothing writes to any more, mapped until its bytes were handed out.
            unsafe {
                buffer.Map(0, None, Some(&mut p)).map_err(err("reading a buffer that was kept"))?;
                let done = file(end, std::slice::from_raw_parts(p.cast::<u8>().cast_const(), *bytes as usize));
                buffer.Unmap(0, None);
                done?;
            }
        }
        Ok(())
    }

    /// The list as text, a line a call, behind each list of ours what it left. (The card is through with the frame.)
    pub(super) fn text(mut self) -> Result<String, String> {
        let (mut p, mut q, mut f) = (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: readback buffers nothing writes to any more, mapped until they go.
        let (all, says, found) = unsafe {
            self.back.Map(0, None, Some(&mut p)).map_err(err("reading a frame's list"))?;
            self.answers.Map(0, None, Some(&mut q)).map_err(err("reading a frame's counts"))?;
            self.found[1].Map(0, None, Some(&mut f)).map_err(err("reading a frame's textures"))?;
            (
                std::slice::from_raw_parts(p.cast::<u8>().cast_const(), (EACH * u64::from(MOST)) as usize),
                std::slice::from_raw_parts(q.cast::<D3D12_QUERY_DATA_PIPELINE_STATISTICS1>().cast_const(), COUNTED as usize),
                std::slice::from_raw_parts(f.cast::<u8>().cast_const(), (RANGE * u64::from(MEASURED)) as usize),
            )
        };
        self.lines.sort_by_key(|l| (l.list, l.call));
        let mut left: Vec<(u64, u32, usize)> = self.left.iter().enumerate().map(|(n, (list, t))| (*list, t.id, n)).collect();
        left.sort_unstable();
        let mut left = left.into_iter().peekable();
        let mut text = String::new();
        FOLLOWS.store(false, Relaxed);
        if let Some(ran) = RAN.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let known: std::collections::HashSet<u64> = self.lines.iter().map(|l| l.list).collect();
            let ran: Vec<String> = ran.iter().filter(|(n, _)| known.contains(n)).map(|(n, q)| format!("{}{n}", if *q == 0 { "" } else { "c" })).collect();
            text.push_str(&format!("RAN {}\n", ran.join(" ")));
        }
        for (i, (_, t)) in self.files.iter().enumerate() {
            // SAFETY: a plain query of a live resource.
            let d = unsafe { t.resource().GetDesc() };
            let n = self.left.len() + i;
            let what = if n < MEASURED as usize { sheet::found(&found[n * RANGE as usize..][..RANGE as usize]) } else { "not measured".into() };
            let format = t.words[0];
            text.push_str(&format!("FILE file{i}: {}x{}x{} mips {} format {} as {format}: {what}\n", d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format.0));
        }
        let mut behind = |text: &mut String, before: u64| {
            while let Some((list, id, n)) = left.next_if(|&(list, ..)| list < before) {
                text.push_str(&format!("{list} LEFT tex{id}: {}\n", sheet::found(&found[n * RANGE as usize..][..RANGE as usize])));
            }
        };
        for l in &self.lines {
            behind(&mut text, l.list);
            text.push_str(&format!("{}.{} {}", l.list, l.call, l.what));
            if let Some((kind, place)) = l.arguments {
                let from = (EACH * u64::from(place)) as usize;
                let words: Vec<u32> =
                    all[from..from + BYTES[kind] as usize].chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().expect("four bytes"))).collect();
                text.push_str(&format!(" ARGS {words:?}"));
            }
            if let Some(n) = l.counted {
                let s = &says[n as usize];
                text.push_str(&format!(
                    " COUNTS vertices {} groups {} triangles {} clipped {} pixels {}",
                    s.VSInvocations, s.MSInvocations, s.CInvocations, s.CPrimitives, s.PSInvocations
                ));
            }
            text.push('\n');
        }
        behind(&mut text, u64::MAX);
        // SAFETY: mapped above; nothing looks at them any more.
        unsafe {
            self.back.Unmap(0, None);
            self.answers.Unmap(0, None);
            self.found[1].Unmap(0, None);
        }
        Ok(text)
    }
}
