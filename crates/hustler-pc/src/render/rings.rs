// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Tequila / Hustler contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What the card writes into a buffer and the engine's processor reads ("What the processor reads" in docs/PC_RENDER.md).
//!
//! Adapted from Tequila v0.8.1 `rings.rs` (GPL-3.0-or-later).
//!
//! The engine keeps such a buffer several times over, in a ring: the card writes one, the engine notes the frame when the card's work on it is all
//! recorded ([`stamped`]), and looks into it some frames later. On the console both see the same memory, and so they do here where the title's own
//! memory is shown to the card in place. A buffer that has memory of the card's instead (it lies beside such memory, or is one of [`alone`]) comes
//! back here: a copy in the engine's list right behind the note, and its bytes go to the engine's memory when the card is through with that list.
//!
//! Atomics over the bus are slow. The bounds of the particles' emitters (3 of 512 with 28 bytes) are seven of them for each particle, and the program
//! that moves the particles (660814153af43185) took 0.30 to 0.55 ms with them in the title's memory in a storm, and 0.033 to 0.043 with them in the card's.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;

use super::{hooks, sheet};
use crate::title::get;

/// Bytes of a place for one copy, and how many there are: a few rings, three or four frames each until the card is through with them.
const PLACE: usize = 64 << 10;
const PLACES: usize = 64;

fn says(name: &str) -> bool {
    !std::env::var(name).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Opt-out (`LARP_PC_RINGS_OPT=0`) for moving particle emitter rings to VRAM.
pub(super) fn opt() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| says("LARP_PC_RINGS_OPT"))
}

/// Whether a buffer both use is better off in the card's memory: the bounds of the particles' emitters.
pub(super) fn alone(count: u32, stride: u16, bind: u16) -> bool {
    opt() && (count, stride & 0xfff, bind) == (512, 28, 0x88)
}

/// One copy on its way: the list it is in, its place, whose bytes they are and where they go.
struct Going {
    list: usize,
    place: usize,
    /// None cancels CPU delivery. A recorded CopyBufferRegion still owns the place until its list finishes.
    object: Option<usize>,
    to: usize,
    len: usize,
}

struct Places {
    free: Vec<usize>,
    going: Vec<Going>,
}

/// A negative test for the many unrelated releases and list completions. Only the places lock's owner changes
/// these masks. Collisions and stale bits merely cause a locked lookup. Never clear a bit for just one entry.
#[derive(Default)]
struct Pending {
    objects: AtomicU64,
    lists: AtomicU64,
}

fn bit(key: usize) -> u64 {
    1 << (key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58)
}

pub(super) struct Rings {
    /// Memory the card copies into and the processor reads.
    buffer: Option<ID3D12Resource>,
    seen: usize,
    places: Mutex<Places>,
    pending: Option<Pending>,
    reuse: bool,
    back: AtomicU64,
    /// Those that had no place, or do not fit in one: the engine keeps what it had.
    left_out: AtomicU64,
}

impl Rings {
    fn over(buffer: Option<ID3D12Resource>, seen: usize, filter: bool, reuse: bool) -> Self {
        let places = Mutex::new(Places { free: (0..PLACES).rev().collect(), going: Vec::with_capacity(PLACES) });
        Self { buffer, seen, places, pending: filter.then(Pending::default), reuse, back: AtomicU64::new(0), left_out: AtomicU64::new(0) }
    }

    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let buffer = sheet::buffer(device, (PLACE * PLACES) as u64, D3D12_HEAP_TYPE_READBACK)?;
        let mut seen = std::ptr::null_mut();
        // SAFETY: a buffer of ours in memory the processor reads; it stays mapped as long as it lives.
        unsafe { buffer.Map(0, None, Some(&mut seen)) }.map_err(crate::d3d::err("what the card wrote, for the processor"))?;
        Ok(Self::over(Some(buffer), seen as usize, says("LARP_PC_BUFFER_RING_FILTER"), says("LARP_PC_BUFFER_RING_REUSE")))
    }

    fn places(&self) -> MutexGuard<'_, Places> {
        self.places.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A place for the bytes of `object` that list number `list` copies, as an offset. The engine keeps the object
    /// alive through recording. Only the same list can reuse a place before completion: bytes_back orders its copies
    /// with a barrier. Deliver the latest copy in recording order, including for overlapping destinations.
    fn take(&self, list: usize, object: usize, to: usize, len: usize) -> Option<usize> {
        // What fits nowhere needs no lock. An earlier copy to the same place stays as it is.
        if len > PLACE {
            self.left_out.fetch_add(1, Relaxed);
            return None;
        }
        let mut p = self.places();
        let old = p.going.iter().rposition(|g| g.list == list && g.to == to);
        let place = if !self.reuse && p.free.is_empty() {
            None
        } else if let Some(i) = old && self.reuse {
            Some(p.going.remove(i).place)
        } else {
            if let Some(i) = old {
                p.going[i].object = None;
            }
            p.free.pop()
        };
        let Some(place) = place else {
            self.left_out.fetch_add(1, Relaxed);
            return None;
        };
        p.going.push(Going { list, place, object: Some(object), to, len });
        if let Some(pending) = &self.pending {
            pending.objects.fetch_or(bit(object), Release);
            pending.lists.fetch_or(bit(list), Release);
        }
        Some(place * PLACE)
    }

    fn gone(&self, object: usize) {
        if self.pending.as_ref().is_some_and(|p| p.objects.load(Acquire) & bit(object) == 0) {
            return;
        }
        for g in &mut self.places().going {
            if g.object == Some(object) {
                g.object = None;
            }
        }
    }

    /// Keep the lock through delivery so gone() cannot return while a CPU write into the object's memory is in flight.
    /// Publish the remaining bits only after all such writes. There are at most PLACES entries.
    fn finish(&self, list: usize, ran: bool) {
        if self.pending.as_ref().is_some_and(|p| p.lists.load(Acquire) & bit(list) == 0) {
            return;
        }
        let mut places = self.places();
        let Places { free, going } = &mut *places;
        let (mut objects, mut lists) = (0, 0);
        going.retain(|g| {
            if g.list != list {
                if self.pending.is_some() {
                    lists |= bit(g.list);
                    if let Some(object) = g.object {
                        objects |= bit(object);
                    }
                }
                return true;
            }
            if ran && g.object.is_some() {
                // SAFETY: the card is through with the place and the destination still lives (see gone).
                unsafe { std::ptr::copy_nonoverlapping((self.seen + g.place * PLACE) as *const u8, g.to as *mut u8, g.len) };
                self.back.fetch_add(1, Relaxed);
            }
            free.push(g.place);
            false
        });
        if let Some(pending) = &self.pending {
            pending.objects.store(objects, Release);
            pending.lists.store(lists, Release);
        }
    }
}

static RINGS: OnceLock<Option<Rings>> = OnceLock::new();

fn rings() -> Option<&'static Rings> {
    RINGS.get().and_then(Option::as_ref)
}

/// Where a list copies the `len` bytes to that the engine's processor finds at `to` once the card is through with it. `None`: there is no room.
pub(super) fn place(device: &ID3D12Device, list: usize, object: usize, to: u64, len: u64) -> Option<(&'static ID3D12Resource, u64)> {
    let all = RINGS.get_or_init(|| Rings::new(device).inspect_err(|why| tracing::warn!(why, "PC renderer: nothing comes back from the card's buffers")).ok());
    let r = all.as_ref()?;
    let at = r.take(list, object, to as usize, len as usize)?;
    Some((r.buffer.as_ref()?, at as u64))
}

/// The card is through with a list of ours.
pub(super) fn landed(list: usize) {
    if let Some(r) = rings() {
        r.finish(list, true);
    }
}

/// A list of ours never ran.
pub(super) fn wasted(list: usize) {
    if let Some(r) = rings() {
        r.finish(list, false);
    }
}

/// A buffer object is gone, or gets other memory: nothing is written there any more.
pub(super) fn gone(object: usize) {
    if let Some(r) = rings() {
        r.gone(object);
    }
}

/// For the log: how many came back, and how many found no room.
pub(super) fn line() -> String {
    rings().map_or_else(String::new, |r| format!("; {} came back from the card for the processor, {} had no room", r.back.load(Relaxed), r.left_out.load(Relaxed)))
}

mod at {
    /// In a ring: its buffers, and the number of the one in use, with more in the upper bits.
    pub const BUFFERS: usize = 0;
    pub const NOW: usize = 0x50;
}

/// The engine's function [`stamped`] watches, and how it begins: whole instructions, none relative to where it lies.
pub(super) const STAMPED: usize = 0x53F_1950;
pub(super) const ENTRY: &[u8] = &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28];

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

/// The engine's: the card's work on the buffer of the ring in use is recorded, all of it.
extern "system" fn stamped(ring: usize, ctx: usize) -> usize {
    // SAFETY: what the detour left of the engine's function, called with what it was called with.
    let done = unsafe { std::mem::transmute::<usize, extern "system" fn(usize, usize) -> usize>(ORIGINAL.load(Acquire))(ring, ctx) };
    // SAFETY: the engine's ring, alive for the call; it holds four at the most.
    let object = unsafe { get::<usize>(ring + at::BUFFERS + 8 * (get::<u32>(ring + at::NOW) & 3) as usize) };
    if object != 0 {
        hooks::ring_written(ctx, object);
    }
    done
}

/// # Safety
/// `base` is where the game's program is mapped, of the build this is for, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    // SAFETY: the engine's function, compared with how it begins.
    unsafe { larp_loader::detour(base + STAMPED, ENTRY, &[], stamped as *const () as usize, &ORIGINAL) }.map_err(|e| format!("the end of what the card writes for the processor: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_bounds_of_the_particles_are_the_cards_alone() {
        assert!(alone(512, 28, 0x88));
        // (The engine keeps other things in the upper bits of a stride.)
        assert!(alone(512, 0x1000 | 28, 0x88));
        for (count, stride, bind) in [(3584, 4, 0x88), (512, 28, 0x188), (511, 28, 0x88), (512, 32, 0x88)] {
            assert!(!alone(count, stride, bind), "{count} of {stride}, {bind:#x}");
        }
    }

    #[test]
    fn bytes_come_back_when_their_list_is_through_and_only_then() {
        let mut card = vec![0u8; PLACE * PLACES];
        let r = Rings::over(None, card.as_mut_ptr() as usize, true, true);
        let write = |at: usize, value: u8| unsafe { std::ptr::write_bytes((r.seen + at) as *mut u8, value, 16) };
        let mut memory = [[0u8; 16]; 4];
        let to = memory.each_mut().map(|m| m.as_mut_ptr() as usize);
        let read = |n: usize| unsafe { *(to[n] as *const [u8; 16]) };
        // Two lists are on their way at once, and one of them ends.
        write(r.take(7, 1, to[0], 16).unwrap(), 1);
        write(r.take(8, 2, to[1], 16).unwrap(), 2);
        r.finish(7, true);
        assert_eq!((read(0), read(1)), ([1; 16], [0; 16]));
        // A list that never ran, and a buffer that went before the card was through: nothing is written.
        write(r.take(9, 3, to[2], 16).unwrap(), 3);
        write(r.take(10, 4, to[3], 16).unwrap(), 4);
        r.finish(9, false);
        r.gone(4);
        (8..=10).for_each(|list| r.finish(list, true));
        assert_eq!([1, 2, 3].map(read), [[2; 16], [0; 16], [0; 16]]);
        // The same buffer twice in a list: the later one counts.
        write(r.take(7, 1, to[0], 16).unwrap(), 5);
        write(r.take(7, 1, to[0], 16).unwrap(), 6);
        r.finish(7, true);
        assert_eq!((read(0), r.back.load(Relaxed)), ([6; 16], 3));
        // Every place is free again. What finds none, or is too large, is left out.
        assert_eq!(r.places().free.len(), PLACES);
        assert_eq!(r.take(1, 1, to[0], PLACE + 1), None);
        for n in 0..PLACES {
            assert!(r.take(n, 1, to[0], PLACE).is_some());
        }
        assert_eq!((r.take(PLACES, 1, to[0], 16), r.left_out.load(Relaxed)), (None, 2));
    }

    #[test]
    fn cancelling_delivery_does_not_recycle_a_gpu_destination() {
        for filter in [false, true] {
            for reuse in [false, true] {
                let mut card = vec![0u8; PLACE * PLACES];
                let r = Rings::over(None, card.as_mut_ptr() as usize, filter, reuse);
                let mut out = [0u8; 4];
                let to = out.as_mut_ptr() as usize;
                let old = r.take(1, 7, to, 4).unwrap();
                r.gone(7);
                // Both the object and address have been recycled. The old list can still write its own slot last.
                let new = r.take(2, 7, to, 4).unwrap();
                assert_ne!(new, old);
                card[new..new + 4].fill(2);
                card[old..old + 4].fill(1);
                r.finish(2, true);
                r.finish(1, true);
                assert_eq!(out, [2; 4]);
                assert_eq!((r.back.load(Relaxed), r.places().free.len()), (1, PLACES));
            }
        }
    }

    #[test]
    fn replacement_preserves_order_and_only_delivers_the_last_range() {
        for reuse in [false, true] {
            let mut card = vec![0u8; PLACE * PLACES];
            let r = Rings::over(None, card.as_mut_ptr() as usize, true, reuse);
            let mut out = [0u8; 8];
            let to = out.as_mut_ptr() as usize;
            let first = r.take(1, 1, to, 8).unwrap();
            card[first..first + 8].fill(1);
            let middle = r.take(1, 2, to + 2, 4).unwrap();
            card[middle..middle + 4].fill(2);
            let next = r.take(1, 3, to, 8).unwrap();
            card[next..next + 8].fill(3);
            let last = r.take(1, 4, to, 4).unwrap();
            assert_eq!(first == last, reuse);
            card[last..last + 4].fill(4);
            assert!(r.take(1, 4, to, PLACE + 1).is_none());
            r.gone(1);
            r.finish(1, true);
            assert_eq!(out, [4, 4, 4, 4, 2, 2, 0, 0]);
            assert_eq!((r.back.load(Relaxed), r.places().free.len()), (2, PLACES));
        }
    }

    #[test]
    fn the_books_never_grow_and_what_is_too_large_needs_no_lock() {
        let mut card = vec![0u8; PLACE * PLACES];
        let r = Rings::over(None, card.as_mut_ptr() as usize, true, true);
        let books = |p: &Places| (p.free.as_ptr(), p.free.capacity(), p.going.as_ptr(), p.going.capacity());
        let before = books(&r.places());
        let mut out = [0u8; PLACES];
        let to = out.as_mut_ptr() as usize;
        for _ in 0..3 {
            for n in 0..PLACES {
                let at = r.take(n, n + 1, to + n, 1).unwrap();
                card[at] = n as u8 + 1;
            }
            assert_eq!(r.take(PLACES, 1, to, 1), None);
            (0..PLACES).rev().for_each(|n| r.finish(n, true));
            assert!((0..PLACES).all(|n| out[n] == n as u8 + 1));
            out.fill(0);
        }
        assert_eq!(books(&r.places()), before);
        let held = r.places();
        assert_eq!(r.take(1, 1, to, PLACE + 1), None);
        drop(held);
        assert_eq!(r.left_out.load(Relaxed), 4);
    }

    #[test]
    fn collisions_cannot_hide_a_live_object_or_list() {
        let mut card = vec![8u8; PLACE * PLACES];
        let r = Rings::over(None, card.as_mut_ptr() as usize, true, true);
        let other = (2..1024).find(|&i| bit(i) == bit(1)).unwrap();
        let mut out = [0u8; 3];
        let to = out.as_mut_ptr() as usize;
        r.take(1, 1, to, 1).unwrap();
        r.take(other, other, to + 1, 1).unwrap();
        r.take(other, 3, to + 2, 1).unwrap();
        r.finish(1, true);
        r.gone(other);
        r.finish(other, true);
        assert_eq!(out, [8, 0, 8]);
        let pending = r.pending.as_ref().unwrap();
        assert_eq!((pending.objects.load(Acquire), pending.lists.load(Acquire)), (0, 0));
        // A full pool can still accept a later copy to the same destination in the same list.
        for list in 0..PLACES {
            assert!(r.take(list, 7, to, 1).is_some());
        }
        assert!(r.take(0, 8, to, 1).is_some());
        (0..PLACES).for_each(|list| r.finish(list, false));
        assert_eq!((r.places().free.len(), r.left_out.load(Relaxed)), (PLACES, 0));
    }

    #[test]
    fn eight_recorders_cancel_and_land_disjoint_lists_concurrently() {
        for filter in [false, true] {
            let mut card = vec![0u8; PLACE * PLACES];
            let r = Rings::over(None, card.as_mut_ptr() as usize, filter, true);
            let start = std::sync::Barrier::new(8);
            std::thread::scope(|scope| {
                for thread in 0..8 {
                    let (r, start) = (&r, &start);
                    scope.spawn(move || {
                        let mut out = [0u8; 64];
                        let object = (thread + 1) << 8;
                        start.wait();
                        for i in 0..256 {
                            let list = 8 * i + thread;
                            let slot = r.take(list, object, out.as_mut_ptr() as usize, out.len()).unwrap();
                            let value = (i % 251 + 1) as u8;
                            // SAFETY: the list exclusively owns this slot until finish. Each recorder has its own output.
                            unsafe { std::ptr::write_bytes((r.seen + slot) as *mut u8, value, out.len()) };
                            if i % 4 == 1 {
                                r.gone(object);
                            }
                            r.finish(list, i % 4 != 2);
                            assert_eq!(out, [if matches!(i % 4, 1 | 2) { 0 } else { value }; 64]);
                            out.fill(0);
                        }
                    });
                }
            });
            assert_eq!((r.back.load(Relaxed), r.left_out.load(Relaxed)), (1024, 0));
            let p = r.places();
            assert!(p.going.is_empty());
            assert_eq!(p.free.iter().copied().collect::<std::collections::BTreeSet<_>>(), (0..PLACES).collect());
        }
    }

    #[test]
    fn release_racing_completion_is_a_barrier_to_further_writes() {
        for filter in [false, true] {
            let card = vec![7u8; PLACE * PLACES];
            let r = Rings::over(None, card.as_ptr() as usize, filter, true);
            let sync = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    for list in 0..256 {
                        sync.wait();
                        r.finish(list, true);
                        sync.wait();
                    }
                });
                let mut out = vec![0u8; PLACE];
                for list in 0..256 {
                    assert!(r.take(list, 1, out.as_mut_ptr() as usize, PLACE).is_some());
                    sync.wait();
                    r.gone(1);
                    // As soon as gone returns, the engine may overwrite or free the entire allocation.
                    out.fill(3);
                    sync.wait();
                    assert!(out.iter().all(|&b| b == 3));
                }
            });
        }
    }

    #[test]
    fn mapped_readback_is_delivered_after_the_gpu_copy() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let r = Rings::new(&gpu.device).unwrap();
        let mut out = [0u8; 64];
        let to = out.as_mut_ptr() as usize;
        let first = r.take(7, 1, to, 64).unwrap();
        let last = r.take(7, 1, to, 64).unwrap();
        assert_eq!(first == last, r.reuse);
        let buffer = r.buffer.as_ref().unwrap();
        gpu.write_buffer(buffer, first as u64, &[1; 64]);
        gpu.write_buffer(buffer, last as u64, &[2; 64]);
        assert_eq!(out, [0; 64]);
        r.finish(7, true);
        assert_eq!(out, [2; 64]);
        assert_eq!(r.back.load(Relaxed), 1);
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }
}
