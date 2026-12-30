//! Dense raw-pool fills. The thread owns all source cells until the single
//! synchronous D3D12 copy returns. A collision with an earlier source in the
//! same fill uses a spare cell, never overwrites a gathered handle.
use std::cell::RefCell;

use smallvec::SmallVec;

use super::*;
use super::super::{CONSTANT, KIND_SHIFT, ended_count, payload, setnames, view_at};
use tables::{Dependency, MAX, NonPersistent, Record, RootKeys};

type Cpu = D3D12_CPU_DESCRIPTOR_HANDLE;
type Dependencies = SmallVec<[Dependency; 8]>;

// Remember the first disqualifying slot. A probe is counted once even
// when several entries would independently prevent publication.
#[derive(Default)]
struct Persistence {
    deps: Dependencies,
    reason: Option<NonPersistent>,
}

impl Persistence {
    // The first soft reason stays; a reason that aborts the whole fill
    // replaces it, so an aborted probe is always counted under its abort cause.
    fn reject(&mut self, why: NonPersistent) {
        if why.aborts() {
            self.reason = Some(why);
        } else {
            self.reason.get_or_insert(why);
        }
    }
}

// The probe cannot be prepared. Name the cause, then fail the whole fill.
fn abandon(persistence: &mut Option<Persistence>, why: NonPersistent) -> Option<Prepared> {
    if let Some(p) = persistence {
        p.reject(why);
    }
    None
}

// Why the cache has no key for a view that `NativeHeap::probe` refused.
fn unkeyed(what: &What) -> NonPersistent {
    match what {
        What::Shader(View::Shader(resource, _)) if crate::resource::host_existing(*resource as This).is_none() => {
            NonPersistent::NoHostCopy
        }
        What::Unordered(View::Unordered(resource, ..)) => {
            let this = *resource as This;
            if crate::resource::twin_resource(this).is_some() || crate::resource::twin_plane_resource(this).is_some() {
                NonPersistent::DepthTwin
            } else if crate::resource::host_existing(this).is_none() {
                NonPersistent::NoHostCopy
            } else {
                NonPersistent::Unkeyed
            }
        }
        What::Buffer(View::Placed(_, resource, _)) if resource[0] != 1 => NonPersistent::PlacedBuffer,
        _ => NonPersistent::Unkeyed,
    }
}

const CELLS: usize = 32_768;
const DECODES: usize = 4096;
const TYPE: D3D12_DESCRIPTOR_HEAP_TYPE = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static HITS: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicU64 = AtomicU64::new(0);
static UNCACHED: AtomicU64 = AtomicU64::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static ROOT_SLOTS: AtomicU64 = AtomicU64::new(0);

pub(super) fn report(frames: f64) {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    tracing::info!(
        "native fill batches per frame: {:.1} source hits, {:.1} built, {:.1} uncached, {:.1} D3D copies, {:.1} identical slots skipped",
        per(&HITS), per(&MADE), per(&UNCACHED), per(&CALLS), per(&SKIPPED)
    );
    if native_cbv_root() {
        tracing::info!("native fill batches per frame: {:.1} root CBV slots omitted", per(&ROOT_SLOTS));
    }
}

// Canonicalize before *both* hashing and byte comparison. A valid zero
// CBV is a constant too, so this cannot alias an empty or malformed record.
const ROOT_RECORD: Record = [VIEW_TAG, 0, CONSTANT << KIND_SHIFT, 0, 0, 0, 0, 0];

fn separate_roots(records: &mut [Record], mut indexed: impl FnMut(u32, u32) -> Option<View>) -> RootKeys {
    let mut roots = RootKeys::default();
    for (k, record) in records.iter_mut().enumerate() {
        let [tag, i, generation, ..] = *record;
        if tag != VIEW_TAG {
            continue;
        }
        let kind = generation >> KIND_SHIFT;
        if kind == CONSTANT || (kind == 0 && generation != 0 && matches!(indexed(i, generation), Some(View::Constant(..)))) {
            roots.push(k, u64::from(generation) << 32 | u64::from(i));
            *record = ROOT_RECORD;
        }
    }
    roots
}

struct Cell {
    key: ViewKey,
    words: Words,
    id: u64,
    used: u64,
}

struct Sources {
    _heap: ID3D12DescriptorHeap,
    cpu: usize,
    step: usize,
    cells: Box<[Option<Cell>]>,
    // A release invalidates this small local decode cache. Only list entries
    // need one. Inline records decode directly, including temporary set names.
    views: Box<[Option<(u64, u64, View)>]>,
    batch: u64,
    hits: u64,
    made: u64,
    uncached: u64,
}

struct Prepared {
    slot: Slot<ID3D12Resource>,
    words: Words,
    // None for a root CBV. No D3D source descriptor exists at this position.
    src: Option<Cpu>,
    id: u64,
}

#[derive(Default)]
struct Work {
    records: Vec<Record>,
    run: Vec<Prepared>,
    sources: OnceLock<Option<Sources>>,
}

thread_local! {
    static WORK: RefCell<Work> = RefCell::new(Work::default());
}

fn cache_cell(old: Option<&Cell>, key: &ViewKey, batch: u64) -> (bool, bool) {
    let hit = old.is_some_and(|cell| cell.key == *key);
    let spare = !hit && old.is_some_and(|cell| cell.used == batch);
    (hit, spare)
}

impl Sources {
    fn new(device: &ID3D12Device) -> Option<Self> {
        // SAFETY: CPU-only view heap. The final MAX slots are one spare for
        // each possible source of a fill.
        let heap: ID3D12DescriptorHeap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: TYPE,
                NumDescriptors: CELLS as u32 + MAX,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            })
        }.ok()?;
        // SAFETY: a live heap of the type queried.
        let (cpu, step) = unsafe {
            (heap.GetCPUDescriptorHandleForHeapStart().ptr, device.GetDescriptorHandleIncrementSize(TYPE) as usize)
        };
        Some(Self {
            _heap: heap, cpu, step,
            cells: (0..CELLS).map(|_| None).collect(),
            views: (0..DECODES).map(|_| None).collect(),
            batch: 0,
            hits: 0,
            made: 0,
            uncached: 0,
        })
    }

    fn count_batch(&mut self) {
        for (local, total) in [
            (&mut self.hits, &HITS), (&mut self.made, &MADE), (&mut self.uncached, &UNCACHED),
        ] {
            if *local != 0 {
                total.fetch_add(std::mem::take(local), Relaxed);
            }
        }
    }

    fn decode(&mut self, i: u32, generation: u32) -> Option<View> {
        if generation >> KIND_SHIFT != 0 {
            return view_at(i, generation);
        }
        let key = u64::from(generation) << 32 | u64::from(i);
        let at = i as usize % DECODES;
        let before = ended_count();
        if let Some((k, stamp, view)) = &self.views[at] && (*k, *stamp) == (key, before) {
            return Some(view.clone());
        }
        // A release advances ended_count while holding VIEWS, before it
        // removes the shared decode. Only VIEWS can seed this TLS epoch
        // without a window for tagging the old decode with the new count.
        let view = view_at(i, generation)?;
        self.views[at] = Some((key, before, view.clone()));
        Some(view)
    }

    fn prepare(
        &mut self, device: &ID3D12Device, heap: &NativeHeap, side: &Side, first: u32,
        k: usize, record: &Record, root: Option<u64>, persistence: &mut Option<Persistence>,
    ) -> Option<Prepared> {
        if let Some(key) = root {
            let Some(view @ View::Constant(..)) = self.decode(key as u32, (key >> 32) as u32) else {
                return abandon(persistence, NonPersistent::Undecodable);
            };
            return Some(Prepared {
                slot: Slot { key, what: What::Buffer(view), cbv_word: 0, keep: None },
                words: Words { cbv: 0, rem: 0, meta: 0 }, src: None, id: 0,
            });
        }
        let [tag, i, generation, ..] = *record;
        let key = u64::from(generation) << 32 | u64::from(i);
        if tag != VIEW_TAG || key == 0 {
            return abandon(persistence, NonPersistent::EmptyRecord);
        }
        let Some(view) = self.decode(i, generation) else {
            return abandon(persistence, NonPersistent::Undecodable);
        };
        if let Some(p) = persistence.as_mut().filter(|p| p.reason.is_none()) {
            if generation >> KIND_SHIFT == 0 {
                p.deps.push(Dependency::View(i));
            }
            if let Some(texture) = Dependency::texture(&view) {
                p.deps.push(texture);
            } else if matches!(&view, View::Placed(false, resource, _) if resource[0] != 1) {
                // Unknown or overflowing footprints cannot be watched safely.
                p.reject(NonPersistent::Unwatchable);
            }
            if setnames::is_name(generation, payload(i, generation)) {
                p.reject(NonPersistent::Temporary);
            } else if matches!(view, View::Constant(..)) {
                p.reject(NonPersistent::Constant);
            } else if matches!(view, View::Unordered(_, 1.., _)) {
                p.reject(NonPersistent::Counted);
            }
        }
        let Ok(what) = resolve(&view) else {
            return abandon(persistence, NonPersistent::Unresolved);
        };
        // A list entry can stay the same across a host texture replacement.
        // Also cover a placed view resolved to a texture object.
        if let Some(p) = persistence.as_mut().filter(|p| p.reason.is_none())
            && let Some(object) = Dependency::object(&what)
        {
            p.deps.push(object);
        }
        if matches!(what, What::Sampler(_) | What::Rtv(_) | What::Dsv(_)) {
            return abandon(persistence, NonPersistent::WrongKind);
        }
        let index = first + k as u32;
        let mut raw = None;
        let mut constant = None;
        let mut probe = if let What::Buffer(view @ View::Constant(address, size)) = &what {
            if *address == 0 || *size == 0 {
                None
            } else {
                let allow_raw = native_raw_cbv();
                let Some((copy, fits)) = constant_copy(*address, *size, allow_raw) else {
                    return abandon(persistence, NonPersistent::BuildFailed);
                };
                let Some(probe) = constant_probe(0, view, copy.id(), allow_raw, fits) else {
                    return abandon(persistence, NonPersistent::BuildFailed);
                };
                constant = Some((*address, *size, allow_raw, copy, fits));
                Some(probe)
            }
        } else if let What::Buffer(view) = &what {
            let Ok((uav, base, element_first, count, element, kind)) = buffer_details(view) else {
                return abandon(persistence, NonPersistent::BuildFailed);
            };
            let Ok((copy, start)) = in_extent(base, element_first, count, element) else {
                return abandon(persistence, NonPersistent::BuildFailed);
            };
            // Outside the fed heap, an object can enter/leave its class or
            // have an open CPU lock. Re-probe those views on every fill.
            if let Some(p) = persistence && crate::nativemem::fed_on() && !copy.fed() {
                p.reject(NonPersistent::OutsideFed);
            }
            let id = copy.id();
            let flags = if let Some(kind) = kind {
                raw = Some((uav, copy, start, u64::from(count) * element, kind, element));
                viewcache::FLAG_RAW_PRIMARY
            } else {
                // A raw pool has no alternate staging heap.
                0
            };
            if matches!(view, View::Unordered(_, 1.., _)) {
                None
            } else {
                Some(Probe { key: ViewKey::buffer(0, flags, [id, base], view)?, keep: None })
            }
        } else {
            heap.probe(side, index, &what, None)
        };
        if probe.is_none() && !matches!(what, What::Shader(View::Placed(false, ..))) {
            // Depth twins, counters and any other unkeyed resource.
            if let Some(p) = persistence {
                p.reject(if matches!(what, What::Buffer(View::Unordered(_, 1.., _))) {
                    NonPersistent::Counted
                } else if matches!(&what, What::Buffer(View::Constant(a, s)) if *a == 0 || *s == 0) {
                    NonPersistent::Unkeyed
                } else {
                    unkeyed(&what)
                });
            }
        }
        let mut cell = CELLS + k;
        if let Some(probe) = &mut probe {
            let at = probe.key.hash64() as usize % CELLS;
            let (hit, spare) = cache_cell(self.cells[at].as_ref(), &probe.key, self.batch);
            if hit {
                let found = self.cells[at].as_mut()?;
                found.used = self.batch;
                if let Some(texture) = &probe.keep {
                    crate::residency::settle(texture);
                }
                self.hits += 1;
                return Some(Prepared {
                    slot: Slot { key, what, cbv_word: found.words.cbv, keep: probe.keep.take() },
                    words: found.words, id: found.id, src: Some(Cpu { ptr: self.cpu + at * self.step }),
                });
            }
            if !spare {
                cell = at;
                // A failed creation must not leave the previous tag usable.
                self.cells[cell] = None;
            }
        }
        let src = Cpu { ptr: self.cpu + cell * self.step };
        let _building = Timer::start(T_VIEW);
        let (keep, words, stable) = if let Some((uav, copy, start, bytes, kind, element)) = raw {
            let Ok(geometry) = raw_from(start, bytes, copy.host_shape().0, true) else {
                return abandon(persistence, NonPersistent::BuildFailed);
            };
            let rem = twin_from(device, uav, &copy, geometry, src);
            RAW_MADE[kind].fetch_add(1, Relaxed);
            (None, Words { cbv: 0, rem, meta: primary_meta(kind, element) }, true)
        } else if let Some((address, size, allow_raw, copy, fits)) = constant {
            let Ok(cbv) = constant_on(device, address, size, src, allow_raw, &copy, fits) else {
                return abandon(persistence, NonPersistent::BuildFailed);
            };
            (None, Words { cbv, rem: 0, meta: slot_meta(&what, cbv) }, true)
        } else {
            let Ok((keep, cbv, rem)) = heap.create(side, index, &what, None, src) else {
                return abandon(persistence, NonPersistent::BuildFailed);
            };
            let stable = probe.as_ref().is_some_and(|p| {
                heap.probe(side, index, &what, None).is_some_and(|again| again.key == p.key)
            });
            (keep, Words { cbv, rem: rem.unwrap_or(0), meta: slot_meta(&what, cbv) }, stable)
        };
        let id = if cell < CELLS && stable {
            let id = NEXT_ID.fetch_add(1, Relaxed);
            self.cells[cell] = Some(Cell { key: probe?.key, words, id, used: self.batch });
            self.made += 1;
            id
        } else {
            if probe.is_some() && !stable && let Some(p) = persistence {
                p.reject(NonPersistent::Unstable);
            }
            self.uncached += 1;
            0
        };
        Some(Prepared { slot: Slot { key, what, cbv_word: words.cbv, keep }, words, id, src: Some(src) })
    }
}

// Structured SRV/UAVs index by stride. Raw views index by byte, even
// though the D3D12 range above is expressed in dwords. Neither is typed.
pub(super) fn primary_meta(kind: usize, element: u64) -> u32 {
    if kind < 2 { element as u32 } else { 1 }
}

// One source range of length one per changed slot, destination ranges
// coalesced across changed neighbours. Both sides have exactly src.len() slots.
#[derive(Default)]
struct Plan {
    dst: SmallVec<[Cpu; 32]>,
    sizes: SmallVec<[u32; 32]>,
    src: SmallVec<[Cpu; 64]>,
    changed: u64,
}

impl Plan {
    fn push(&mut self, k: usize, dst: Cpu, src: Cpu, previous: u64, id: u64) {
        if id != 0 && previous == id {
            return;
        }
        if k > 0 && self.changed & (1 << (k - 1)) != 0 {
            *self.sizes.last_mut().unwrap() += 1;
        } else {
            self.dst.push(dst);
            self.sizes.push(1);
        }
        self.src.push(src);
        self.changed |= 1 << k;
    }

    fn copy(&self, device: &ID3D12Device) {
        if self.src.is_empty() {
            return;
        }
        let _copying = Timer::start(T_COPY);
        // SAFETY: the TLS borrow keeps all sources live and unchanged. All
        // destinations are disjoint slots of another view heap. A null
        // source size array gives every source range one descriptor.
        unsafe {
            if self.src.len() == 1 {
                device.CopyDescriptorsSimple(1, self.dst[0], self.src[0], TYPE);
            } else {
                device.CopyDescriptors(
                    self.dst.len() as u32, self.dst.as_ptr(), Some(self.sizes.as_ptr()),
                    self.src.len() as u32, self.src.as_ptr(), None, TYPE,
                );
            }
        }
        CALLS.fetch_add(1, Relaxed);
    }
}

fn visible(device: &ID3D12Device, side: &Side, first: u32, run: &mut Vec<Prepared>) -> Box<[Slot<ID3D12Resource>]> {
    let mut plan = Plan::default();
    let mut words = [0; MAX as usize];
    let mut metas = [0; MAX as usize];
    let len = run.len();
    for (k, p) in run.iter_mut().enumerate() {
        let Some(src) = p.src else {
            // Shared metadata must never retain a previous fill's address.
            p.slot.key = 0;
            p.slot.what = What::Buffer(View::Constant(0, 0));
            continue;
        };
        plan.push(k, side.cpu(first + k as u32), src, 0, p.id);
        words[k] = p.words.rem | p.words.cbv;
        metas[k] = p.words.meta;
    }
    plan.copy(device);
    side.shifts.as_ref().unwrap().set_run(first, &words[..len], &metas[..len]);
    run.drain(..).map(|p| p.slot).collect()
}

fn stage(
    device: &ID3D12Device, heap: &NativeHeap, staged: &Staged, first: u32, run: &mut Vec<Prepared>,
) {
    let place = first - heap.count;
    let len = run.len() as u32;
    let mut plan = Plan::default();
    let mut roots = 0u64;
    for (k, p) in run.iter().enumerate() {
        let i = place as usize + k;
        if let Some(src) = p.src {
            plan.push(k, staged.cpu(i as u32), src, staged.view_ids[i].load(Relaxed), p.id);
        } else {
            roots |= 1 << k;
        }
    }
    plan.copy(device);
    let skipped = u64::from(len - roots.count_ones()) - plan.src.len() as u64;
    if skipped != 0 {
        SKIPPED.fetch_add(skipped, Relaxed);
        COUNTS.spot(Spot::FillSkipped, skipped);
    }
    // The title serializes writers of the same table. One stamp for the
    // run, published with its words after the D3D12 copy has finished.
    // Even without a descriptor copy, retire an earlier source id, words
    // and ring stamp when a root CBV replaces a material view.
    let changed = plan.changed | roots;
    let stamp = if changed == 0 { 0 } else { STAMP.fetch_add(1, Relaxed) + 1 };
    let replaced = publish(&heap.pooled, first, run, changed, |k, p| {
        let i = place as usize + k;
        let word = if p.src.is_none() { STAGED_ROOT } else { (p.words.rem | p.words.cbv) << 4 };
        staged.shifts[i].store(word, Relaxed);
        let old = staged.metas[i].swap(p.words.meta, Relaxed);
        heap.note_meta(old, p.words.meta);
        staged.stamps[i].store(stamp, Relaxed);
        staged.view_ids[i].store(p.id, Relaxed);
    });
    COUNTS.spot(Spot::PoolReplaced, replaced);
    heap.clear_mapping(first, len);
}

// One lock per chunk. Even two records of the same cached view can have
// different keys, which the ordinary staged-table validator still needs.
fn publish(
    slots: &Slots<ID3D12Resource>, first: u32, run: &mut Vec<Prepared>, mask: u64,
    mut words: impl FnMut(usize, &Prepared),
) -> u64 {
    let mut replaced = 0;
    let mut pending = run.drain(..).enumerate().peekable();
    while let Some(&(k, _)) = pending.peek() {
        let index = first + k as u32;
        let mut chunk = slots.shard(index);
        debug_assert!(chunk.dense && chunk.cell(index).is_some());
        let end = chunk.base + CHUNK;
        let mut changed = false;
        while let Some((k, p)) = pending.next_if(|(k, _)| first + (*k as u32) < end) {
            let dest = first + k as u32;
            if mask & (1 << k) == 0 && let Some(Entry::Made(slot)) = chunk.get(&dest)
                && slot.key == p.slot.key
            {
                replaced += 1;
                continue;
            }
            if mask & (1 << k) != 0 {
                words(k, &p);
            }
            match chunk.insert(dest, Entry::Made(p.slot)) {
                Some(Entry::Hole(_)) => { slots.holes.fetch_sub(1, Relaxed); }
                Some(Entry::Made(_)) => replaced += 1,
                None => {}
            }
            changed = true;
        }
        if changed {
            slots.bump(index);
        }
    }
    replaced
}

pub(super) fn fill(heap: &NativeHeap, first: u32, table: u64, count: u32) -> bool {
    if count == 0 || count > MAX || count > heap.limit().saturating_sub(first) || heap.handle(first) != table {
        return false;
    }
    let place = first - heap.count;
    let Some(staged) = heap.staging().filter(|s| place + count <= s.slots) else { return false };
    let Some(side) = heap.side().filter(|s| s.shifts.is_some()) else { return false };
    let mappings = heap.tables.as_ref().filter(|_| tables::Cache::fits(place, count));
    let cache = mappings.filter(|c| c.size() != 0);
    let made = WORK.with_borrow_mut(|work| {
        let Work { records, run, sources } = work;
        let stamp = cache.map(tables::Cache::stamp);
        records.clear();
        records.extend((0..count).map(|k| read_record::<8>(table + u64::from(k) * 32)));
        let roots = if native_cbv_root() {
            separate_roots(records, |i, generation| match sources.get_mut() {
                Some(Some(s)) => s.decode(i, generation),
                _ => view_at(i, generation),
            })
        } else {
            RootKeys::default()
        };
        if roots.mask != 0 {
            ROOT_SLOTS.fetch_add(u64::from(roots.mask.count_ones()), Relaxed);
        }
        let hash = cache.map_or(0, |_| tables::hash(records));
        if let (Some(cache), Some(stamp)) = (cache, stamp)
            && let Some(block) = cache.find(hash, records, stamp)
        {
            cache.install_with_roots(place, block, roots);
            return true;
        }
        let Some(host) = host_device() else { return false };
        let device = &host.device;
        let _ = sources.get_or_init(|| Sources::new(device));
        let Some(Some(sources)) = sources.get_mut() else { return false };
        sources.batch += 1;
        let mut persistence = cache.map(|_| Persistence::default());
        run.clear();
        for (k, record) in records.iter().enumerate() {
            let Some(p) = sources.prepare(device, heap, side, first, k, record, roots.get(k), &mut persistence) else {
                if let (Some(cache), Some(p)) = (cache, &persistence) {
                    cache.reject(p.reason.unwrap_or(NonPersistent::Other));
                }
                sources.count_batch();
                run.clear();
                return false;
            };
            run.push(p);
        }
        sources.count_batch();
        if let (Some(cache), Some(why)) = (cache, persistence.as_ref().and_then(|p| p.reason)) {
            cache.reject(why);
        } else if let (Some(cache), Some(stamp), Some(Persistence { deps, .. })) = (cache, stamp, persistence) {
            match cache.make(hash, records, stamp, deps.into_vec(), |at| {
                visible(device, side, heap.count + heap.ring.size() + at, run)
            }) {
                Ok(block) => {
                    cache.install_with_roots(place, block, roots);
                    return true;
                }
                Err(tables::Skip::Changed) => {
                    // Re-resolve through the normal fill, never stage a
                    // snapshot invalidated while it was being prepared.
                    run.clear();
                    return false;
                }
                Err(tables::Skip::Full) => {}
            }
        }
        if fillring_enabled() && let Some(mappings) = mappings
            && let Some(block) = heap.ring.fill(crate::frame::current(), count, |at, lease| {
                tables::Block::direct(at, lease, visible(device, side, heap.count + at, run))
            })
        {
            mappings.install_with_roots(place, block, roots);
        } else {
            stage(device, heap, staged, first, run);
        }
        true
    });
    if made {
        staged.extents[place as usize].store(count, Relaxed);
        COUNTS.copies[FILL_MADE].fetch_add(u64::from(count), Relaxed);
        COUNTS.spot(Spot::PoolMade, u64::from(count));
    }
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_crosses_chunks_once_and_keeps_record_keys_on_an_id_hit() {
        let slots = Slots::range(100, 2 * CHUNK);
        let start = 100 + CHUNK - 2;
        let item = |key| Prepared {
            slot: Slot { key, what: What::Shader(View::Shader(0, None)), cbv_word: 0, keep: None },
            words: Words { cbv: 0, rem: 4, meta: 16 }, id: key, src: Some(Cpu { ptr: 0 }),
        };
        slots.leave(start, 1);
        slots.put(start + 1, item(8).slot);
        slots.put(start + 2, item(9).slot);
        let before = [slots.gens[0].load(Relaxed), slots.gens[1].load(Relaxed)];
        let mut writes = Vec::new();
        let mut run = vec![item(1), item(2), item(9), item(4)];
        let replaced = publish(&slots, start, &mut run, 0b1001, |k, _| writes.push(k));
        assert!(run.is_empty());
        assert_eq!(writes, [0, 3]);
        assert_eq!((slots.holes(), replaced), (0, 2));
        assert_eq!(slots.get(start + 1).unwrap().key, 2);
        for (i, count) in before.into_iter().enumerate() {
            assert_eq!(slots.gens[i].load(Relaxed), count + 1);
        }
        let sig = slots.span_signature(start, 4);
        let mut run = vec![item(1), item(2), item(9), item(4)];
        assert_eq!(publish(&slots, start, &mut run, 0, |_, _| panic!("unchanged")), 4);
        assert_eq!(slots.span_signature(start, 4), sig);
    }

    #[test]
    fn root_cbv_slots_are_canonical_so_tables_differing_only_in_constants_share_a_key() {
        let constant = |i| [VIEW_TAG, i, CONSTANT << KIND_SHIFT, 0, 0, 0, 0, 0];
        let texture = [VIEW_TAG, 7, 1, 0, 0, 0, 0, 0];
        let mut a = [constant(3), texture, constant(5)];
        let mut b = [constant(900), texture, constant(11)];
        let ra = separate_roots(&mut a, |_, _| None);
        let rb = separate_roots(&mut b, |_, _| None);
        assert_eq!(a, b);
        assert_eq!(tables::hash(&a), tables::hash(&b));
        assert_eq!((ra.mask, rb.mask), (0b101, 0b101));
        // Each fill keeps its own record keys, never the shared block's.
        assert_ne!(ra.get(0), rb.get(0));
        assert_eq!(ra.get(1), None);
        assert_eq!(ra.get(2).unwrap() as u32, 5);
        // A record that names a constant through the view list is a root too.
        let mut c = [[VIEW_TAG, 4, 1, 0, 0, 0, 0, 0], texture];
        let rc = separate_roots(&mut c, |i, _| (i == 4).then_some(View::Constant(0x1000, 64)));
        assert_eq!((rc.mask, c[0]), (1, ROOT_RECORD));
        assert_eq!(c[1], texture);
    }

    #[test]
    fn an_aborting_reason_replaces_a_soft_one_and_a_soft_one_never_replaces_the_first() {
        let mut p = Persistence::default();
        p.reject(NonPersistent::Constant);
        p.reject(NonPersistent::Unkeyed);
        assert_eq!(p.reason, Some(NonPersistent::Constant));
        p.reject(NonPersistent::EmptyRecord);
        assert_eq!(p.reason, Some(NonPersistent::EmptyRecord));
        p.reject(NonPersistent::Unstable);
        assert_eq!(p.reason, Some(NonPersistent::EmptyRecord));
        // An abandoned probe names its cause, and only when persistence is tracked.
        let mut tracked = Some(Persistence::default());
        assert!(abandon(&mut tracked, NonPersistent::Unresolved).is_none());
        assert_eq!(tracked.unwrap().reason, Some(NonPersistent::Unresolved));
        assert!(abandon(&mut None, NonPersistent::Unresolved).is_none());
    }

    #[test]
    fn unkeyed_views_get_a_named_reason() {
        let placed = What::Buffer(View::Placed(true, [3; 14], [0; 16]));
        assert_eq!(unkeyed(&placed), NonPersistent::PlacedBuffer);
        assert_eq!(unkeyed(&What::Buffer(View::Constant(0, 0))), NonPersistent::Unkeyed);
    }

    #[test]
    fn same_batch_collisions_leave_the_first_gathered_handle_unchanged() {
        let key = ViewKey::null(0);
        let other = ViewKey::null(1);
        let cell = Cell { key: key.clone(), words: Words { cbv: 0, rem: 4, meta: 20 }, id: 7, used: 8 };
        assert_eq!(cache_cell(Some(&cell), &key, 8), (true, false));
        assert_eq!(cache_cell(Some(&cell), &other, 8), (false, true));
        assert_eq!(cache_cell(Some(&cell), &other, 9), (false, false));
        assert_eq!(cache_cell(None, &key, 8), (false, false));
    }

    #[test]
    fn one_ranges_call_skips_only_the_same_descriptor_id() {
        let mut plan = Plan::default();
        // Same source handle after recycling, same record, different view id.
        // Id zero is uncacheable and cannot suppress a write.
        for (k, (old, id)) in [(1, 1), (2, 9), (0, 0), (5, 5), (0, 4), (2, 2)].into_iter().enumerate() {
            plan.push(k, Cpu { ptr: 100 + k }, Cpu { ptr: 500 + k }, old, id);
        }
        assert_eq!(plan.changed, 0b010110);
        assert_eq!(&plan.sizes[..], &[2, 1]);
        assert!(plan.dst.iter().map(|h| h.ptr).eq([101, 104]));
        assert!(plan.src.iter().map(|h| h.ptr).eq([501, 502, 504]));
        let mut same = Plan::default();
        same.push(0, Cpu { ptr: 17 }, Cpu { ptr: 4 }, 7, 7);
        assert!(same.src.is_empty() && same.dst.is_empty());
    }

    #[test]
    fn range_plan_covers_the_changed_slots_in_order_for_every_short_mask() {
        for mask in 0..256u64 {
            let mut p = Plan::default();
            for k in 0..8 {
                let previous = if mask & (1 << k) != 0 { 4 } else { 3 };
                p.push(k, Cpu { ptr: k }, Cpu { ptr: k + 10 }, previous, 3);
            }
            let actual = p.dst.iter().zip(&p.sizes).flat_map(|(h, &n)| h.ptr..h.ptr + n as usize);
            assert!(actual.eq(p.src.iter().map(|h| h.ptr - 10)));
            assert_eq!(p.changed, mask);
            assert_eq!(p.src.len(), mask.count_ones() as usize);
        }
    }
}
