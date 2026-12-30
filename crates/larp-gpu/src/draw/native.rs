//! 12-20. N5 binds a whole pipeline or leaves the whole draw to the old path.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

use larp_shader::{ResourceType, RootType};
use larp_shader::emit::{
    ROOT_SIGNATURE_DWORDS, SLOT_NATIVE_MEMORY, USER_GROUP_BASE, USER_NATIVE_HEAP, USER_NATIVE_HEAP_ROOT, USER_NATIVE_MEMORY,
    USER_NATIVE_SAMPLERS, USER_NATIVE_SAMPLERS_ANY, USER_NATIVE_VIEWS, USER_NATIVE_VIEWS_ANY, USER_QUAD_MASK,
    USER_ZERO, UserData,
};
use smallvec::SmallVec;
use windows::core::Interface;

use super::{Arg, HostList, HostPipeline, Root, Sent, State, This, View};
use crate::descriptor::native::{self, NativeHeap, TableWhy};
use crate::pipeline::host::Stage;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("LARP_NATIVE_BIND").is_ok_and(|v| v.trim() == "1");
        if asked && !native::enabled() {
            tracing::warn!("LARP_NATIVE_BIND=1 needs LARP_NATIVE_DESC=1, keeping the old bindings");
            return false;
        }
        asked
    })
}

#[derive(Default)]
pub(super) struct Bindings {
    selected: [Option<Arc<NativeHeap>>; 2],
    pub(super) active: bool,
    pub(super) pipeline: Option<crate::pipeline::NativeBinding>,
    // 12-20. The old path only needs the address. A native root must
    // also match the setter the title used at this bind point.
    kinds: [Vec<Option<Arg>>; 2],
}

impl Bindings {
    pub(super) fn set(&mut self, list: &HostList, heaps: [usize; 2]) {
        self.selected = heaps.map(|h| {
            if h == 0 {
                None
            } else {
                native::binding(crate::descriptor::heap(h as This))
            }
        });
        self.bind(list);
    }

    pub(super) fn bind(&mut self, list: &HostList) {
        let mut heaps = [None, None];
        let mut count = 0;
        for heap in self.selected.iter().flatten() {
            if list.first(Arc::as_ptr(heap) as usize) {
                list.hold(Box::new(Arc::clone(heap)));
            }
            heaps[count] = Some(heap.descriptor_heap().clone());
            count += 1;
        }
        // 12-20. SAFETY: The list holds the shader-visible heaps and their slots.
        unsafe { list.list.SetDescriptorHeaps(&heaps[..count]) };
        self.active = true;
    }

    /// 12-20 (step 4). A word of `USER_NATIVE_HEAP`, from the heap bound for it:
    /// the view heap's for words 0 and 1, the sampler heap's for word 2.
    fn heap_word(&self, dword: u32) -> Option<u32> {
        self.selected[usize::from(dword == 2)].as_ref()?.heap_word(dword)
    }

    /// 12-20 (twins). For a program that reads alternate views: whether the
    /// view table at `handle` (`count` slots, or all of its heap when read by a
    /// computed index) holds a buffer view that has none.
    fn twinless(&self, handle: u64, count: u32) -> Option<TableWhy> {
        // 12-20 (n5e). Handle 0 is the bound view heap itself (a heap root read).
        if handle == 0 {
            return self.selected[0].as_ref()?.twinless_whole().map(TableWhy::NoTwin);
        }
        reading(handle, || native::twinless(handle, (count != NO_SPAN).then_some(count)))
    }

    fn base(&self, list: &HostList, handle: u64, count: u32, sampler: bool) -> Result<u32, TableWhy> {
        reading(handle, || self.base_unguarded(list, handle, count, sampler))
    }

    fn base_unguarded(&self, list: &HostList, handle: u64, count: u32, sampler: bool) -> Result<u32, TableWhy> {
        let heap = self.selected[usize::from(sampler)].as_ref().ok_or(TableWhy::NoHeap)?;
        // 12-20 (step 4). A table read by a computed index has no span to check.
        let table = if count == NO_SPAN { native::trusted(handle)? } else { native::table(handle, count)? };
        if table.heap.as_raw() != heap.descriptor_heap().as_raw() {
            return Err(TableWhy::NoHeap);
        }
        // Keep the ring generation or immutable block until the recording
        // is released after its last submission.
        if let Some(lease) = table.lease {
            list.hold_table(lease);
        }
        Ok(table.first)
    }
}

/// `LARP_NATIVE_DEFER=1`: a bind made by a translating thread reads the
/// slots of a persistent table of the title's global blocks while the title's
/// thread may be rewriting it (once a frame). As the old path's draws do
/// (`thin::reading`), the read is made under that table's lock, which the
/// rewrite takes from its first write on. One table's lock at a time: a
/// rewrite takes them in any order. Nothing is taken with the switch off, for a
/// table of the transient pool, or for handle 0.
fn reading<T>(handle: u64, f: impl FnOnce() -> T) -> T {
    let _guard = (handle != 0 && crate::nativedefer::enabled())
        .then(|| crate::tablefill::persistent_covering(handle))
        .flatten()
        .and_then(|i| {
            crate::nativedefer::guarded();
            crate::list::table_reading(i)
        });
    f()
}

// 12-20. Title slots are the shader registers. D3D12 parameter indices
// belong to the whole signature and can differ between stages.
fn views(stage: &Stage) -> impl Iterator<Item = (Arg, u8, u32)> + '_ {
    [(Arg::Cbv, &stage.root_cbvs), (Arg::Srv, &stage.root_srvs), (Arg::Uav, &stage.root_uavs)]
        .into_iter()
        .flat_map(|(kind, slots)| slots.iter().map(move |&(slot, param)| (kind, slot, param)))
}

// 12-20. Section windows and their heaps live for the process. Do not
// consult the upload, shadow or table caches for a native address.
fn window(address: u64, size: u64) -> Option<u64> {
    Some(crate::nativemem::inside(address, size)?.gpu(address))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ViewWhy {
    Unset,
    Outside,
    Unaligned,
}

fn view_gpu(
    kind: Arg,
    address: u64,
    size: u64,
    resolve: impl FnOnce(u64, u64) -> Option<u64>,
) -> Result<u64, ViewWhy> {
    if address == 0 {
        return Err(ViewWhy::Unset);
    }
    let gpu = resolve(address, size).filter(|&gpu| gpu != 0).ok_or(ViewWhy::Outside)?;
    // 12-20. A raw root buffer starts on 16 bytes, a CBV on 256.
    // Rounding down would change the bytes the shader reads.
    if gpu % (if kind == Arg::Cbv { 256 } else { 16 }) != 0 {
        return Err(ViewWhy::Unaligned);
    }
    Ok(gpu)
}

/// 12-20 (step 4). The span asked of a table whose program reads it by a
/// computed index: none, so the host checks no slot.
const NO_SPAN: u32 = u32::MAX;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Arguments {
    words: [u32; ROOT_SIGNATURE_DWORDS as usize],
    views: SmallVec<[(Arg, u32, u64); 4]>,
    /// Some table in it was bound on trust (no span checked).
    trusted: bool,
}

impl Arguments {
    pub(super) fn send(&self, sent: &mut Sent, list: &HostList, p: &HostPipeline) {
        for &(kind, param, gpu) in &self.views {
            // 12-20. SAFETY: The signature matches and the placed buffer stays live.
            unsafe { sent.set(list, p.compute, param, kind, gpu) };
        }
        let mut at = 0;
        for stage in &p.stages {
            if let Some((param, count)) = stage.user_data {
                let end = at + count as usize;
                // 12-20. SAFETY: decide checked this block against the stage.
                unsafe { sent.constants(list, p.compute, param, &self.words[at..end]) };
                at = end;
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Off,
    NoForm,
    View(ViewWhy),
    MissingConstant,
    Table(TableWhy),
    /// The program reads title memory by address and no window of it is bound.
    Memory,
    /// 12-20 (bisect). A stage's hash is outside LARP_NATIVE_BIND_RANGE.
    Range,
    Native(Arguments),
}

/// 12-20. The window of title memory a program reads by address: the host
/// GPU address of its first byte, the title address of that byte, its length.
fn memory_window() -> Option<(u64, u64, u64)> {
    crate::nativemem::fed_window()
}

/// 12-20. Recheck every window and table before choosing the draw's
/// signature. A remap since a setter must not leave the old VA in use.
#[cfg(test)]
fn decide<'a>(
    stages: impl IntoIterator<Item = (u32, &'a [UserData])>,
    views: impl IntoIterator<Item = (Arg, u8, u32)>,
    roots: &[Root],
    kinds: &[Option<Arg>],
    quad: u32,
    base: impl FnMut(u64, u32, bool) -> Result<u32, TableWhy>,
    resolve: impl FnMut(u64, u64) -> Option<u64>,
    memory: impl FnMut() -> Option<(u64, u64, u64)>,
) -> Choice {
    decide_with(stages, views, roots, kinds, quad, base, resolve, memory, |_| None, |_, _| None)
}

/// 12-20 (step 4). As `decide`, with `heap_word` giving the words of
/// `USER_NATIVE_HEAP` (a program that reads a table by a computed index, or
/// reads an alternate view, asks for them; no answer, no native form).
fn decide_with<'a>(
    stages: impl IntoIterator<Item = (u32, &'a [UserData])>,
    views: impl IntoIterator<Item = (Arg, u8, u32)>,
    roots: &[Root],
    kinds: &[Option<Arg>],
    quad: u32,
    mut base: impl FnMut(u64, u32, bool) -> Result<u32, TableWhy>,
    mut resolve: impl FnMut(u64, u64) -> Option<u64>,
    mut memory: impl FnMut() -> Option<(u64, u64, u64)>,
    mut heap_word: impl FnMut(u32) -> Option<u32>,
    mut twinless: impl FnMut(u64, u32) -> Option<TableWhy>,
) -> Choice {
    let mut args = Arguments { words: [0; ROOT_SIGNATURE_DWORDS as usize], views: SmallVec::new(), trusted: false };
    // 12-20 (twins). A program that reads alternate views asks for word 1 of
    // the heap's words (the room of the region); no other read does.
    let stages: SmallVec<[(u32, &[UserData]); 4]> = stages.into_iter().collect();
    let twins = stages
        .iter()
        .any(|(_, users)| users.iter().any(|u| u.root == RootType::Other(USER_NATIVE_HEAP) && u.dword == 1));
    // The window is asked for once per bind, by the first view or word that needs it.
    let mut found: Option<Option<(u64, u64, u64)>> = None;
    let mut window_of = || *found.get_or_insert_with(&mut memory);
    for (kind, slot, param) in views {
        // The window's own register: a raw view of title memory, not a title root.
        if kind == Arg::Uav && slot == SLOT_NATIVE_MEMORY {
            match window_of().filter(|&(gpu, ..)| gpu != 0 && gpu % 16 == 0) {
                Some((gpu, ..)) => args.views.push((kind, param, gpu)),
                None => return Choice::Memory,
            }
            continue;
        }
        let s = usize::from(slot);
        let Some(&Root::View(address, size)) = roots.get(s) else { return Choice::View(ViewWhy::Unset) };
        if kinds.get(s) != Some(&Some(kind)) {
            return Choice::View(ViewWhy::Unset);
        }
        match view_gpu(kind, address, size, &mut resolve) {
            Ok(gpu) => args.views.push((kind, param, gpu)),
            Err(why) => return Choice::View(why),
        }
    }
    let mut at = 0;
    let mut used = !args.views.is_empty();
    for (count, users) in stages {
        let end = at + count as usize;
        if end + 2 * args.views.len() > args.words.len() {
            return Choice::NoForm;
        }
        let stage = &mut args.words[at..end];
        for u in users {
            let Some(word) = stage.get_mut(u.index as usize) else { return Choice::NoForm };
            *word = match u.root {
                RootType::Constants => {
                    let Some(Root::Constants(c)) = roots.get(usize::from(u.slot)) else {
                        return Choice::MissingConstant;
                    };
                    let Some(&value) = c.get(u.dword as usize) else { return Choice::MissingConstant };
                    used = true;
                    value
                }
                RootType::Other(USER_ZERO | USER_GROUP_BASE) => 0,
                // 12-20 (n5e). A table's base read as a number: the title's own address
                // of the table, as the console's register holds it, low then high dword.
                RootType::Table if u.dword < 2 => {
                    let Some(&Root::Table(handle)) = roots.get(usize::from(u.slot)) else {
                        return Choice::Table(TableWhy::NoHeap);
                    };
                    used = true;
                    (handle >> (32 * u.dword)) as u32
                }
                // 12-20 (n5e). A read through a heap root: the whole heap that is bound,
                // its slot 0 the title's heap base, so there is no base to give. The
                // draw is bound on trust (no slot is looked at, the shader clamps the
                // index), and a view heap with buffer views that have no alternate view
                // is refused as for a table read by a computed index.
                RootType::Other(USER_NATIVE_HEAP_ROOT) if u.dword < 2 => {
                    args.trusted = true;
                    used = true;
                    // Handle 0 asks about the bound view heap itself.
                    if twins && u.dword == 0 && let Some(why) = twinless(0, NO_SPAN) {
                        return Choice::Table(why);
                    }
                    0
                }
                RootType::Other(USER_QUAD_MASK) => quad,
                // 12-20. The window's start, low half then high half, and its length.
                RootType::Other(USER_NATIVE_MEMORY) => {
                    let Some((_, start, len)) = window_of() else { return Choice::Memory };
                    used = true;
                    match u.dword {
                        0 => start as u32,
                        1 => (start >> 32) as u32,
                        2 => len as u32,
                        _ => return Choice::NoForm,
                    }
                }
                // 12-20 (step 4). The word of a clamp: the heap's own, or no native form.
                RootType::Other(USER_NATIVE_HEAP) => {
                    let Some(value) = heap_word(u.dword) else { return Choice::NoForm };
                    used = true;
                    value
                }
                RootType::Other(
                    kind @ (USER_NATIVE_VIEWS | USER_NATIVE_SAMPLERS | USER_NATIVE_VIEWS_ANY | USER_NATIVE_SAMPLERS_ANY),
                ) if u.dword != 0 => {
                    let Some(&Root::Table(handle)) = roots.get(usize::from(u.slot)) else {
                        return Choice::Table(TableWhy::NoHeap);
                    };
                    used = true;
                    // The word of a table read by a computed index has no span to check.
                    let any = matches!(kind, USER_NATIVE_VIEWS_ANY | USER_NATIVE_SAMPLERS_ANY);
                    args.trusted |= any;
                    let span = if any { NO_SPAN } else { u.dword };
                    let sampler = matches!(kind, USER_NATIVE_SAMPLERS | USER_NATIVE_SAMPLERS_ANY);
                    let first = match base(handle, span, sampler) {
                        Ok(first) => first,
                        Err(why) => return Choice::Table(why),
                    };
                    // 12-20 (twins). A view table such a program reads must not
                    // hold a buffer view that has no alternate view: it would
                    // read null where the title meant data.
                    if twins && !sampler && let Some(why) = twinless(handle, span) {
                        return Choice::Table(why);
                    }
                    first
                }
                _ => return Choice::NoForm,
            };
        }
        at = end;
    }
    if used { Choice::Native(args) } else { Choice::NoForm }
}

// 12-20. A partial update can cover unused title words and several
// disjoint runs in the shader's compact block. Leave table bases alone.
fn constant_writes(
    mut users: &[UserData],
    slot: u32,
    offset: u32,
    values: &[u32],
    mut write: impl FnMut(u32, &[u32]),
) {
    while let Some((u, rest)) = users.split_first() {
        users = rest;
        if u.root != RootType::Constants || u32::from(u.slot) != slot || u.dword < offset {
            continue;
        }
        let Some(src) = values.get((u.dword - offset) as usize..) else { continue };
        if src.is_empty() {
            continue;
        }
        let mut n = 1;
        while n < src.len() && let Some((next, rest)) = users.split_first()
            && next.root == u.root && next.slot == u.slot
            && next.dword == u.dword + n as u32 && next.index == u.index + n as u32
        {
            users = rest;
            n += 1;
        }
        write(u.index, &src[..n]);
    }
}

// Limit host-side inspection to entries covered by the successful bind.
// A computed index, a heap root or a sampler supplies no such span.
fn fixed_handle(roots: &[Root], users: &[UserData], slot: u8, entry: u32) -> Option<u64> {
    if !users.iter().any(|u| u.slot == slot && u.root == RootType::Other(USER_NATIVE_VIEWS) && entry < u.dword) {
        return None;
    }
    let Root::Table(base) = roots.get(usize::from(slot))? else { return None };
    base.checked_add(u64::from(entry) * 32)
}

// A descriptor in the native heap does not tell the list which textures a
// dispatch uses. Repeat the old binder's use tracking for fixed texture
// operands only. Process writes first so a cast read sees the same bind's UAV.
pub(super) fn texture_uses(list: &HostList, roots: &[Root], stage: &Stage) -> Result<(), super::UploadUnavailable> {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("LARP_NATIVE_TEXTURE_USES").is_ok_and(|v| v.trim() == "1")) {
        return Ok(());
    }
    let host = &stage.translated().host;
    let mut reads = SmallVec::<[View; 4]>::new();
    for &(slot, entry) in &host.slot_views {
        let Some(handle) = fixed_handle(roots, &host.user_data, slot, entry) else { continue };
        let Some(view) = crate::descriptor::view(handle) else { continue };
        match view {
            View::Shader(0, _) | View::Unordered(0, ..) => {}
            View::Unordered(..) if !view.is_buffer() => {
                super::readable(list, ResourceType::Uav, &view, None)?;
            }
            View::Shader(..) | View::Placed(false, ..) if !view.is_buffer() => reads.push(view),
            _ => {}
        }
    }
    for view in reads {
        super::readable(list, ResourceType::Srv, &view, None)?;
    }
    Ok(())
}

// Optional and limited by the named shader's slot dump budget. Compare
// CPU-written WC bytes at record and submit. This cannot see later reuse
// while the GPU is running. No readback or extra GPU commands are issued.
fn trace_wc(list: &HostList, roots: &[Root], stage: &Stage) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("LARP_NATIVE_CBV_TRACE").is_ok_and(|v| v.trim() == "1")) {
        return;
    }
    let host = &stage.translated().host;
    for &(slot, dword, end, computed) in &host.constant_reads {
        let entry = dword / 8;
        let Some(handle) = fixed_handle(roots, &host.user_data, slot, entry) else { continue };
        let Some(View::Constant(address, size)) = crate::descriptor::view(handle) else { continue };
        if size == 0 || size > 65536 || !crate::regions::in_wc_heap(address as usize, size as usize)
            || !super::title_fill_still_cpu(address, size, |a, n| super::promoted_mirror_source(list, a, n))
        {
            continue;
        }
        let len = if computed != 0 { size } else { end.min(size) } as usize;
        let mut before = vec![0; len];
        if len == 0 || !crate::host::read_title(address as *const u8, &mut before) {
            continue;
        }
        let id = list.id();
        let shader = stage.shader.hash.clone();
        list.defer_host_read(address as *const u8, len, move || {
            let mut after = vec![0; len];
            let readable = crate::host::read_title(address as *const u8, &mut after);
            let changed = readable.then(|| before.chunks(4).zip(after.chunks(4)).enumerate()
                .filter_map(|(i, (a, b))| (a != b).then_some(4 * i)).take(16).collect::<Vec<_>>());
            tracing::info!(list = id, shader = %shader, slot, entry, len, ?changed,
                "native WC constant {address:#x} changed dword byte offsets from record to submit (first 16)");
        });
    }
}

impl State {
    pub(super) fn ensure_native_heaps(&mut self, list: &HostList) {
        if !self.native_bind.active {
            self.native_bind.bind(list);
            self.host_roots = [0; 2];
        }
    }

    pub(crate) fn title_view(&mut self, list: &HostList, compute: bool, slot: u32, kind: Arg, address: u64, size: u64) {
        self.set_view(compute, slot, address, size);
        if !enabled() || slot >= ROOT_SIGNATURE_DWORDS {
            return;
        }
        let kinds = &mut self.native_bind.kinds[usize::from(compute)];
        if kinds.len() <= slot as usize {
            kinds.resize(slot as usize + 1, None);
        }
        kinds[slot as usize] = Some(kind);
        // 12-20. Roots set before a matching signature exists are restored
        // on the first bind under that signature.
        let pipeline = self.native_bind.pipeline.clone();
        let Some(p) = pipeline.as_ref().and_then(|p| p.ready(compute)) else { return };
        // 12-20 (bisect). A program outside LARP_NATIVE_BIND_RANGE binds through today's path, so its
        // setters must not bind the native heaps and signature ahead of the draw either.
        if !bisect_allows(p.stages.iter().map(|s| s.shader.hash.as_str())) {
            return;
        }
        let Ok(gpu) = view_gpu(kind, address, size, window) else { return };
        for (expected, s, param) in p.stages.iter().flat_map(views) {
            if expected == kind && u32::from(s) == slot {
                self.ensure_native_heaps(list);
                self.bind_signature(list, p, compute);
                self.sent.forget(compute, param);
                // 12-20. SAFETY: This is the setter's register in the live
                // signature and the VA names an imported section window.
                unsafe { self.sent.set(list, compute, param, kind, gpu) };
            }
        }
    }

    pub(crate) fn title_constants(&mut self, list: &HostList, compute: bool, slot: u32, values: &[u32], offset: u32) {
        self.set_constants(compute, slot, values, offset);
        if !enabled() {
            return;
        }
        let pipeline = self.native_bind.pipeline.clone();
        let Some(p) = pipeline.as_ref().and_then(|p| p.ready(compute)) else { return };
        // 12-20 (bisect). A program outside LARP_NATIVE_BIND_RANGE binds through today's path, so its
        // setters must not bind the native heaps and signature ahead of the draw either.
        if !bisect_allows(p.stages.iter().map(|s| s.shader.hash.as_str())) {
            return;
        }
        for stage in &p.stages {
            let Some((param, _)) = stage.user_data else { continue };
            constant_writes(&stage.translated().host.user_data, slot, offset, values, |at, src| {
                self.ensure_native_heaps(list);
                self.bind_signature(list, p, compute);
                let n = src.len() as u32;
                // 12-20. SAFETY: The shader's user data maps this run into
                // its own root block. D3D12 copies these words now.
                unsafe {
                    if compute {
                        list.list.SetComputeRoot32BitConstants(param, n, src.as_ptr().cast(), at);
                    } else {
                        list.list.SetGraphicsRoot32BitConstants(param, n, src.as_ptr().cast(), at);
                    }
                }
                let had = self.sent.at(compute, param);
                // 12-20. A block the list has stays known; any other state
                // is resent whole by the next bind.
                let known = had.kind == Arg::Constants as u8;
                match had.words_mut().get_mut(at as usize..(at + n) as usize) {
                    Some(to) if known => to.copy_from_slice(src),
                    _ => had.kind = 0,
                }
            });
        }
    }

    pub(super) fn binding<'p>(
        &mut self,
        list: &HostList,
        p: &'p HostPipeline,
        compute: bool,
    ) -> (&'p HostPipeline, Choice) {
        let choice = if !enabled() {
            Choice::Off
        } else if let Some(twin) = p.native_bind.as_deref() {
            // 12-20 (bisect). A program outside LARP_NATIVE_BIND_RANGE keeps today's path.
            if !bisect_allows(twin.stages.iter().map(|s| s.shader.hash.as_str())) {
                return (self.direct_twin(list, p, compute), Choice::Range);
            }
            let stages = twin.stages.iter().map(|s| {
                (s.user_data.map_or(0, |(_, n)| n), s.translated().host.user_data.as_slice())
            });
            // 12-20 (slotdump). The tables of the named programs, slot by slot, a few times.
            let dump = slot_dump_wanted(twin.stages.iter().map(|s| s.shader.hash.as_str()))
                && SLOT_DUMPS.fetch_add(1, Relaxed) < 24;
            // 12-20 (nativewrites). A program that stores: the view tables it binds, for
            // the declarations of what it writes once it binds natively.
            let stores = twin.stages.iter().any(|s| s.translated().stores);
            let mut written: Vec<(u64, u32)> = Vec::new();
            let choice = decide_with(
                stages,
                twin.stages.iter().flat_map(views),
                self.roots_ref(compute),
                &self.native_bind.kinds[usize::from(compute)],
                self.quad_bits,
                |handle, count, sampler| {
                    let base = self.native_bind.base(list, handle, count, sampler);
                    if dump {
                        tracing::info!(list = list.id(), ?base, "native slot dump (count {count}, sampler {sampler}): {}",
                            native::describe(handle, count, base.ok()));
                    }
                    if stores && !sampler {
                        written.push((handle, count));
                    }
                    base
                },
                window,
                memory_window,
                |dword| self.native_bind.heap_word(dword),
                |handle, count| self.native_bind.twinless(handle, count),
            );
            if dump {
                for stage in &twin.stages {
                    tracing::info!(list = list.id(), shader = %stage.shader.hash, cbvs = ?stage.promoted_cbvs,
                        "native slot dump decision: {choice:?}");
                    if compute && matches!(choice, Choice::Native(_)) {
                        trace_wc(list, self.roots_ref(true), stage);
                    }
                }
            }
            if matches!(choice, Choice::Native(_)) {
                note_bound(twin.stages.iter().map(|s| s.shader.hash.as_str()));
                // 12-20 (nativewrites). What it writes through its tables' unordered
                // buffer views is declared as the old binder declares it.
                for (handle, count) in written {
                    let n = reading(handle, || native::declare_writes(list, handle, count));
                    WRITES_DECLARED.fetch_add(u64::from(n), Relaxed);
                }
                return (twin, choice);
            }
            choice
        } else {
            Choice::NoForm
        };
        (self.direct_twin(list, p, compute), choice)
    }
}

/// 12-20 (bisect). `LARP_NATIVE_BIND_RANGE=LO-HI` (hex, inclusive): a draw binds natively only if
/// the top 16 bits of every stage's shader hash are in it. Unset or unreadable: no limit.
fn bind_range() -> Option<(u64, u64)> {
    static RANGE: OnceLock<Option<(u64, u64)>> = OnceLock::new();
    *RANGE.get_or_init(|| {
        let text = std::env::var("LARP_NATIVE_BIND_RANGE").ok()?;
        let parsed = parse_range(&text);
        if parsed.is_none() {
            tracing::warn!("LARP_NATIVE_BIND_RANGE={text} is not LO-HI in hex, no limit");
        }
        parsed
    })
}

/// 12-20 (bisect). Whether a program may bind natively: every stage in LARP_NATIVE_BIND_RANGE and
/// none named by LARP_NATIVE_BIND_SKIP (hash prefixes, `;` or `,` between them).
fn bisect_allows<'a>(hashes: impl IntoIterator<Item = &'a str> + Clone) -> bool {
    in_range(bind_range(), hashes.clone()) && !skipped(bind_skip(), hashes)
}

fn bind_skip() -> &'static [String] {
    static SKIP: OnceLock<Vec<String>> = OnceLock::new();
    SKIP.get_or_init(|| {
        std::env::var("LARP_NATIVE_BIND_SKIP")
            .map(|v| v.split([';', ',']).map(|w| w.trim().to_ascii_lowercase()).filter(|w| !w.is_empty()).collect())
            .unwrap_or_default()
    })
}

/// 12-20 (slotdump). `LARP_NATIVE_SLOT_DUMP=<hash prefixes>`: log the tables a named
/// program binds natively, slot by slot ([`native::describe`]), the first 24 times.
static SLOT_DUMPS: AtomicU64 = AtomicU64::new(0);
/// 12-20 (nativewrites). Unordered buffer ranges native programs write, declared.
static WRITES_DECLARED: AtomicU64 = AtomicU64::new(0);

fn slot_dump_wanted<'a>(hashes: impl IntoIterator<Item = &'a str>) -> bool {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        std::env::var("LARP_NATIVE_SLOT_DUMP")
            .map(|v| v.split([';', ',']).map(|w| w.trim().to_ascii_lowercase()).filter(|w| !w.is_empty()).collect())
            .unwrap_or_default()
    });
    skipped(names, hashes)
}

fn skipped<'a>(skip: &[String], hashes: impl IntoIterator<Item = &'a str>) -> bool {
    !skip.is_empty() && hashes.into_iter().any(|h| skip.iter().any(|w| h.to_ascii_lowercase().starts_with(w.as_str())))
}

fn parse_range(text: &str) -> Option<(u64, u64)> {
    let (lo, hi) = text.split_once('-')?;
    let lo = u64::from_str_radix(lo.trim().trim_start_matches("0x"), 16).ok().filter(|&v| v <= 0xFFFF)?;
    let hi = u64::from_str_radix(hi.trim().trim_start_matches("0x"), 16).ok().filter(|&v| v <= 0xFFFF)?;
    Some((lo, hi))
}

/// 12-20 (bisect). Whether every hash (hex text of 64 bits) has its top 16 bits in `range`.
/// A hash that is not hex is out of any range.
fn in_range<'a>(range: Option<(u64, u64)>, hashes: impl IntoIterator<Item = &'a str>) -> bool {
    let Some((lo, hi)) = range else { return true };
    hashes.into_iter().all(|h| u64::from_str_radix(h, 16).is_ok_and(|v| (lo..=hi).contains(&(v >> 48))))
}

/// 12-20 (bisect). With LARP_NATIVE_BIND_LIST=1: the distinct programs bound natively this
/// period, in the order first seen (each as its stage hashes joined by '+').
static BOUND: std::sync::Mutex<(std::collections::BTreeSet<String>, Vec<String>)> =
    std::sync::Mutex::new((std::collections::BTreeSet::new(), Vec::new()));

fn list_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_NATIVE_BIND_LIST").is_ok_and(|v| v.trim() == "1"))
}

fn note_bound<'a>(hashes: impl IntoIterator<Item = &'a str>) {
    if !list_on() {
        return;
    }
    let key = hashes.into_iter().collect::<Vec<_>>().join("+");
    let mut all = BOUND.lock().unwrap_or_else(|e| e.into_inner());
    if all.0.insert(key.clone()) && all.1.len() < 32 {
        all.1.push(key);
    }
}

fn bound_line(frame: u64) {
    if !list_on() || frame % 300 != 0 {
        return;
    }
    let mut all = BOUND.lock().unwrap_or_else(|e| e.into_inner());
    tracing::info!(
        "native binding frame {frame}, {} distinct programs bound natively this period, first {}: {}",
        all.0.len(),
        all.1.len(),
        all.1.join(" ")
    );
    all.0.clear();
    all.1.clear();
}

static COUNTS: [[AtomicU64; 12]; 2] = [const { [const { AtomicU64::new(0) }; 12] }; 2];
/// 12-20 (step 4). The native binds with a table bound on trust, which
/// `COUNTS` also counts as native: draws, dispatches.
static TRUSTED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

impl Choice {
    pub(super) fn count(&self, compute: bool) {
        let i = match self {
            Self::Off => return,
            Self::Native(args) => {
                if args.trusted {
                    TRUSTED[usize::from(compute)].fetch_add(1, Relaxed);
                }
                0
            }
            Self::NoForm => 1,
            Self::View(ViewWhy::Outside) => 2,
            Self::View(ViewWhy::Unaligned) => 3,
            Self::View(ViewWhy::Unset) => 4,
            Self::MissingConstant => 5,
            Self::Table(TableWhy::NoHeap) => 6,
            Self::Table(TableWhy::Hole(_)) => 7,
            Self::Table(TableWhy::Stale(_)) => 8,
            Self::Memory => 9,
            // 12-20 (twins). A table holds a buffer view with no alternate view.
            Self::Table(TableWhy::NoTwin(_)) => 10,
            Self::Range => 11,
        };
        COUNTS[usize::from(compute)][i].fetch_add(1, Relaxed);
    }
}

/// 12-20. The programs with no native form so far, by the converter's reason:
/// how many programs and the first one (its hash, to look at). A program is
/// counted once, where its form is first asked for.
static REFUSED: std::sync::Mutex<std::collections::BTreeMap<String, (u64, String)>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

pub(crate) fn form_refused(hash: &str, why: &str) {
    // The converter's text begins with the code offset, which differs by program.
    let why = why.split_once(": ").map_or(why, |(_, rest)| rest);
    let mut all = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    let entry = all.entry(why.to_owned()).or_insert_with(|| (0, hash.to_owned()));
    entry.0 += 1;
    if entry.0 == 1 {
        tracing::info!(shader = %hash, "native binding: a program has no native form, {why}");
    }
}

/// The reasons so far, most programs first, as one line of text.
pub(crate) fn refused_line() -> String {
    let all = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    let mut rows: Vec<_> = all.iter().map(|(why, (n, _))| (*n, why.as_str())).collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    rows.iter().map(|(n, why)| format!("{why} {n}")).collect::<Vec<_>>().join("; ")
}

/// 12-20. Count each bind once, including one per indirect command.
pub(crate) fn frame(frame: u64) {
    if !enabled() {
        return;
    }
    // 12-20 (retry). Views left outside native memory, made again if that
    // memory grew (one load when it did not).
    native::retry_tick();
    // 12-20 (ringtwins). Every 300 frames: the twin regions' use and high-water.
    native::twin_line(frame);
    // 12-20 (retry). Every 300 frames: the retry's counts, zero or not, or that it is off.
    native::retry_line(frame);
    bound_line(frame);
    // `LARP_NATIVE_DEFER=1`: what the stream made of the fills and the binds.
    crate::nativedefer::line(frame);
    if frame % 300 == 0 {
        let n = WRITES_DECLARED.swap(0, Relaxed);
        let judged = native::JUDGED_HITS.swap(0, Relaxed);
        tracing::info!(
            "native binding frame {frame}, unordered buffer ranges native programs write, declared as the old binder does \
             (no refresh over them, copied back): {n} in 300 frames; table checks answered from the judged tables \
             (LARP_NATIVE_JUDGED): {judged}"
        );
    }
    // 12-20 (step 4). The tables read by a computed index that were bound on trust.
    let trusted = TRUSTED.each_ref().map(|c| c.swap(0, Relaxed));
    let (holes, dropped) = native::take_trust();
    if trusted != [0; 2] {
        tracing::info!(
            "native binding frame {frame}, unbounded table reads, trusted: {} draws, {} dispatches; \
             in their heaps {holes} slots the title wrote that are not native (read as null) and {dropped} native \
             slots dropped this frame",
            trusted[0],
            trusted[1]
        );
    }
    for (kind, counts) in ["draws", "dispatches"].into_iter().zip(&COUNTS) {
        let counts = counts.each_ref().map(|c| c.swap(0, Relaxed));
        let total: u64 = counts.iter().sum();
        if total != 0 {
            let [bound, missing, outside, unaligned, unset, constants, no_heap, hole, stale, memory, twin_missing, range] =
                counts;
            let share = 100.0 * bound as f64 / total as f64;
            tracing::info!(
                "native binding frame {frame}, {kind} {bound}/{total} ({share:.1}%), \
                 fallback by reason, program form missing {missing}, root outside native memory {outside}, \
                 root unaligned {unaligned}, root unset or wrong kind {unset}, constant missing {constants}, \
                 table NoHeap {no_heap}, Hole {hole}, Stale {stale}, twin missing {twin_missing}, memory window missing {memory}, \
                 outside the bisect range {range}"
            );
        }
    }
    // 12-20 (ringtwins). The Holes and the missing twins above, split by main-heap or
    // ring table and by view kind (draws and dispatches together).
    if let Some(split) = native::fallback_split() {
        tracing::info!("native binding frame {frame}, table fallbacks by heap and view: {split}");
    }
    // 12-20. Said every 1000th frame, the frames that line up with the counts above.
    if frame % 1000 == 0 {
        let line = refused_line();
        if !line.is_empty() {
            tracing::info!("native binding frame {frame}, programs without a native form by reason: {line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(slot: u8, index: u32, count: u32, kind: u32) -> UserData {
        UserData { slot, index, root: RootType::Other(kind), dword: count }
    }

    #[test]
    fn native_inspection_stays_inside_a_checked_view_table() {
        let roots = [Root::Table(0x1000), Root::Table(0x5000)];
        let users = [table(0, 2, 102, USER_NATIVE_VIEWS), table(1, 4, 9, USER_NATIVE_VIEWS)];
        assert_eq!(fixed_handle(&roots, &users, 0, 101), Some(0x1000 + 101 * 32));
        assert_eq!(fixed_handle(&roots, &users, 1, 8), Some(0x5100));
        assert_eq!(fixed_handle(&roots, &users, 1, 9), None);
        assert_eq!(fixed_handle(&roots, &users, 0, larp_shader::emit::EVERY_ENTRY), None);
        for kind in [USER_NATIVE_VIEWS_ANY, USER_NATIVE_SAMPLERS, USER_NATIVE_HEAP_ROOT] {
            assert_eq!(fixed_handle(&roots, &[table(1, 4, 9, kind)], 1, 0), None);
        }
    }

    // 12-20 (bisect). The range is on the top 16 bits of every stage's hash.
    #[test]
    fn bind_range_checks_the_top_sixteen_bits_of_every_stage() {
        assert_eq!(parse_range("1000-2fff"), Some((0x1000, 0x2fff)));
        assert_eq!(parse_range("0x10-FF"), Some((0x10, 0xff)));
        assert_eq!(parse_range("10000-20000"), None);
        assert_eq!(parse_range("nonsense"), None);
        let (a, b) = ("2f03a2df10503cef", "9991e29feaa26e3e");
        assert!(in_range(None, [a, b]));
        assert!(in_range(Some((0x2f03, 0x2f03)), [a]));
        assert!(!in_range(Some((0x2f04, 0x9fff)), [a]));
        assert!(in_range(Some((0x2000, 0x9fff)), [a, b]));
        assert!(!in_range(Some((0x2000, 0x8fff)), [a, b]));
        assert!(!in_range(Some((0, 0xffff)), ["zz"]));
    }

    #[test]
    fn native_bind_sets_slot_indices_across_stages_and_heap_types() {
        let views = [table(1, 2, 5, USER_NATIVE_VIEWS)];
        let samplers = [table(0, 1, 3, USER_NATIVE_SAMPLERS)];
        let stages = [(4, views.as_slice()), (4, samplers.as_slice())];
        let roots = [Root::Table(10), Root::Table(20)];
        let choice = decide(stages, [], &roots, &[], 0, |handle, count, sampler| {
            match (handle, count, sampler) {
                (20, 5, false) => Ok(37),
                (10, 3, true) => Ok(9),
                _ => panic!("wrong heap or span"),
            }
        }, window, || None);
        let Choice::Native(args) = choice else { panic!("both tables are current") };
        assert_eq!(args.words[..8], [0, 0, 37, 0, 0, 9, 0, 0]);
    }

    #[test]
    fn native_bind_refuses_the_whole_draw_on_the_last_table() {
        let users = [table(0, 0, 1, USER_NATIVE_VIEWS), table(1, 1, 4, USER_NATIVE_SAMPLERS)];
        let roots = [Root::Table(10), Root::Table(20)];
        for why in [TableWhy::NoHeap, TableWhy::Hole(2), TableWhy::Stale(3)] {
            let stages = [(4, users.as_slice())];
            let result = decide(stages, [], &roots, &[], 0, |_, _, sampler| {
                if sampler { Err(why) } else { Ok(0) }
            }, window, || None);
            assert_eq!(result, Choice::Table(why));
        }
    }

    // 12-20 (step 4). Tables read by a computed index: no span is asked, the
    // heaps' own words come as the clamp's limits, and the draw says it trusted.
    #[test]
    fn native_bind_binds_a_computed_index_table_on_trust_with_the_heaps_clamp_words() {
        let users = [
            table(0, 0, 3, USER_NATIVE_VIEWS),
            table(0, 1, 1, USER_NATIVE_VIEWS_ANY),
            table(1, 2, 1, USER_NATIVE_SAMPLERS_ANY),
            table(0, 3, 0, USER_NATIVE_HEAP),
            table(0, 4, 1, USER_NATIVE_HEAP),
            table(0, 5, 2, USER_NATIVE_HEAP),
        ];
        let roots = [Root::Table(10), Root::Table(20)];
        let mut asked = Vec::new();
        let choice = decide_with([(6, users.as_slice())], [], &roots, &[], 0, |handle, count, sampler| {
            asked.push((handle, count, sampler));
            Ok(handle as u32 + 100)
        }, window, || None, |dword| Some(1000 + dword), |_, _| None);
        let Choice::Native(args) = choice else { panic!("every word is known") };
        assert_eq!(args.words[..6], [110, 110, 120, 1000, 1001, 1002]);
        assert!(args.trusted);
        assert_eq!(asked, [(10, 3, false), (10, NO_SPAN, false), (20, NO_SPAN, true)]);

        // Reads at fixed places alone are checked, and not trusted.
        let fixed = [table(0, 0, 3, USER_NATIVE_VIEWS)];
        let choice = decide_with([(1, fixed.as_slice())], [], &roots, &[], 0, |_, _, _| Ok(5), window, || None, |_| None, |_, _| None);
        let Choice::Native(args) = choice else { panic!("a checked table") };
        assert!(!args.trusted);

        // A heap with no clamp words (the switch is off, or no such heap is bound): no native form.
        let heap = [table(0, 0, 0, USER_NATIVE_HEAP)];
        let choice = decide_with([(1, heap.as_slice())], [], &roots, &[], 0, |_, _, _| Ok(5), window, || None, |_| None, |_, _| None);
        assert_eq!(choice, Choice::NoForm);
        // A heap that refuses a table on trust (not shader-visible, or switch off): that table's reason.
        let any = [table(0, 0, 1, USER_NATIVE_VIEWS_ANY)];
        let choice = decide_with([(1, any.as_slice())], [], &roots, &[], 0, |_, count, _| {
            if count == NO_SPAN { Err(TableWhy::NoHeap) } else { Ok(1) }
        }, window, || None, |_| None, |_, _| None);
        assert_eq!(choice, Choice::Table(TableWhy::NoHeap));
    }

    // 12-20 (twins). A program that reads alternate views (it asks for word 1
    // of the heap) is refused a view table that holds a buffer view with no
    // alternate view: at its offset for a table with a span, by count for one
    // read by a computed index. A program that does not is not asked.
    #[test]
    fn native_bind_refuses_a_table_with_a_buffer_view_that_has_no_alternate_view() {
        let roots = [Root::Table(10), Root::Table(20)];
        let mut asked = Vec::new();
        let mut run = |users: &[UserData], gap: Option<TableWhy>| {
            asked.clear();
            let choice = decide_with([(6, users)], [], &roots, &[], 0, |_, _, _| Ok(5), window, || None, |dword| Some(100 + dword), |handle, span| {
                asked.push((handle, span));
                gap
            });
            (choice, asked.clone())
        };
        let reads = [table(0, 0, 3, USER_NATIVE_VIEWS), table(0, 1, 1, USER_NATIVE_HEAP), table(1, 2, 2, USER_NATIVE_SAMPLERS)];
        // With a gap at offset 2 of the span: the draw is refused, the sampler table is not asked.
        let (choice, asked) = run(&reads, Some(TableWhy::NoTwin(2)));
        assert_eq!(choice, Choice::Table(TableWhy::NoTwin(2)));
        assert_eq!(asked, [(10, 3)]);
        // No gap: bound, with the view table asked for its span.
        let (choice, asked) = run(&reads, None);
        assert!(matches!(choice, Choice::Native(_)));
        assert_eq!(asked, [(10, 3)]);
        // A table read by a computed index asks for the whole heap.
        let any = [table(0, 0, 1, USER_NATIVE_VIEWS_ANY), table(0, 1, 1, USER_NATIVE_HEAP)];
        let (choice, asked) = run(&any, Some(TableWhy::NoTwin(7)));
        assert_eq!((choice, asked), (Choice::Table(TableWhy::NoTwin(7)), vec![(10, NO_SPAN)]));
        // No word 1, no alternate views read: nothing is asked.
        let plain = [table(0, 0, 3, USER_NATIVE_VIEWS), table(0, 1, 0, USER_NATIVE_HEAP)];
        let (choice, asked) = run(&plain, Some(TableWhy::NoTwin(2)));
        assert!(matches!(choice, Choice::Native(_)));
        assert!(asked.is_empty());
    }

    // 12-20 (n5e). A heap root read: the draw is bound on trust with the heap's
    // clamp words and gives the shader 0 for the heap's base; no table is asked.
    #[test]
    fn native_bind_binds_a_heap_root_read_on_trust_with_the_heaps_clamp_words() {
        let roots = [Root::Table(10)];
        let users = [table(0, 0, 0, USER_NATIVE_HEAP_ROOT), table(0, 1, 0, USER_NATIVE_HEAP)];
        let no_lookup = |_, _, _| panic!("a heap root has no table to look up");
        let choice = decide_with([(2, users.as_slice())], [], &roots, &[], 0, no_lookup, window, || None, |dword| Some(500 + dword), |_, _| None);
        let Choice::Native(args) = choice else { panic!("a bound view heap is enough") };
        assert_eq!(args.words[..2], [0, 500]);
        assert!(args.trusted);
        // With no clamp words (the heap is not bound, or not native): no native form.
        let choice = decide_with([(2, users.as_slice())], [], &roots, &[], 0, no_lookup, window, || None, |_| None, |_, _| None);
        assert_eq!(choice, Choice::NoForm);
        // A program that reads alternate views is refused a heap with a buffer view that has none, and the
        // question is asked of the bound view heap (handle 0), not of a table.
        let twin = [table(0, 0, 0, USER_NATIVE_HEAP_ROOT), table(0, 1, 1, USER_NATIVE_HEAP)];
        let mut asked = Vec::new();
        let choice = decide_with([(2, twin.as_slice())], [], &roots, &[], 0, no_lookup, window, || None, |dword| Some(dword), |handle, span| {
            asked.push((handle, span));
            Some(TableWhy::NoTwin(3))
        });
        assert_eq!(choice, Choice::Table(TableWhy::NoTwin(3)));
        assert_eq!(asked, [(0, NO_SPAN)]);
        // The sampler heap's word (dword 1) asks nothing about views.
        let samplers = [table(0, 0, 1, USER_NATIVE_HEAP_ROOT), table(0, 1, 2, USER_NATIVE_HEAP), table(0, 2, 1, USER_NATIVE_HEAP)];
        asked.clear();
        let choice = decide_with([(3, samplers.as_slice())], [], &roots, &[], 0, no_lookup, window, || None, |dword| Some(dword), |handle, span| {
            asked.push((handle, span));
            None
        });
        assert!(matches!(choice, Choice::Native(_)));
        assert!(asked.is_empty());
        // A word past the second is not the host's.
        let odd = [table(0, 0, 2, USER_NATIVE_HEAP_ROOT)];
        let choice = decide_with([(1, odd.as_slice())], [], &roots, &[], 0, no_lookup, window, || None, |dword| Some(dword), |_, _| None);
        assert_eq!(choice, Choice::NoForm);
    }

    // 12-20 (n5e). A table's base read as a number is the title's own address of the table.
    #[test]
    fn native_bind_gives_a_table_base_read_as_a_number_as_the_titles_address() {
        let handle = 0x0000_0012_7400_0060u64;
        let roots = [Root::Table(handle)];
        let users = [
            UserData { slot: 0, index: 0, root: RootType::Table, dword: 0 },
            UserData { slot: 0, index: 1, root: RootType::Table, dword: 1 },
        ];
        let no_lookup = |_, _, _| panic!("no table is looked up for a number");
        let choice = decide([(2, users.as_slice())], [], &roots, &[], 0, no_lookup, window, || None);
        let Choice::Native(args) = choice else { panic!("a table root is enough") };
        assert_eq!(args.words[..2], [0x7400_0060, 0x12]);
        assert!(!args.trusted);
        // A table root the title did not set: no native form for the heap's sake.
        let choice = decide([(2, users.as_slice())], [], &[], &[], 0, no_lookup, window, || None);
        assert_eq!(choice, Choice::Table(TableWhy::NoHeap));
    }

    #[test]
    fn native_bind_needs_a_form_and_all_table_roots() {
        let users = [table(0, 0, 1, USER_NATIVE_VIEWS)];
        let stages = [(4, users.as_slice())];
        let no_lookup = |_, _, _| panic!("no lookup");
        assert_eq!(decide([], [], &[], &[], 0, no_lookup, window, || None), Choice::NoForm);
        assert_eq!(decide(stages, [], &[], &[], 0, no_lookup, window, || None), Choice::Table(TableWhy::NoHeap));
    }

    #[test]
    fn native_bind_refuses_bad_root_words_and_preserves_host_constants() {
        let mut users = [
            table(0, 0, 2, USER_NATIVE_VIEWS),
            table(0, 1, 0, USER_QUAD_MASK),
            table(0, 2, 0, USER_GROUP_BASE),
            table(0, 3, 0, USER_ZERO),
        ];
        let choose = |users: &[UserData], n| {
            decide([(n, users)], [], &[Root::Table(1)], &[], 7, |_, _, _| Ok(19), window, || None)
        };
        let Choice::Native(args) = choose(&users, 4) else { panic!("valid host words") };
        assert_eq!(args.words[..4], [19, 7, 0, 0]);
        assert_eq!(choose(&users, 3), Choice::NoForm);
        assert_eq!(choose(&users, ROOT_SIGNATURE_DWORDS + 1), Choice::NoForm);
        users[0].dword = 0;
        assert_eq!(choose(&users, 4), Choice::NoForm);
        users[0].root = RootType::Constants;
        assert_eq!(choose(&users, 4), Choice::MissingConstant);
        users[0].root = RootType::Descriptor;
        assert_eq!(choose(&users, 4), Choice::NoForm);
    }

    fn constant(slot: u8, index: u32, dword: u32) -> UserData {
        UserData { slot, index, root: RootType::Constants, dword }
    }

    #[test]
    fn native_bind_maps_root_buffers_and_constants_across_stages() {
        let vs = [constant(3, 0, 2), table(4, 1, 1, USER_NATIVE_VIEWS)];
        let ps = [constant(3, 0, 0), constant(3, 1, 2)];
        let stages = [(4, vs.as_slice()), (4, ps.as_slice())];
        let roots = [
            Root::View(256, 0), Root::View(48, 80), Root::View(32, 16),
            Root::Constants(vec![7, 8, 9]), Root::Table(1),
        ];
        let kinds = [Some(Arg::Cbv), Some(Arg::Srv), Some(Arg::Uav)];
        let views = [(Arg::Cbv, 0, 1), (Arg::Srv, 1, 2), (Arg::Uav, 2, 4), (Arg::Cbv, 0, 5)];
        let choice = decide(stages, views, &roots, &kinds, 0, |_, _, _| Ok(17), |address, bytes| {
            assert!(matches!((address, bytes), (256, 0) | (48, 80) | (32, 16)));
            Some((1 << 36) + address)
        }, || None);
        let Choice::Native(args) = choice else { panic!("all roots are native") };
        assert_eq!(args.words[..8], [9, 17, 0, 0, 7, 9, 0, 0]);
        assert_eq!(args.views.as_slice(), &[
            (Arg::Cbv, 1, (1 << 36) + 256), (Arg::Srv, 2, (1 << 36) + 48),
            (Arg::Uav, 4, (1 << 36) + 32), (Arg::Cbv, 5, (1 << 36) + 256),
        ]);
    }

    #[test]
    fn native_bind_rechecks_the_last_window_and_never_rounds_a_root_address() {
        let views = [(Arg::Cbv, 0, 0), (Arg::Uav, 1, 1)];
        let kinds = [Some(Arg::Cbv), Some(Arg::Uav)];
        let choose = |cbv, uav, last, count| {
            let roots = [Root::View(cbv, 0), Root::View(uav, 32)];
            decide([(count, &[][..])], views, &roots, &kinds, 0, |_, _, _| panic!("no tables"),
                |address, size| (address + size <= last).then_some(address), || None)
        };
        assert!(matches!(choose(256, 512, 544, 0), Choice::Native(_)));
        assert_eq!(choose(256, 512, 543, 0), Choice::View(ViewWhy::Outside));
        assert_eq!(choose(16, 512, 544, 0), Choice::View(ViewWhy::Unaligned));
        assert_eq!(choose(256, 508, 544, 0), Choice::View(ViewWhy::Unaligned));
        assert_eq!(choose(256, 0, 544, 0), Choice::View(ViewWhy::Unset));
        assert_eq!(choose(256, 512, 544, 64), Choice::NoForm);
        let wrong = [Some(Arg::Srv), Some(Arg::Uav)];
        assert_eq!(decide([], views, &[Root::View(256, 0)], &wrong, 0, |_, _, _| Ok(1), window, || None),
            Choice::View(ViewWhy::Unset));
    }

    // 12-20. The window of title memory: a view and three words, or the reason.
    #[test]
    fn native_bind_gives_a_program_the_memory_window_or_says_it_has_none() {
        let words = [
            UserData { slot: 0, index: 0, root: RootType::Other(USER_NATIVE_MEMORY), dword: 0 },
            UserData { slot: 0, index: 1, root: RootType::Other(USER_NATIVE_MEMORY), dword: 1 },
            UserData { slot: 0, index: 2, root: RootType::Other(USER_NATIVE_MEMORY), dword: 2 },
            UserData { slot: 0, index: 3, root: RootType::Other(USER_QUAD_MASK), dword: 0 },
        ];
        let views = [(Arg::Uav, SLOT_NATIVE_MEMORY, 3)];
        let no_tables = |_, _, _| panic!("no tables");
        let no_roots = |_, _| panic!("the window is not a title root");
        let start = (3u64 << 32) | 0x500e_0000;
        let choose = |window: Option<(u64, u64, u64)>| {
            decide([(4, words.as_slice())], views, &[], &[], 5, no_tables, no_roots, || window)
        };
        let Choice::Native(args) = choose(Some((1 << 36, start, 0xae0_0000))) else { panic!("a window is bound") };
        assert_eq!(args.words[..4], [0x500e_0000, 3, 0xae0_0000, 5]);
        assert_eq!(args.views.as_slice(), &[(Arg::Uav, 3, 1 << 36)]);
        // None bound, a view the card cannot take on 16 bytes, or no address at all.
        for window in [None, Some((1 << 36 | 8, start, 64)), Some((0, start, 64))] {
            assert_eq!(choose(window), Choice::Memory);
        }
        // The words alone, with no view in the signature, still need the window.
        let words_only = decide([(4, words.as_slice())], [], &[], &[], 0, no_tables, no_roots, || None);
        assert_eq!(words_only, Choice::Memory);
        // A word past the window's three is not the converter's.
        let odd = [UserData { slot: 0, index: 0, root: RootType::Other(USER_NATIVE_MEMORY), dword: 3 }];
        let odd = decide([(4, odd.as_slice())], [], &[], &[], 0, no_tables, no_roots, || Some((16, 0, 64)));
        assert_eq!(odd, Choice::NoForm);
    }

    #[test]
    fn native_bind_counts_each_refused_program_once_by_the_converters_words() {
        form_refused("aa", "GFX10 code at 0x10: a thing is not supported");
        form_refused("bb", "GFX10 code at 0x99: a thing is not supported");
        form_refused("cc", "malformed shader: another");
        let line = refused_line();
        assert!(line.contains("a thing is not supported 2"), "{line}");
        assert!(line.contains("another 1"), "{line}");
    }

    #[test]
    fn native_bind_partial_constants_skip_other_slots_and_table_bases() {
        let users = [
            constant(2, 0, 0), constant(2, 1, 3), constant(2, 2, 4),
            table(1, 3, 1, USER_NATIVE_VIEWS), constant(2, 4, 2), constant(0, 5, 2), constant(2, 6, 5),
        ];
        let mut writes = Vec::new();
        constant_writes(&users, 2, 2, &[20, 30, 40], |at, src| writes.push((at, src.to_vec())));
        assert_eq!(writes, [(1, vec![30, 40]), (4, vec![20])]);
        let mut state = Box::<State>::default();
        state.set_constants(false, 2, &[10, 11, 12], 0);
        state.set_constants(false, 2, &[20], 2);
        state.set_constants(true, 2, &[90], 0);
        let only = [constant(2, 0, 2), constant(2, 1, 0)];
        let choose = |compute| decide([(4, only.as_slice())], [], state.roots_ref(compute), &[], 0,
            |_, _, _| panic!("no tables"), window, || None);
        let Choice::Native(args) = choose(false) else { panic!("constants alone are native") };
        assert_eq!(args.words[..4], [20, 10, 0, 0]);
        assert_eq!(choose(true), Choice::MissingConstant);
    }
}
