//! Immutable tables in the visible heap. No device or resource lock is
//! held while looking for space. An address names a snapshot of a fill,
//! whereas the content index is for *future* fills of any address.
use std::collections::BTreeMap;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicBool, Ordering::{Acquire, Release}};
use std::sync::Weak;

use super::*;
use crate::host::{FastHash, FastMap};

pub(super) const MAX: u32 = 64;
const SET: u32 = 128;
const PAGE: u32 = 1024;
pub(super) const SIZE: u32 = 262_144;
pub(super) type Record = [u32; 8];

// The physical positions are part of the table layout. Keep each fill's
// actual record keys on its address mapping for descriptor copies, never
// on a shared block. A draw reads the title's records directly.
#[derive(Clone, Default)]
pub(super) struct RootKeys {
    pub(super) mask: u64,
    keys: smallvec::SmallVec<[u64; 2]>,
}

impl RootKeys {
    pub(super) fn push(&mut self, k: usize, key: u64) {
        debug_assert!(k < MAX as usize && self.mask >> k == 0);
        self.mask |= 1 << k;
        self.keys.push(key);
    }

    pub(super) fn get(&self, k: usize) -> Option<u64> {
        let bit = 1u64 << k;
        (self.mask & bit != 0).then(|| self.keys[(self.mask & (bit - 1)).count_ones() as usize])
    }
}

pub(super) fn hash(records: &[Record]) -> u64 {
    let mut h = FastHash::default().build_hasher();
    h.write_usize(records.len());
    for r in records {
        for pair in r.chunks_exact(2) {
            h.write_u64(u64::from(pair[0]) | u64::from(pair[1]) << 32);
        }
    }
    h.finish()
}

// A hit tests one validity bit, regardless of the number of dependencies.
// Indexed views end at view_ended. A placed texture follows the registry,
// including object casts, mip exchanges and changes to the visible levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Dependency {
    Texture(u64, u64),
    Object(usize),
    View(u32),
}

impl Dependency {
    pub(super) fn texture(view: &View) -> Option<Self> {
        let View::Placed(false, resource, desc) = view else { return None };
        if resource[0] == 1 {
            return None;
        }
        let start = u64::from(desc[10]) | u64::from(desc[11]) << 32;
        // A mip handle is an identity, never a byte range in title memory.
        let len = if crate::mips::is_handle(start) {
            1
        } else {
            crate::resource::placed_bytes_from(resource, crate::resource::first_mip(desc))?
        };
        (len != 0).then_some(Self::Texture(start, start.checked_add(len)?))
    }

    pub(super) fn object(what: &What) -> Option<Self> {
        match what {
            What::Shader(View::Shader(r, _)) | What::Unordered(View::Unordered(r, ..)) => Some(Self::Object(*r)),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Watchers {
    exact: BTreeMap<Dependency, FastMap<usize, Arc<AtomicBool>>>,
    // A block can watch several different ranges, including equal starts.
    ranged: super::super::stage::Ranged<(usize, u64, u64), Arc<AtomicBool>>,
}

#[derive(Default)]
struct Events {
    sequence: AtomicU64,
    watching: Mutex<Watchers>,
}

static EVENTS: OnceLock<Arc<Events>> = OnceLock::new();

impl Events {
    fn changed(&self, start: u64, end: u64) {
        if start < end {
            let map = self.watching.lock().unwrap_or_else(|e| e.into_inner());
            self.sequence.fetch_add(1, Release);
            map.ranged.meeting(start, end, |_, valid| valid.store(false, Release));
        }
    }

    fn invalidate(&self, dep: Dependency) {
        let mut map = self.watching.lock().unwrap_or_else(|e| e.into_inner());
        // Also advances for an event during construction, before registration.
        self.sequence.fetch_add(1, Release);
        if let Some(watchers) = map.exact.get_mut(&dep) {
            for (_, valid) in watchers.drain() {
                valid.store(false, Release);
            }
        }
    }

    fn watch(self: &Arc<Self>, before: u64, deps: Vec<Dependency>) -> Option<Watch> {
        let valid = Arc::new(AtomicBool::new(true));
        if deps.is_empty() {
            return Some(Watch { events: self.clone(), deps, valid });
        }
        let mut map = self.watching.lock().unwrap_or_else(|e| e.into_inner());
        if self.sequence.load(Acquire) != before {
            return None;
        }
        let id = Arc::as_ptr(&valid) as usize;
        for &dep in &deps {
            if let Dependency::Texture(start, end) = dep {
                map.ranged.insert((id, start, end), valid.clone(), start, end);
            } else {
                map.exact.entry(dep).or_default().insert(id, valid.clone());
            }
        }
        Some(Watch { events: self.clone(), deps, valid })
    }
}

struct Watch {
    events: Arc<Events>,
    deps: Vec<Dependency>,
    valid: Arc<AtomicBool>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.deps.is_empty() {
            return;
        }
        let mut map = self.events.watching.lock().unwrap_or_else(|e| e.into_inner());
        let id = Arc::as_ptr(&self.valid) as usize;
        for dep in &self.deps {
            if let &Dependency::Texture(start, end) = dep {
                map.ranged.remove((id, start, end));
            } else if let Some(watchers) = map.exact.get_mut(dep) {
                watchers.remove(&id);
                if watchers.is_empty() {
                    map.exact.remove(dep);
                }
            }
        }
    }
}

pub(super) fn changed(start: u64, end: u64) {
    if let Some(events) = EVENTS.get() {
        events.changed(start, end);
    }
}

pub(super) fn ended(i: u32) {
    if let Some(events) = EVENTS.get() {
        events.invalidate(Dependency::View(i));
    }
}

pub(super) fn object_changed(resource: usize) {
    if let Some(events) = EVENTS.get() {
        events.invalidate(Dependency::Object(resource));
    }
}

#[derive(Clone, Copy)]
pub(super) struct Stamp {
    events: u64,
    memory: u64,
}

// Address mappings keep the slot information for copies and write declarations,
// even if the visible space has since been reclaimed. A weak lease never pins
// an idle block just because the title hasn't recycled its page yet.
pub(super) struct Block {
    pub(super) at: u32,
    pub(super) slots: Box<[Slot<ID3D12Resource>]>,
    pin: Weak<ring::Lease>,
    // Only a persistent block can be found by another fill.
    valid: Option<Arc<AtomicBool>>,
    memory: u64,
}

impl Block {
    pub(super) fn direct(at: u32, lease: &Arc<ring::Lease>, slots: Box<[Slot<ID3D12Resource>]>) -> Arc<Self> {
        Arc::new(Self { at, slots, pin: Arc::downgrade(lease), valid: None, memory: 0 })
    }

    fn current(&self) -> bool {
        self.valid.as_ref().is_none_or(|v| v.load(Acquire) && self.memory == crate::nativemem::generation())
    }
}

struct Resident {
    hash: u64,
    records: Box<[Record]>,
    block: Arc<Block>,
    pin: Arc<ring::Lease>,
    watch: Watch,
    used: u64,
}

impl Resident {
    fn current(&self, hash: u64, records: &[Record], stamp: Stamp) -> bool {
        self.hash == hash && self.block.memory == stamp.memory && self.watch.valid.load(Acquire)
            && self.records.as_ref() == records
    }
}

// A set is a small variable-size LRU. Each bit names a descriptor, including
// reservations still being built. A miss can never evict a pending writer.
#[derive(Default)]
struct Set {
    occupied: u128,
    clock: u64,
    entries: Vec<Resident>,
}

fn mask(len: u32) -> u128 {
    (1u128 << len) - 1
}

fn space(occupied: u128, len: u32) -> Option<u32> {
    let mut start = occupied.trailing_ones();
    while start + len <= SET {
        let busy = (occupied >> start) & mask(len);
        if busy == 0 {
            return Some(start);
        }
        start += 128 - busy.leading_zeros();
    }
    None
}

impl Set {
    fn find(&mut self, hash: u64, records: &[Record], stamp: Stamp) -> Option<Arc<Block>> {
        let entry = self.entries.iter_mut().find(|e| e.current(hash, records, stamp))?;
        self.clock += 1;
        entry.used = self.clock;
        Some(entry.block.clone())
    }

    fn reserve(&mut self, len: u32, counts: &Counts) -> Option<u32> {
        // Pinned blocks and pending writers alone may prevent a contiguous
        // allocation. Preserve the whole idle working set in that case.
        if space(self.occupied, len).is_none() {
            let mut fixed = self.occupied;
            for e in &self.entries {
                if Arc::strong_count(&e.pin) == 1 {
                    fixed &= !(mask(e.records.len() as u32) << (e.block.at % SET));
                }
            }
            space(fixed, len)?;
        }
        loop {
            if let Some(start) = space(self.occupied, len) {
                self.occupied |= mask(len) << start;
                return Some(start);
            }
            let victim = self.entries.iter().enumerate()
                .filter(|(_, e)| Arc::strong_count(&e.pin) == 1)
                .min_by_key(|(_, e)| (e.watch.valid.load(Acquire), e.used))?.0;
            let mut old = self.entries.swap_remove(victim);
            // A bind can upgrade the weak lease concurrently with eviction.
            // try_unwrap closes that race before the first descriptor is reused.
            if let Err(pin) = Arc::try_unwrap(old.pin) {
                old.pin = pin;
                self.entries.push(old);
                continue;
            }
            self.occupied &= !(mask(old.records.len() as u32) << (old.block.at % SET));
            counts.evicted.fetch_add(1, Relaxed);
        }
    }
}

#[derive(Default)]
struct Counts {
    probes: AtomicU64,
    rejected: [AtomicU64; NonPersistent::COUNT],
    hits: AtomicU64,
    hit_slots: AtomicU64,
    made: AtomicU64,
    evicted: AtomicU64,
    full: AtomicU64,
    raced: AtomicU64,
    binds: AtomicU64,
    bypassed: AtomicU64,
}

// Why a probe could not be published as a persistent block, or could not be
// prepared at all. The first four are the original reasons; the rest split what
// used to be one "other" bucket. `Other` is now only an unnamed residual: it
// should stay at zero, and a non-zero value names a path that needs a reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NonPersistent {
    Constant,
    Temporary,
    Counted,
    Other,
    /// A texture view (shader or unordered) whose title texture has no host copy yet.
    NoHostCopy,
    /// An unordered view of a depth texture, which lives on its colour twin.
    DepthTwin,
    /// A placed buffer or unordered view: no key is built for it.
    PlacedBuffer,
    /// A placed texture whose footprint cannot be watched (unknown or overflowing).
    Unwatchable,
    /// A buffer outside the fed heap: its class can change, so it is re-probed.
    OutsideFed,
    /// The key of the made view differed from the key before it was made.
    Unstable,
    /// A view that produced no key (zero-size constant, no host copy of a
    /// constant, a buffer span outside native memory, a refused key).
    Unkeyed,
    /// A record that holds no view: another tag, or a zero key (an unwritten
    /// slot inside the run). The whole fill is left to the slot-by-slot path.
    EmptyRecord,
    /// A view-list index that no longer decodes (released or stale). Whole fill.
    Undecodable,
    /// A view that does not resolve to a descriptor source. Whole fill.
    Unresolved,
    /// A sampler or target in a CBV/SRV/UAV table. Whole fill.
    WrongKind,
    /// The descriptor could not be made. Whole fill.
    BuildFailed,
}

impl NonPersistent {
    pub(super) const COUNT: usize = 16;
    // The reasons that were "other" before the split, in log order.
    const SPLIT: [(Self, &'static str); 12] = [
        (Self::NoHostCopy, "no host copy"),
        (Self::DepthTwin, "depth twin"),
        (Self::PlacedBuffer, "placed buffer"),
        (Self::Unwatchable, "unwatchable placed texture"),
        (Self::OutsideFed, "buffer outside fed heap"),
        (Self::Unstable, "key changed while made"),
        (Self::Unkeyed, "no key"),
        (Self::EmptyRecord, "empty record, whole fill"),
        (Self::Undecodable, "stale index, whole fill"),
        (Self::Unresolved, "unresolved view, whole fill"),
        (Self::WrongKind, "sampler or target, whole fill"),
        (Self::BuildFailed, "build failed, whole fill"),
    ];

    // A reason that stops the whole fill, not only publication. It replaces a
    // softer reason noted earlier in the same probe.
    pub(super) fn aborts(self) -> bool {
        matches!(
            self,
            Self::EmptyRecord | Self::Undecodable | Self::Unresolved | Self::WrongKind | Self::BuildFailed
        )
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Skip {
    Full,
    Changed,
}

pub(super) struct Cache {
    ring: u32,
    events: Arc<Events>,
    sets: Box<[Mutex<Set>]>,
    pages: Box<[Mutex<Page>]>,
    counts: Counts,
}

impl Cache {
    pub(super) fn new(ring: u32, persistent: bool) -> Self {
        let events = if persistent { EVENTS.get_or_init(Arc::default).clone() } else { Arc::default() };
        Self::with_events(events, ring, if persistent { SIZE } else { 0 })
    }

    fn with_events(events: Arc<Events>, ring: u32, size: u32) -> Self {
        Self {
            ring,
            events,
            sets: (0..size / SET).map(|_| Mutex::default()).collect(),
            pages: (0..STAGING_MAX / PAGE).map(|_| Mutex::default()).collect(),
            counts: Counts::default(),
        }
    }

    pub(super) fn size(&self) -> u32 {
        self.sets.len() as u32 * SET
    }

    pub(super) fn stamp(&self) -> Stamp {
        Stamp { events: self.events.sequence.load(Acquire), memory: crate::nativemem::generation() }
    }

    fn set(&self, hash: u64) -> (u32, std::sync::MutexGuard<'_, Set>) {
        let i = hash as usize % self.sets.len();
        (i as u32 * SET, self.sets[i].lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub(super) fn find(&self, hash: u64, records: &[Record], stamp: Stamp) -> Option<Arc<Block>> {
        self.counts.probes.fetch_add(1, Relaxed);
        let block = self.set(hash).1.find(hash, records, stamp)?;
        self.counts.hits.fetch_add(1, Relaxed);
        self.counts.hit_slots.fetch_add(records.len() as u64, Relaxed);
        Some(block)
    }

    #[cfg(test)]
    fn rejected(&self, reason: NonPersistent) -> u64 {
        self.counts.rejected[reason as usize].load(Relaxed)
    }

    pub(super) fn reject(&self, reason: NonPersistent) {
        self.counts.rejected[reason as usize].fetch_add(1, Relaxed);
    }

    // The callback writes the descriptors and both word arrays before either
    // index can name the block. Device work is outside the set lock.
    pub(super) fn make(
        &self, hash: u64, records: &[Record], stamp: Stamp, deps: Vec<Dependency>,
        write: impl FnOnce(u32) -> Box<[Slot<ID3D12Resource>]>,
    ) -> Result<Arc<Block>, Skip> {
        let len = records.len() as u32;
        debug_assert!((1..=MAX).contains(&len));
        let (base, mut set) = self.set(hash);
        let Some(local) = set.reserve(len, &self.counts) else {
            self.counts.full.fetch_add(1, Relaxed);
            return Err(Skip::Full);
        };
        drop(set);
        let Some(watch) = self.events.watch(stamp.events, deps)
            .filter(|_| stamp.memory == crate::nativemem::generation()) else {
            self.set(hash).1.occupied &= !(mask(len) << local);
            self.counts.raced.fetch_add(1, Relaxed);
            return Err(Skip::Changed);
        };
        let at = base + local;
        let pin = Arc::new(ring::Lease::new());
        let block = Arc::new(Block {
            at, slots: write(at), pin: Arc::downgrade(&pin), valid: Some(watch.valid.clone()), memory: stamp.memory,
        });
        let mut set = self.set(hash).1;
        if !block.current() {
            set.occupied &= !(mask(len) << local);
            self.counts.raced.fetch_add(1, Relaxed);
            return Err(Skip::Changed);
        }
        // A second thread can win publication while we are making it.
        if let Some(found) = set.find(hash, records, stamp) {
            set.occupied &= !(mask(len) << local);
            return Ok(found);
        }
        set.clock += 1;
        let used = set.clock;
        set.entries.push(Resident {
            hash, records: records.into(), block: block.clone(), pin, watch, used,
        });
        self.counts.made.fetch_add(1, Relaxed);
        Ok(block)
    }

    pub(super) fn fits(first: u32, len: u32) -> bool {
        len > 0 && len <= MAX && first % PAGE + len <= PAGE
    }

    fn page(&self, first: u32) -> std::sync::MutexGuard<'_, Page> {
        self.pages[(first / PAGE) as usize].lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    fn install(&self, first: u32, block: Arc<Block>) {
        self.install_with_roots(first, block, RootKeys::default());
    }

    pub(super) fn install_with_roots(&self, first: u32, block: Arc<Block>, roots: RootKeys) {
        let end = first + block.slots.len() as u32;
        let mut page = self.page(first);
        page.clear(first, end);
        page.0.insert(first, Span { end, base: first, block, roots });
    }

    pub(super) fn clear(&self, mut first: u32, len: u32) {
        let end = first.saturating_add(len).min(STAGING_MAX);
        while first < end {
            let next = end.min(first + PAGE - first % PAGE);
            self.page(first).clear(first, next);
            first = next;
        }
    }

    pub(super) fn slot(&self, index: u32) -> Option<Slot<ID3D12Resource>> {
        let page = self.page(index);
        let (_, span) = page.0.range(..=index).next_back()?;
        (index < span.end).then(|| {
            let k = (index - span.base) as usize;
            let mut slot = span.block.slots[k].clone();
            if let Some(key) = span.roots.get(k) {
                // NativeHeap::slot resolves this specific record after unlocking.
                slot.key = key;
            }
            slot
        })
    }

    /// Acquire the metadata for an entire bound range with one page lock.
    /// The list already has a lease. Drop the lock before refreshing buffers.
    pub(super) fn snapshot(&self, first: u32, len: u32) -> Option<(Arc<Block>, usize)> {
        if first >= STAGING_MAX || !Self::fits(first, len) {
            return None;
        }
        let page = self.page(first);
        let (_, span) = page.0.range(..=first).next_back()?;
        (first + len <= span.end && span.block.current() && span.block.pin.strong_count() > 0)
            .then(|| (span.block.clone(), (first - span.base) as usize))
    }

    /// None means fully staged. A mixed or retired range must take the old
    /// draw path. The CPU staging heap can still hold its previous contents.
    pub(super) fn bind(&self, first: u32, len: u32) -> Option<Result<(u32, Arc<ring::Lease>), TableWhy>> {
        let end = first + len;
        let mut at = first;
        while at < end {
            let page = self.page(at);
            if let Some((&start, span)) = page.0.range(..end).next_back()
                && span.end > at
            {
                if start <= first && end <= span.end
                    && span.block.current()
                    && let Some(pin) = span.block.pin.upgrade()
                {
                    self.counts.binds.fetch_add(1, Relaxed);
                    let base = if span.block.valid.is_some() { self.ring } else { 0 };
                    return Some(Ok((base + span.block.at + (first - span.base), pin)));
                }
                self.counts.bypassed.fetch_add(1, Relaxed);
                return Some(Err(TableWhy::NoHeap));
            }
            at += PAGE - at % PAGE;
        }
        None
    }

    pub(super) fn report(&self, frames: f64) {
        let c = &self.counts;
        let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
        tracing::info!(
            "native table cache per frame: {:.1} probes, {:.1} hits ({:.1} slots), {:.1} built, {:.1} evicted, {:.1} full, {:.1} changed during build, {:.1} direct binds, {:.1} mixed or retired binds",
            per(&c.probes), per(&c.hits), per(&c.hit_slots), per(&c.made), per(&c.evicted),
            per(&c.full), per(&c.raced), per(&c.binds), per(&c.bypassed)
        );
        tracing::info!("{}", nonpersistent_line(&c.rejected.each_ref().map(per)));
    }
}

// The first four fields keep their old meaning; "other" is now the sum of the
// named reasons after it (and an unnamed residual, which should read zero).
fn nonpersistent_line(per_frame: &[f64; NonPersistent::COUNT]) -> String {
    use std::fmt::Write as _;
    let [constant, temporary, counted, residual] = [per_frame[0], per_frame[1], per_frame[2], per_frame[3]];
    let other = per_frame[3..].iter().sum::<f64>();
    let mut line = format!(
        "native nonpersistent probes per frame: {constant:.1} constant view, {temporary:.1} temporary set name, {counted:.1} counted UAV, {other:.1} other ("
    );
    for (reason, name) in NonPersistent::SPLIT {
        let _ = write!(line, "{:.1} {name}, ", per_frame[reason as usize]);
    }
    let _ = write!(line, "{residual:.1} unnamed)");
    line
}

struct Span {
    end: u32,
    base: u32,
    block: Arc<Block>,
    roots: RootKeys,
}

#[derive(Default)]
struct Page(BTreeMap<u32, Span>);

impl Page {
    fn clear(&mut self, first: u32, end: u32) {
        while let Some((&start, span)) = self.0.range(..end).next_back() {
            if span.end <= first {
                break;
            }
            let mut span = self.0.remove(&start).unwrap();
            if span.end > end {
                self.0.insert(end, Span {
                    end: span.end, base: span.base, block: span.block.clone(), roots: span.roots.clone(),
                });
            }
            if start < first {
                span.end = first;
                self.0.insert(start, span);
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache() -> Cache {
        Cache::with_events(Arc::default(), 0, SIZE)
    }

    fn slots(len: usize) -> Box<[Slot<ID3D12Resource>]> {
        (0..len).map(|k| Slot {
            key: 10 + k as u64, what: What::Shader(View::Shader(0, None)), cbv_word: 0, keep: None,
        }).collect()
    }

    #[test]
    fn identical_bytes_at_another_address_hit_until_the_texture_is_replaced() {
        let c = cache();
        let records = [[1; 8], [2; 8]];
        let h = hash(&records);
        let address = 0x1_0000_5000u64;
        let mut desc = [0; 16];
        desc[10] = address as u32;
        desc[11] = (address >> 32) as u32;
        let resource = [3, 0, 0, 0, 64, 0, 64, 0x10001, 28, 1, 0, 1, 0, 0];
        let texture = Dependency::texture(&View::Placed(false, resource, desc)).unwrap();
        let end = address + crate::resource::placed_bytes(&resource).unwrap();
        assert_eq!(texture, Dependency::Texture(address, end));
        assert_eq!(Dependency::texture(&View::Placed(false, [1; 14], desc)), None);
        let a = c.make(h, &records, c.stamp(), vec![texture, Dependency::View(15)], |_| slots(2)).unwrap();
        c.install(5, a.clone());
        c.events.changed(0, address);
        let hit = c.find(h, &records, c.stamp()).unwrap();
        assert!(Arc::ptr_eq(&a, &hit));
        c.install(30, hit);
        let (first, list) = c.bind(5, 2).unwrap().unwrap();
        assert_eq!(c.bind(30, 1).unwrap().unwrap().0, first);
        // Same bytes, same address, different registry entry. Already
        // recorded commands keep their lease, a new fill has to miss.
        c.events.changed(end, end + 1);
        c.events.changed(address + 1, address + 1);
        assert!(c.find(h, &records, c.stamp()).is_some());
        c.events.changed(end - 1, end + 1);
        assert!(c.find(h, &records, c.stamp()).is_none());
        assert!(matches!(c.bind(5, 2), Some(Err(TableWhy::NoHeap))));
        let b = c.make(h, &records, c.stamp(), vec![texture, Dependency::View(15)], |_| slots(2)).unwrap();
        assert_ne!(b.at, first);
        assert!(Arc::ptr_eq(&list, &a.pin.upgrade().unwrap()));
        c.events.invalidate(Dependency::View(15));
        assert!(c.find(h, &records, c.stamp()).is_none());
    }

    #[test]
    fn interior_changes_hit_all_overlaps_but_mip_handles_are_singletons() {
        let events = Arc::new(Events::default());
        let mut desc = [0; 16];
        desc[11] = (crate::mips::HANDLE >> 32) as u32;
        let mip = Dependency::texture(&View::Placed(false, [3; 14], desc)).unwrap();
        assert_eq!(mip, Dependency::Texture(crate::mips::HANDLE, crate::mips::HANDLE + 1));
        let watch = |dep| events.watch(0, vec![dep]).unwrap();
        let a = watch(Dependency::Texture(20, 100));
        let b = watch(Dependency::Texture(20, 60));
        let c = watch(Dependency::Texture(30, 80));
        let m = watch(mip);
        events.changed(60, 61);
        assert!(!a.valid.load(Acquire) && !c.valid.load(Acquire));
        assert!(b.valid.load(Acquire));
        events.changed(crate::mips::HANDLE + 1, crate::mips::HANDLE + 2);
        assert!(m.valid.load(Acquire));
        events.changed(crate::mips::HANDLE, crate::mips::HANDLE + 1);
        assert!(!m.valid.load(Acquire));
    }

    #[test]
    fn replacing_a_committed_texture_invalidates_the_same_list_entry_and_bound_mapping() {
        for what in [What::Shader(View::Shader(42, None)), What::Unordered(View::Unordered(42, 0, None))] {
            let c = cache();
            let records = [[VIEW_TAG, 15, 1, 0, 0, 0, 0, 0]];
            let deps = vec![Dependency::View(15), Dependency::object(&what).unwrap()];
            let block = c.make(0, &records, c.stamp(), deps.clone(), |_| slots(1)).unwrap();
            c.install(4, block);
            let prior = c.bind(4, 1).unwrap().unwrap();
            c.events.invalidate(Dependency::Object(43));
            assert!(c.find(0, &records, c.stamp()).is_some());
            let before = c.stamp();
            c.events.invalidate(Dependency::Object(42));
            assert!(c.find(0, &records, c.stamp()).is_none());
            assert!(matches!(c.bind(4, 1), Some(Err(TableWhy::NoHeap))));
            assert!(matches!(c.make(0, &records, before, deps.clone(), |_| panic!()), Err(Skip::Changed)));
            let next = c.make(0, &records, c.stamp(), deps, |_| slots(1)).unwrap();
            assert_ne!(next.at, prior.0);
        }
    }

    #[test]
    fn the_nonpersistent_line_splits_other_into_named_reasons_that_add_up() {
        assert_eq!(NonPersistent::COUNT, 4 + NonPersistent::SPLIT.len());
        let mut seen = [false; NonPersistent::COUNT];
        for (reason, _) in NonPersistent::SPLIT {
            assert!(!std::mem::replace(&mut seen[reason as usize], true));
        }
        assert!(seen[4..].iter().all(|&s| s));
        let c = cache();
        c.reject(NonPersistent::EmptyRecord);
        c.reject(NonPersistent::EmptyRecord);
        c.reject(NonPersistent::NoHostCopy);
        assert_eq!((c.rejected(NonPersistent::EmptyRecord), c.rejected(NonPersistent::NoHostCopy)), (2, 1));
        let mut per = [0.0; NonPersistent::COUNT];
        per[NonPersistent::Constant as usize] = 5.0;
        per[NonPersistent::EmptyRecord as usize] = 3.0;
        per[NonPersistent::NoHostCopy as usize] = 2.0;
        per[NonPersistent::Other as usize] = 1.0;
        let line = nonpersistent_line(&per);
        assert!(line.starts_with("native nonpersistent probes per frame: 5.0 constant view, 0.0 temporary set name, 0.0 counted UAV, 6.0 other ("), "{line}");
        assert!(line.contains("2.0 no host copy") && line.contains("3.0 empty record, whole fill") && line.ends_with("1.0 unnamed)"), "{line}");
    }

    #[test]
    fn root_keys_follow_their_positions_after_a_mapping_is_split() {
        let c = cache();
        let block = c.make(0, &[[9; 8]; 6], c.stamp(), vec![], |_| slots(6)).unwrap();
        let mut roots = RootKeys::default();
        roots.push(1, 101);
        roots.push(4, 104);
        c.install_with_roots(20, block, roots);
        c.clear(22, 2);
        assert_eq!(c.slot(20).unwrap().key, 10);
        assert_eq!(c.slot(21).unwrap().key, 101);
        assert!(c.slot(22).is_none() && c.slot(23).is_none());
        assert_eq!(c.slot(24).unwrap().key, 104);
        assert_eq!(c.slot(25).unwrap().key, 15);
        // The last position of a full-width table still maps to its own key.
        let mut full = RootKeys::default();
        full.push(0, 7);
        full.push(63, 9);
        assert_eq!((full.get(0), full.get(63), full.get(62)), (Some(7), Some(9), None));
    }

    #[test]
    fn visible_offsets_keep_direct_and_persistent_descriptors_apart() {
        let c = Cache::with_events(Arc::default(), 128, SIZE);
        let persistent = c.make(0, &[[1; 8]; 4], c.stamp(), vec![], |_| slots(4)).unwrap();
        c.install(0, persistent);
        let generation = Arc::new(ring::Lease::new());
        c.install(8, Block::direct(20, &generation, slots(4)));
        assert_eq!(c.bind(1, 3).unwrap().unwrap().0, 129);
        assert_eq!(c.bind(9, 3).unwrap().unwrap().0, 21);
        drop(generation);
        assert!(matches!(c.bind(9, 1), Some(Err(TableWhy::NoHeap))));
        assert!(c.snapshot(9, 1).is_none());
        assert_eq!(c.bind(0, 4).unwrap().unwrap().0, 128);
    }

    #[test]
    fn key_checks_every_byte_and_count_even_on_hash_collision_and_remap() {
        let c = cache();
        let records = [[1; 8], [2; 8]];
        let h = hash(&records);
        let stamp = c.stamp();
        c.make(h, &records, stamp, vec![], |_| slots(2)).unwrap();
        for k in 0..16 {
            let mut other = records;
            other[k / 8][k % 8] ^= 1;
            assert_ne!(hash(&other), h);
            assert!(c.find(h, &other, stamp).is_none());
        }
        assert!(c.find(h, &records[..1], stamp).is_none());
        let changed = Stamp { memory: stamp.memory + 1, ..stamp };
        assert!(c.find(h, &records, changed).is_none());
    }

    #[test]
    fn invalidation_during_build_and_unpublished_reservations_cannot_hit() {
        let c = cache();
        let r = [[4; 8]];
        let h = hash(&r);
        let dep = Dependency::View(12);
        let before = c.stamp();
        c.events.invalidate(dep);
        assert!(matches!(c.make(h, &r, before, vec![dep], |_| panic!("changed")), Err(Skip::Changed)));
        assert_eq!(c.set(h).1.occupied, 0);
        let during = c.make(h, &r, c.stamp(), vec![dep], |_| {
            assert!(c.find(h, &r, c.stamp()).is_none());
            c.events.invalidate(dep);
            slots(1)
        });
        assert!(matches!(during, Err(Skip::Changed)));
        assert_eq!(c.set(h).1.occupied, 0);
        assert!(c.find(h, &r, c.stamp()).is_none());
    }

    #[test]
    fn a_live_list_prevents_reuse_and_the_least_recent_idle_block_goes_first() {
        let c = cache();
        // Force three different contents into one two-block set.
        let make = |word| c.make(0, &[[word; 8]; 64], c.stamp(), vec![], |_| slots(64));
        let a = make(1).unwrap();
        let b = make(2).unwrap();
        c.install(0, a.clone());
        c.install(64, b.clone());
        let a_list = c.bind(0, 64).unwrap().unwrap().1;
        let b_list = c.bind(64, 64).unwrap().unwrap().1;
        assert!(matches!(make(3), Err(Skip::Full)));
        drop(b_list);
        assert_eq!(make(3).unwrap().at, b.at);
        assert!(matches!(c.bind(64, 64), Some(Err(TableWhy::NoHeap))));
        assert_eq!(c.bind(0, 64).unwrap().unwrap().0, a.at);
        drop(a_list);
        assert!(c.find(0, &[[1; 8]; 64], c.stamp()).is_some());
        assert_eq!(make(4).unwrap().at, b.at);
        assert_eq!(make(5).unwrap().at, a.at);
    }

    #[test]
    fn partial_overwrite_cannot_expose_stale_staging_or_the_previous_mapping() {
        let c = cache();
        let a = c.make(0, &[[1; 8]; 6], c.stamp(), vec![], |_| slots(6)).unwrap();
        let b = c.make(0, &[[2; 8]; 2], c.stamp(), vec![], |_| slots(2)).unwrap();
        c.install(20, a.clone());
        c.install(22, b.clone());
        assert_eq!(c.bind(20, 2).unwrap().unwrap().0, a.at);
        assert_eq!(c.bind(22, 2).unwrap().unwrap().0, b.at);
        assert_eq!(c.bind(24, 2).unwrap().unwrap().0, a.at + 4);
        assert_eq!(c.slot(25).unwrap().key, 15);
        let (block, start) = c.snapshot(24, 2).unwrap();
        assert_eq!(block.slots[start].key, 14);
        assert!(c.snapshot(20, 6).is_none());
        assert!(matches!(c.bind(20, 6), Some(Err(TableWhy::NoHeap))));
        c.clear(21, 4);
        assert!(c.bind(21, 4).is_none());
        assert!(matches!(c.bind(21, 5), Some(Err(TableWhy::NoHeap))));
        c.clear(0, PAGE * 2);
        assert!(c.bind(20, 6).is_none());
        assert!(!Cache::fits(PAGE - 1, 2));
        assert!(Cache::fits(PAGE - 1, 1));
    }

    #[test]
    fn the_visible_budget_includes_the_ring_twins_nulls_and_words() {
        for pool in [1, 131_072, 393_216, VIEW_CAP / 2] {
            assert_eq!(pool_partition(pool, false, false), (pool, pool));
            let (ring, reserved) = pool_partition(pool, true, false);
            let (held, alt) = shape_raw(0, true, 1_245_184, true, reserved, true);
            assert_eq!(held + ring + SIZE + alt + 3, VIEW_CAP);
            assert!(ring >= pool.min(131_072));
        }
        assert_eq!(space(u128::MAX, 1), None);
        assert_eq!(space(0b1110, 2), Some(4));
        assert_eq!(space(u128::MAX >> 2, 2), Some(126));
    }

    #[test]
    fn direct_ring_fits_the_measured_frame_without_borrowing_from_the_cache() {
        for cache in [false, true] {
            for frames in [1, 2, 3, u32::MAX] {
                let wanted = direct_ring_slots(None, frames, cache);
                let (ring, reserved) = pool_partition(wanted, cache, true);
                assert_eq!(ring, wanted);
                assert_eq!(reserved - ring, if cache { SIZE } else { 0 });
                let (title, alt) = shape_raw(0, true, 1_245_184, true, reserved, true);
                assert!(ring >= 380_000 && title >= 262_144);
                assert_eq!(alt, RAW_ALT);
                assert_eq!(title + reserved + alt + 3, VIEW_CAP);
                if frames == 1 {
                    assert_eq!(ring, 393_216);
                } else {
                    assert_eq!(title, 262_144);
                }
            }
            assert_eq!(direct_ring_slots(Some(131_072), 1, cache), 131_072);
            assert_eq!(direct_ring_slots(Some(0), 1, cache), 1);
            assert_eq!(direct_ring_slots(Some(u32::MAX), 1, cache), direct_ring_slots(None, 2, cache));
        }
    }
}
