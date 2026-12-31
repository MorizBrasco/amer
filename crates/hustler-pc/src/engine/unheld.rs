// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Clancy / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! A job of the engine's that turns for ever.
//!
//! When all is known of a view, the first thing its last job does is to write down where the instances of its things are. For each thing on the view's list it
//! asks the frame's map of instances, and goes on from group to group until it finds it: a thing the map does not have keeps it at that for good. No frame
//! begins after that, and half a minute later the game ends itself.
//!
//! So the map is asked first, as the job will, and what it does not have is not on the list while the job runs: this view shows it a frame later or not at
//! all, and the log says so. Opt out with `LARP_UNHELD=0`.
//!
//! Adapted from Clancy (`v3.1.11`, GPL-3.0-or-later).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed};

use larp_game::hooks::{Hooks, ViewItems};

type Finish = unsafe extern "system" fn(usize) -> u64;

/// More on one list than there can be: it is none.
const TOO_MANY: usize = 1 << 20;
/// What the map has under this key stands for no thing at all.
const NOTHING: u32 = 0x1_FFFF;

static AT: OnceLock<Map> = OnceLock::new();
static FINISH: AtomicUsize = AtomicUsize::new(0);
/// So many were left out until now.
static LEFT: AtomicU64 = AtomicU64::new(0);

/// Where the engine has the lists, the map and the pools of its things, in the program at `base`.
struct Map {
    v: ViewItems,
    base: usize,
}

/// What the engine has at an address.
///
/// # Safety
/// There is a `T` of the engine's, on its own size.
unsafe fn get<T: Copy>(at: usize) -> T {
    // SAFETY: by contract. (Others may write there: it is read once.)
    unsafe { (at as *const T).read_volatile() }
}

impl Map {
    /// The key of `object` as the job makes it, with this pool's number. `None`: there is no such pool.
    ///
    /// # Safety
    /// `object` is nought or a thing of the engine's.
    unsafe fn key(&self, object: usize, pool: usize) -> Option<u32> {
        if object == 0 {
            return Some(NOTHING);
        }
        let v = &self.v;
        // SAFETY: the engine's table of its pools, and what it has of the one.
        unsafe {
            let of: usize = get(self.base + v.pools + 8 * (pool & 0x1F));
            if of == 0 {
                return None;
            }
            let (first, stride, generations): (usize, u32, usize) = (get(of), get(of + v.pool_stride_at), get(of + v.pool_generations_at));
            if stride == 0 || generations == 0 || object < first {
                return None;
            }
            let index = ((object - first) / stride as usize) as u32 & 0x1_FFFF;
            let generation: u32 = get(generations + 4 * index as usize);
            Some(index | (pool as u32 & 0x1F) << 17 | (generation << 5) & 0xFFC0_0000)
        }
    }

    /// Whether the frame's map has the key, looked for as the engine puts one in: behind a group with an empty place there is none.
    ///
    /// # Safety
    /// The frame's map is made.
    unsafe fn has(&self, key: u32) -> bool {
        const EMPTY: u8 = 0x80;
        // SAFETY: the engine's map and its groups, no more of them than it has.
        unsafe {
            let (groups, first): (u32, usize) = (get(self.base + self.v.map), get(self.base + self.v.map + 8));
            if first == 0 || !groups.is_power_of_two() {
                return false;
            }
            let mut h = (key ^ key >> 16).wrapping_mul(0x85EB_CA6B);
            h = (h ^ h >> 13).wrapping_mul(0xC2B2_AE35);
            h ^= h >> 16;
            let tag = (h & 0x7F) as u8;
            for n in 0..groups {
                let group = first + self.v.map_group * ((h >> 7).wrapping_add(n) & (groups - 1)) as usize;
                let marks: [u8; 16] = get(group);
                if (0..16).any(|i| marks[i] == tag && get::<u32>(group + 16 + 8 * i) == key) {
                    return true;
                }
                if marks.contains(&EMPTY) {
                    return false;
                }
            }
            false
        }
    }

    /// Runs the job's first part for a view without what the map does not have.
    ///
    /// # Safety
    /// `view` is the engine's, given to `finish` by its job.
    unsafe fn finish(&self, view: usize, finish: Finish) -> u64 {
        let v = &self.v;
        // SAFETY: the view of the job; its list, which nobody but the job reads or writes now; the things on it as the job reads them.
        unsafe {
            let id = if view == 0 { -1 } else { get::<i32>(view + v.view_at) };
            if id < 0 {
                return finish(view);
            }
            let list = self.base + v.lists + v.list_stride * id as usize;
            let (count, first) = (get::<u32>(list + v.count_at) as usize, get::<usize>(list + v.entries_at));
            if first == 0 || count == 0 || count > TOO_MANY {
                return finish(view);
            }
            let missing = |i: usize| -> bool {
                let entry = first + v.entry * i;
                let (object, entity): (usize, usize) = (get(entry + v.entry_object_at), get(entry + v.entry_entity_at));
                if entity != 0 && get::<u8>(entity + v.skip_at) & v.skip_bit != 0 {
                    return false;
                }
                let pool = if object == 0 { 0 } else { usize::from(get::<u8>(object + v.pool_at)) };
                let Some(key) = self.key(object, pool) else { return false };
                if self.has(key) {
                    return false;
                }
                let n = LEFT.fetch_add(1, Relaxed) + 1;
                if n <= 8 || n.is_power_of_two() {
                    let low = self.key(object, pool & 0xF).is_some_and(|k| self.has(k));
                    tracing::warn!(
                        "the engine: a thing on a view's list is not in the frame's map of instances, and its job would look for it for ever: left out (the {n}. time; \
                         view {id}, {i} of {count}, pool {pool}, key {key:#010x}, under the pool's low four bits: {low}, {} groups with {} things)",
                        get::<u32>(self.base + v.map),
                        get::<u32>(self.base + v.map + 4),
                    );
                }
                true
            };
            let Some(from) = (0..count).find(|&i| missing(i)) else { return finish(view) };
            // (Whole words: the entries lie on eight bytes.)
            let words = |i: usize| std::slice::from_raw_parts((first + v.entry * i) as *const u64, v.entry / 8);
            let mut kept: Vec<u64> = Vec::with_capacity(count * v.entry / 8);
            (0..from).for_each(|i| kept.extend_from_slice(words(i)));
            (from + 1..count).filter(|&i| !missing(i)).for_each(|i| kept.extend_from_slice(words(i)));
            let put = |count: usize, first: usize| {
                ((list + v.entries_at) as *mut usize).write_volatile(first);
                ((list + v.count_at) as *mut u32).write_volatile(count as u32);
            };
            put(kept.len() / (v.entry / 8), kept.as_ptr() as usize);
            let answer = finish(view);
            put(count, first);
            answer
        }
    }
}

unsafe extern "system" fn finish(view: usize) -> u64 {
    let map = AT.get().expect("set before this stands in its place");
    // SAFETY: the function whose place this took, and its caller's view.
    unsafe { map.finish(view, std::mem::transmute::<usize, Finish>(FINISH.load(Acquire))) }
}

/// Without it the game runs as it did: a table that lacks it, or code that is not as expected, is only told.
///
/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) {
    const WHAT: &str = "the end of a view";
    if !super::enabled("LARP_UNHELD") {
        return tracing::info!("the engine: {WHAT} is left as it is (LARP_UNHELD=0)");
    }
    let put = || {
        let events = super::known(hooks.heap_events, WHAT)?;
        AT.set(Map { v: events.view_items, base }).map_err(|_| format!("the engine: {WHAT} is changed already"))?;
        // SAFETY: by contract.
        unsafe { super::before(base, &events.view_finish, finish as *const () as usize, &FINISH, WHAT) }
    };
    if let Err(why) = put() {
        tracing::warn!("{why}; a thing the frame's map does not have can stop the game there");
    } else {
        tracing::info!("the engine: {WHAT}: unheld instance map guard installed (LARP_UNHELD=0 disables)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Engine {
        memory: Vec<u64>,
        map: Map,
    }

    const VIEW: usize = 0x100;
    const LISTS: usize = 0x400;
    const MAP: usize = 0x500;
    const POOLS: usize = 0x600;
    const POOL: usize = 0x700;
    const GENERATIONS: usize = 0x800;
    const GROUPS: usize = 0x1000;
    const ENTITIES: usize = 0x2000;
    const THINGS: usize = 0x4000;
    const ENTRIES: usize = 0x8000;
    const STRIDE: usize = 0x40;

    impl Engine {
        fn new() -> Engine {
            let v = larp_game::hooks::hooks(crate::title::BUILD).unwrap().heap_events.unwrap().view_items;
            let memory = vec![0u64; 0x2000];
            let base = memory.as_ptr() as usize;
            let mut e = Engine { memory, map: Map { v: ViewItems { lists: LISTS, map: MAP, pools: POOLS, ..v }, base } };
            e.put(VIEW + v.view_at, 2u32);
            e.put(MAP, 4u32);
            e.put(MAP + 8, base + GROUPS);
            (0..4 * 16).for_each(|i| e.put(GROUPS + v.map_group * (i / 16) + i % 16, 0x80u8));
            e.put(POOLS + 8 * 17, base + POOL);
            e.put(POOL, base + THINGS);
            e.put(POOL + v.pool_stride_at, STRIDE as u32);
            e.put(POOL + v.pool_generations_at, base + GENERATIONS);
            for i in 0..64 {
                e.put(GENERATIONS + 4 * i, (i as u32 + 1) << 17);
                e.put(THINGS + STRIDE * i + v.pool_at, 17u8);
            }
            e
        }

        fn put<T>(&mut self, at: usize, what: T) {
            assert!(at + size_of::<T>() <= 8 * self.memory.len());
            // SAFETY: inside the test's own memory, just looked at.
            unsafe { ((self.memory.as_mut_ptr() as usize + at) as *mut T).write_unaligned(what) }
        }

        fn thing(&self, i: usize) -> usize {
            self.map.base + THINGS + STRIDE * i
        }

        fn known(&mut self, key: u32) {
            let mut h = (key ^ key >> 16).wrapping_mul(0x85EB_CA6B);
            h = (h ^ h >> 13).wrapping_mul(0xC2B2_AE35);
            h ^= h >> 16;
            for n in 0..4 {
                let group = GROUPS + self.map.v.map_group * ((h >> 7) as usize + n & 3);
                for i in 0..16 {
                    // SAFETY: as above.
                    if unsafe { get::<u8>(self.map.base + group + i) } == 0x80 {
                        self.put(group + i, (h & 0x7F) as u8);
                        self.put(group + 16 + 8 * i, key);
                        return;
                    }
                }
            }
            panic!("the map is full");
        }

        fn list(&mut self, things: &[Option<usize>]) {
            let v = self.map.v;
            let list = LISTS + v.list_stride * 2;
            self.put(list + v.count_at, things.len() as u32);
            self.put(list + v.entries_at, self.map.base + ENTRIES);
            for (i, t) in things.iter().enumerate() {
                let entry = ENTRIES + v.entry * i;
                self.put(entry + v.entry_object_at, t.map_or(0, |t| self.thing(t)));
                self.put(entry + v.entry_entity_at, self.map.base + ENTITIES);
                self.put(entry + 16, i);
            }
        }

        fn finish(&self) -> (Vec<usize>, u64) {
            static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
            static LIST: AtomicUsize = AtomicUsize::new(0);
            unsafe extern "system" fn job(_: usize) -> u64 {
                let list = LIST.load(Acquire);
                // SAFETY: the list of the test's engine, laid out as the engine's.
                let (count, first): (u32, usize) = unsafe { (get(list + 4), get(list + 8)) };
                // SAFETY: as above.
                *SEEN.lock().unwrap() = (0..count as usize).map(|i| unsafe { get(first + 24 * i + 16) }).collect();
                42
            }
            let list = self.map.base + LISTS + self.map.v.list_stride * 2;
            LIST.store(list, Relaxed);
            // SAFETY: the test's engine.
            let before: (u32, usize) = unsafe { (get(list + 4), get(list + 8)) };
            // SAFETY: as above.
            let answer = unsafe { self.map.finish(self.map.base + VIEW, job) };
            // SAFETY: as above.
            assert_eq!(before, unsafe { (get(list + 4), get(list + 8)) }, "the engine's own list is there again");
            (std::mem::take(&mut SEEN.lock().unwrap()), answer)
        }
    }

    #[test]
    fn what_the_map_does_not_have_is_not_on_the_list_while_the_job_runs() {
        let mut e = Engine::new();
        for i in 0..40 {
            // SAFETY: things of the test's.
            let key = unsafe { e.map.key(e.thing(i), 17) }.unwrap();
            assert_eq!(key, i as u32 | 17 << 17 | (i as u32 + 1) << 22);
            e.known(key);
        }
        e.known(NOTHING);
        let all: Vec<Option<usize>> = (0..40).map(Some).chain([None]).collect();
        e.list(&all);
        assert_eq!(e.finish(), ((0..41).collect(), 42));
        e.list(&[Some(50), Some(3), None, Some(63), Some(39)]);
        assert_eq!(e.finish(), (vec![1, 2, 4], 42));
        e.list(&[Some(60)]);
        assert_eq!(e.finish(), (vec![], 42));
        let (skip, bit) = (e.map.v.skip_at, e.map.v.skip_bit);
        e.put(ENTITIES + skip, bit);
        assert_eq!(e.finish(), (vec![0], 42));
        e.put(ENTITIES + skip, 0u8);
        e.put(POOLS + 8 * 17, 0usize);
        assert_eq!(e.finish(), (vec![0], 42));
        let at = VIEW + e.map.v.view_at;
        e.put(at, -1i32);
        e.finish();
    }
}
