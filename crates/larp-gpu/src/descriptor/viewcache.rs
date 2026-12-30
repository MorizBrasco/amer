//! 12-20 (viewcache). `LARP_NATIVE_VIEWCACHE=1` (needs `LARP_NATIVE_DESC=1`): the
//! parts of the native view cache that need no device: the key of a cached
//! view, and a sharded second-chance cache of keys and values. The native
//! layer (`native.rs`) holds the descriptors the entries stand for.
//!
//! A cached entry stands for one real descriptor, made once in a CPU-only
//! heap of its own and copied into every slot that needs it. Which cell of
//! that heap an entry owns is its place in its shard: the shard owns a block
//! of cells, so no lock is shared by all the threads that fill tables.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::View;

/// A raw constant (a raw shader view in the slot, not a constant view).
pub(super) const FLAG_RAW_CBV: u8 = 1;
/// The constant view's padded range lies in one extent.
pub(super) const FLAG_PADDED: u8 = 2;
/// A buffer view made as a raw primary (the rawbuf form).
pub(super) const FLAG_RAW_PRIMARY: u8 = 4;
/// A buffer view that may fall back to a raw view of its bytes.
pub(super) const FLAG_FALLBACK: u8 = 8;
/// The alternate (raw) view of a buffer view, not the slot's own.
pub(super) const FLAG_TWIN: u8 = 16;

/// The most words of a view the key holds: the console sampler's.
const WORDS: usize = 27;

/// Everything that decides the bytes of a host descriptor and the words a slot
/// keeps beside it. `ids` hold what the native layer resolved the view to: the
/// number of the host resource (a host texture's serial, a host copy's id) and
/// whatever else the view's resolution adds (a buffer's address, a sampler's
/// render ratio). A host resource made again has another number, so a key of
/// the one it replaced never meets it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ViewKey {
    h: u64,
    heap: u8,
    flags: u8,
    class: u8,
    some: u8,
    ids: [u64; 2],
    words: [u32; WORDS],
}

impl Hash for ViewKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.h);
    }
}

fn put64(words: &mut [u32; WORDS], at: usize, value: u64) {
    words[at] = value as u32;
    words[at + 1] = (value >> 32) as u32;
}

/// A description's ten words at `at`; 1 if there was one, else 0.
fn put_desc(words: &mut [u32; WORDS], at: usize, desc: &Option<[u32; 10]>) -> u8 {
    match desc {
        Some(d) => {
            words[at..at + 10].copy_from_slice(d);
            1
        }
        None => 0,
    }
}

/// One 64-bit mixing step (splitmix64's finish).
pub(super) fn mix64(mut v: u64) -> u64 {
    v = (v ^ (v >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    v = (v ^ (v >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    v ^ (v >> 31)
}

impl ViewKey {
    /// A placed buffer uses the same native buffer maker as an object. Only
    /// the ten host words, direction, resolved base and copy affect that
    /// descriptor and its metadata. The registry owns placed textures.
    pub(super) fn buffer(heap: u8, flags: u8, ids: [u64; 2], view: &View) -> Option<ViewKey> {
        if let View::Placed(uav, resource, desc) = view {
            if resource[0] != 1 {
                return None;
            }
            let mut words = [0; WORDS];
            words[..10].copy_from_slice(&desc[..10]);
            return Some(Self::finish(heap, flags, 7, u8::from(*uav), ids, words));
        }
        Self::of(heap, flags, ids, view)
    }

    fn finish(heap: u8, flags: u8, class: u8, some: u8, ids: [u64; 2], words: [u32; WORDS]) -> ViewKey {
        let mut h = mix64(u64::from(heap) | u64::from(flags) << 8 | u64::from(class) << 16 | u64::from(some) << 24);
        h = mix64(h ^ ids[0]);
        h = mix64(h ^ ids[1]);
        for pair in words.chunks(2) {
            let lo = u64::from(pair[0]);
            let hi = pair.get(1).map_or(0, |&w| u64::from(w));
            h = mix64(h ^ (lo | hi << 32));
        }
        ViewKey { h, heap, flags, class, some, ids, words }
    }

    /// The key of `view` in a heap of type `heap`, made with `flags` (the
    /// `FLAG_` bits), resolved to `ids`. Every word of the view is in it, so
    /// two views that differ anywhere differ here. The generic key rejects
    /// all placed views. Use `buffer` after resolving a placed buffer.
    pub(super) fn of(heap: u8, flags: u8, ids: [u64; 2], view: &View) -> Option<ViewKey> {
        let mut words = [0u32; WORDS];
        let (class, some) = match view {
            View::Constant(address, size) => {
                put64(&mut words, 0, *address);
                words[2] = *size;
                (1, 0)
            }
            View::Shader(resource, desc) => {
                put64(&mut words, 0, *resource as u64);
                (2, put_desc(&mut words, 2, desc))
            }
            View::Unordered(resource, counter, desc) => {
                put64(&mut words, 0, *resource as u64);
                put64(&mut words, 2, *counter as u64);
                (3, put_desc(&mut words, 4, desc))
            }
            View::Sampler(w) => {
                words[..13].copy_from_slice(w);
                (4, 0)
            }
            View::ConsoleSampler(w) => {
                words.copy_from_slice(w);
                (5, 0)
            }
            View::Placed(..) => return None,
        };
        Some(Self::finish(heap, flags, class, some, ids, words))
    }

    /// The key of a null view of a heap of type `heap`: all are one descriptor.
    pub(super) fn null(heap: u8) -> ViewKey {
        Self::finish(heap, 0, 6, 0, [0; 2], [0; WORDS])
    }

    /// The number the shard is chosen by.
    pub(super) fn hash64(&self) -> u64 {
        self.h
    }
}

/// What a cell of a shard holds.
enum Place<K, V> {
    Free,
    /// Handed out by [`Clock::reserve`], not yet published: not found by a
    /// lookup and not taken by the clock.
    Pending,
    Ready { key: K, value: V, referenced: bool },
}

struct Shard<K, V> {
    map: HashMap<K, u32>,
    places: Vec<Place<K, V>>,
    free: Vec<u32>,
    hand: usize,
}

/// A cell a caller may write until it publishes or abandons it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Reserved {
    shard: usize,
    local: u32,
}

/// A cache of at most `shards * per` entries, in shards that each have a lock,
/// a map and a clock (second chance: a lookup marks an entry, the hand clears
/// the mark the first time and takes the entry the second). A cell number is
/// the entry's place: `shard * per + place in the shard`.
pub(super) struct Clock<K, V> {
    shards: Vec<Mutex<Shard<K, V>>>,
    per: u32,
    hits: AtomicU64,
    misses: AtomicU64,
    evictions: AtomicU64,
    entries: AtomicU64,
}

impl<K: Hash + Eq + Clone, V: Clone> Clock<K, V> {
    pub(super) fn new(shards: usize, per: u32) -> Self {
        let shards = shards.max(1);
        Self {
            shards: (0..shards)
                .map(|_| Mutex::new(Shard { map: HashMap::new(), places: Vec::new(), free: Vec::new(), hand: 0 }))
                .collect(),
            per,
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
            entries: AtomicU64::new(0),
        }
    }

    /// The cells in all.
    pub(super) fn cells(&self) -> u32 {
        self.per.saturating_mul(self.shards.len() as u32)
    }

    fn shard_of(&self, hash: u64) -> usize {
        ((hash >> 16) as usize) % self.shards.len()
    }

    /// The cell number of a reserved place.
    pub(super) fn cell(&self, r: Reserved) -> u32 {
        r.shard as u32 * self.per + r.local
    }

    /// If `key` is held, marks it used and runs `found` with its cell and value
    /// while the shard is locked: a cell is read inside `found` (a copy of its
    /// descriptor is made there), so the clock cannot give it to another entry
    /// meanwhile.
    pub(super) fn lookup<R>(&self, hash: u64, key: &K, found: impl FnOnce(u32, &V) -> R) -> Option<R> {
        let s = self.shard_of(hash);
        let mut guard = self.shards[s].lock().unwrap_or_else(|e| e.into_inner());
        let shard = &mut *guard;
        let local = shard.map.get(key).copied();
        let out = match local {
            Some(l) => match shard.places.get_mut(l as usize) {
                Some(Place::Ready { value, referenced, .. }) => {
                    *referenced = true;
                    Some(found(s as u32 * self.per + l, value))
                }
                _ => None,
            },
            None => None,
        };
        drop(guard);
        if out.is_some() {
            self.hits.fetch_add(1, Relaxed);
        } else {
            self.misses.fetch_add(1, Relaxed);
        }
        out
    }

    /// A cell of the shard `hash` names, for a new entry: a free one, a fresh
    /// one, or one the clock takes from the entry it held. None if every cell of
    /// the shard is reserved (the caller then makes its descriptor some other
    /// way) or the cache has no cells.
    pub(super) fn reserve(&self, hash: u64) -> Option<Reserved> {
        let s = self.shard_of(hash);
        let mut guard = self.shards[s].lock().unwrap_or_else(|e| e.into_inner());
        let shard = &mut *guard;
        let local = if let Some(l) = shard.free.pop() {
            l
        } else if (shard.places.len() as u32) < self.per {
            shard.places.push(Place::Free);
            shard.places.len() as u32 - 1
        } else {
            let len = shard.places.len();
            let mut victim = None;
            // Two turns of the hand: the first may only clear marks.
            for _ in 0..len.saturating_mul(2) {
                let at = shard.hand % len;
                shard.hand = (at + 1) % len;
                match &mut shard.places[at] {
                    Place::Ready { referenced, .. } if *referenced => *referenced = false,
                    Place::Ready { .. } => {
                        victim = Some(at);
                        break;
                    }
                    _ => {}
                }
            }
            let at = victim?;
            if let Place::Ready { key, .. } = std::mem::replace(&mut shard.places[at], Place::Pending) {
                shard.map.remove(&key);
            }
            self.evictions.fetch_add(1, Relaxed);
            self.entries.fetch_sub(1, Relaxed);
            at as u32
        };
        shard.places[local as usize] = Place::Pending;
        Some(Reserved { shard: s, local })
    }

    /// The reserved cell now holds the descriptor of `key`, whose words are
    /// `value`. False (the cell is free again) if the key is held already, as
    /// when two threads made it at once, or `ok` (asked with the shard locked)
    /// says no: an entry that stopped being true while its descriptor was made.
    pub(super) fn publish_if(&self, r: Reserved, key: K, value: V, ok: impl FnOnce() -> bool) -> bool {
        let mut guard = self.shards[r.shard].lock().unwrap_or_else(|e| e.into_inner());
        let shard = &mut *guard;
        if shard.map.contains_key(&key) || !ok() {
            shard.places[r.local as usize] = Place::Free;
            shard.free.push(r.local);
            return false;
        }
        shard.map.insert(key.clone(), r.local);
        shard.places[r.local as usize] = Place::Ready { key, value, referenced: true };
        self.entries.fetch_add(1, Relaxed);
        true
    }

    /// [`Self::publish_if`] with nothing to ask.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn publish(&self, r: Reserved, key: K, value: V) -> bool {
        self.publish_if(r, key, value, || true)
    }

    /// The reserved cell is not used after all.
    pub(super) fn abandon(&self, r: Reserved) {
        let mut guard = self.shards[r.shard].lock().unwrap_or_else(|e| e.into_inner());
        guard.places[r.local as usize] = Place::Free;
        guard.free.push(r.local);
    }

    /// Takes `key` out. True if it was held.
    pub(super) fn remove(&self, hash: u64, key: &K) -> bool {
        let s = self.shard_of(hash);
        let mut guard = self.shards[s].lock().unwrap_or_else(|e| e.into_inner());
        let shard = &mut *guard;
        let Some(local) = shard.map.remove(key) else { return false };
        shard.places[local as usize] = Place::Free;
        shard.free.push(local);
        self.entries.fetch_sub(1, Relaxed);
        true
    }

    /// The entries held now.
    pub(super) fn len(&self) -> u64 {
        self.entries.load(Relaxed)
    }

    /// The hits, misses and evictions since the last call, zeroed.
    pub(super) fn take_counts(&self) -> (u64, u64, u64) {
        (self.hits.swap(0, Relaxed), self.misses.swap(0, Relaxed), self.evictions.swap(0, Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shader view of title resource 0x1000 with a described shape.
    fn shader() -> View {
        View::Shader(0x1000, Some([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]))
    }

    fn key(view: &View) -> ViewKey {
        ViewKey::of(0, 0, [7, 0], view).expect("a keyed view")
    }

    #[test]
    fn two_views_that_differ_in_any_field_never_share_a_key() {
        let base = key(&shader());
        assert_eq!(base, key(&shader()));
        assert_eq!(base.hash64(), key(&shader()).hash64());
        // Each word of the description.
        for w in 0..10 {
            let mut d = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
            d[w] ^= 0x8000_0000;
            assert_ne!(base, key(&View::Shader(0x1000, Some(d))), "description word {w}");
        }
        // The resource, no description, an all-zero description.
        assert_ne!(base, key(&View::Shader(0x1001, Some([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]))));
        assert_ne!(base, key(&View::Shader(0x1000, None)));
        assert_ne!(key(&View::Shader(0x1000, None)), key(&View::Shader(0x1000, Some([0; 10]))));
        // A high bit of the resource's address.
        assert_ne!(base, key(&View::Shader(0x1000 | 1 << 40, Some([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]))));
        // A shader view and an unordered one of the same words.
        let d = Some([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert_ne!(key(&View::Shader(0x1000, d)), key(&View::Unordered(0x1000, 0, d)));
        // The counter of an unordered view, and its description.
        assert_ne!(key(&View::Unordered(0x1000, 0, d)), key(&View::Unordered(0x1000, 0x2000, d)));
        assert_ne!(key(&View::Unordered(0x1000, 0, d)), key(&View::Unordered(0x1000, 0, None)));
    }

    #[test]
    fn constants_and_samplers_differ_in_every_field() {
        let c = key(&View::Constant(0x7000_0000, 256));
        assert_ne!(c, key(&View::Constant(0x7000_0100, 256)));
        assert_ne!(c, key(&View::Constant(0x7000_0000, 260)));
        assert_ne!(c, key(&View::Constant(0x7000_0000 | 1 << 40, 256)));
        for w in 0..13 {
            let a = [0u32; 13];
            let mut b = [0u32; 13];
            b[w] = 1;
            assert_ne!(key(&View::Sampler(a)), key(&View::Sampler(b)), "sampler word {w}");
        }
        for w in 0..27 {
            let a = [0u32; 27];
            let mut b = [0u32; 27];
            b[w] = 1;
            assert_ne!(key(&View::ConsoleSampler(a)), key(&View::ConsoleSampler(b)), "console sampler word {w}");
        }
        // A sampler and a console sampler of all-zero words are two views.
        assert_ne!(key(&View::Sampler([0; 13])), key(&View::ConsoleSampler([0; 27])));
        // The words of a sampler past its 13th are not a console sampler's.
        let mut long = [0u32; 27];
        long[..13].copy_from_slice(&[3; 13]);
        assert_ne!(key(&View::Sampler([3; 13])), key(&View::ConsoleSampler(long)));
    }

    #[test]
    fn the_heap_the_flags_and_what_the_view_resolved_to_are_in_the_key() {
        let v = shader();
        let base = ViewKey::of(0, 0, [7, 0], &v).unwrap();
        assert_ne!(base, ViewKey::of(1, 0, [7, 0], &v).unwrap(), "heap type");
        for flag in [FLAG_RAW_CBV, FLAG_PADDED, FLAG_RAW_PRIMARY, FLAG_FALLBACK, FLAG_TWIN] {
            assert_ne!(base, ViewKey::of(0, flag, [7, 0], &v).unwrap(), "flag {flag}");
        }
        assert_ne!(base, ViewKey::of(0, 0, [8, 0], &v).unwrap(), "the host resource's number");
        assert_ne!(base, ViewKey::of(0, 0, [7, 1], &v).unwrap(), "the second id");
        assert_ne!(ViewKey::null(0), ViewKey::null(1));
        assert_eq!(ViewKey::null(0), ViewKey::null(0));
        assert_ne!(ViewKey::null(0), base);
    }

    #[test]
    fn a_placed_view_is_not_keyed() {
        assert!(ViewKey::of(0, 0, [0; 2], &View::Placed(false, [0; 14], [0; 16])).is_none());
    }

    #[test]
    fn placed_buffer_key_includes_host_identity_address_direction_and_shape() {
        let key = |id, base, uav, dimension, stride| {
            let mut resource = [0; 14];
            resource[0] = dimension;
            let mut desc = [0; 16];
            desc[7] = stride;
            ViewKey::buffer(0, FLAG_RAW_PRIMARY, [id, base], &View::Placed(uav, resource, desc))
        };
        let a = key(1, 42, false, 1, 16).unwrap();
        assert_eq!(Some(&a), key(1, 42, false, 1, 16).as_ref());
        assert_ne!(a, key(2, 42, false, 1, 16).unwrap());
        assert_ne!(a, key(1, 43, false, 1, 16).unwrap());
        assert_ne!(a, key(1, 42, true, 1, 16).unwrap());
        assert_ne!(a, key(1, 42, false, 1, 32).unwrap());
        assert!(key(1, 42, false, 2, 16).is_none());
    }

    #[test]
    fn a_host_resource_made_again_misses() {
        // The key names the host resource by its serial: serial 1 was released and
        // another texture (serial 2) stands for the same title resource.
        let cache: Clock<ViewKey, u32> = Clock::new(4, 8);
        let (old, new) = (ViewKey::of(0, 0, [1, 0], &shader()).unwrap(), ViewKey::of(0, 0, [2, 0], &shader()).unwrap());
        let r = cache.reserve(old.hash64()).unwrap();
        assert!(cache.publish(r, old.clone(), 11));
        assert_eq!(cache.lookup(old.hash64(), &old, |_, v| *v), Some(11));
        assert_eq!(cache.lookup(new.hash64(), &new, |_, v| *v), None);
        let r = cache.reserve(new.hash64()).unwrap();
        assert!(cache.publish(r, new.clone(), 22));
        assert_eq!(cache.lookup(new.hash64(), &new, |_, v| *v), Some(22));
        assert_eq!(cache.lookup(old.hash64(), &old, |_, v| *v), Some(11));
    }

    #[test]
    fn cells_are_inside_the_shard_that_owns_them() {
        let cache: Clock<u64, u32> = Clock::new(4, 8);
        assert_eq!(cache.cells(), 32);
        for k in 0..32u64 {
            let hash = mix64(k);
            let r = cache.reserve(hash).unwrap();
            let shard = ((hash >> 16) as usize) % 4;
            let cell = cache.cell(r);
            assert!(cell < 32);
            assert_eq!(cell / 8, shard as u32, "the cell belongs to the shard the hash names");
            cache.abandon(r);
        }
    }

    #[test]
    fn the_clock_gives_a_second_chance() {
        let cache: Clock<u32, u32> = Clock::new(1, 3);
        for k in 1..=3 {
            let r = cache.reserve(0).unwrap();
            assert!(cache.publish(r, k, k * 10));
        }
        assert_eq!(cache.len(), 3);
        // Full, every entry marked: the hand clears the marks, then takes the first.
        let r = cache.reserve(0).unwrap();
        assert_eq!(cache.len(), 2);
        assert!(cache.publish(r, 4, 40));
        // 2 and 3 lost their marks; a lookup of 2 gives it another.
        assert_eq!(cache.lookup(0, &2, |_, v| *v), Some(20));
        // The hand meets 2 (marked: spared) and takes 3.
        let r = cache.reserve(0).unwrap();
        assert!(cache.publish(r, 5, 50));
        assert_eq!(cache.lookup(0, &1, |_, v| *v), None);
        assert_eq!(cache.lookup(0, &3, |_, v| *v), None);
        assert_eq!(cache.lookup(0, &2, |_, v| *v), Some(20));
        assert_eq!(cache.lookup(0, &4, |_, v| *v), Some(40));
        assert_eq!(cache.lookup(0, &5, |_, v| *v), Some(50));
        assert_eq!(cache.len(), 3);
        let (hits, misses, evictions) = cache.take_counts();
        assert_eq!((hits, misses, evictions), (4, 2, 2));
        assert_eq!(cache.take_counts(), (0, 0, 0));
    }

    #[test]
    fn a_reserved_cell_is_not_taken_and_a_full_shard_says_so() {
        let cache: Clock<u32, u32> = Clock::new(1, 1);
        let r = cache.reserve(0).unwrap();
        // The only cell is reserved: nothing to take.
        assert!(cache.reserve(0).is_none());
        cache.abandon(r);
        let r = cache.reserve(0).unwrap();
        assert!(cache.publish(r, 1, 1));
        // Published and marked: taken at the second turn of the hand.
        let r = cache.reserve(0).unwrap();
        assert_eq!(cache.lookup(0, &1, |_, v| *v), None);
        cache.abandon(r);
        let none: Clock<u32, u32> = Clock::new(2, 0);
        assert!(none.reserve(0).is_none());
        assert_eq!(none.cells(), 0);
    }

    #[test]
    fn two_threads_that_made_one_key_keep_one_entry() {
        let cache: Clock<u32, u32> = Clock::new(1, 4);
        let (a, b) = (cache.reserve(0).unwrap(), cache.reserve(0).unwrap());
        assert_ne!(cache.cell(a), cache.cell(b));
        assert!(cache.publish(a, 9, 1));
        assert!(!cache.publish(b, 9, 2));
        assert_eq!(cache.lookup(0, &9, |_, v| *v), Some(1));
        assert_eq!(cache.len(), 1);
        // The cell the loser gave back is used again.
        let c = cache.reserve(0).unwrap();
        assert_eq!(cache.cell(c), cache.cell(b));
    }

    #[test]
    fn an_entry_that_stopped_being_true_is_not_kept() {
        let cache: Clock<u32, u32> = Clock::new(1, 4);
        let r = cache.reserve(0).unwrap();
        assert!(!cache.publish_if(r, 1, 1, || false));
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.lookup(0, &1, |_, v| *v), None);
        let r = cache.reserve(0).unwrap();
        assert!(cache.publish_if(r, 1, 1, || true));
        assert!(cache.remove(0, &1));
        assert!(!cache.remove(0, &1));
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn threads_that_meet_on_a_small_cache_keep_it_sound() {
        let cache: Clock<u64, u64> = Clock::new(4, 4);
        std::thread::scope(|scope| {
            for t in 0..4u64 {
                let cache = &cache;
                scope.spawn(move || {
                    for n in 0..2000u64 {
                        let key = (n * 7 + t) % 61;
                        let hash = mix64(key);
                        match cache.lookup(hash, &key, |_, v| *v) {
                            Some(v) => assert_eq!(v, key * 3),
                            None => {
                                if let Some(r) = cache.reserve(hash) {
                                    cache.publish(r, key, key * 3);
                                }
                            }
                        }
                    }
                });
            }
        });
        assert!(cache.len() <= u64::from(cache.cells()));
        let (hits, misses, evictions) = cache.take_counts();
        assert_eq!(hits + misses, 8000);
        assert!(evictions > 0, "61 keys do not fit in 16 cells");
    }
}
