// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) MochaMishu / LarpSandwich Native & Hustler contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Render-graph transient buffer aliasing (`space_turns`).
//!
//! Adapted from LarpSandwich Native `render/space_turns.rs` (GPL-3.0-or-later).
//! The engine lays out transient buffers into its render-target pool alongside pictures (`crate::engine::pool`),
//! tagging each with `[first_step, last_step]`. Since `Space` maps 64 KiB granules onto tiled heaps,
//! non-overlapping step lifetimes share physical tiles inside dedicated `Tiles::whole` heaps.
//!
//! Safety guard: automatically stands aside when `LARP_POOL_SHARE` is off or `LARP_PC_BESIDE=on`.
use std::collections::HashMap;

use super::*;

/// Buffer lifetime window: `([first_step, last_step], pool_layout_round)`.
type Turn = ([u32; 2], u32);

struct Tile {
    at: (u32, u32),
    /// Granules mapped to this physical tile and their active lifetime windows.
    who: Vec<(u64, Turn)>,
}

#[derive(Default)]
pub(super) struct Turns {
    tiles: Vec<Tile>,
    /// Tile index in `tiles` for each granule currently backed by turn-sharing.
    of: HashMap<u64, u32>,
}

impl Turns {
    /// First tile from `*from` onward whose current occupants do not overlap `turn`.
    fn take(&mut self, g: u64, turn: Turn, from: &mut usize) -> Option<(u32, u32)> {
        let meets = |other: &Turn| other.1 == turn.1 && other.0[0] <= turn.0[1] && turn.0[0] <= other.0[1];
        let n = *from + self.tiles[*from..].iter().position(|t| !t.who.iter().any(|(_, other)| meets(other)))?;
        *from = n + 1;
        self.tiles[n].who.push((g, turn));
        self.of.insert(g, n as u32);
        Some(self.tiles[n].at)
    }

    /// Returns the lifetime window of granule `g` if backed by `Turns`.
    fn turn(&self, g: u64) -> Option<Turn> {
        self.tiles[*self.of.get(&g)? as usize].who.iter().find(|(granule, _)| *granule == g).map(|(_, turn)| *turn)
    }

    /// Returns true if granule `g` is currently backed by turn-sharing.
    pub(super) fn contains(&self, g: u64) -> bool {
        self.of.contains_key(&g)
    }

    /// Removes granule `g` from its shared tile. Returns `false` if `g` was not in `Turns`.
    pub(super) fn leaves(&mut self, g: u64) -> bool {
        let Some(n) = self.of.remove(&g) else { return false };
        self.tiles[n as usize].who.retain(|(granule, _)| *granule != g);
        true
    }
}

impl Space {
    /// Enables or disables render-graph buffer turn-sharing (`LARP_POOL_SHARE=on`).
    pub(crate) fn takes_turns(&self, on: bool) {
        self.takes_turns.store(on, Relaxed);
    }

    pub(super) fn turn_of(&self, address: u64) -> Option<Turn> {
        if self.takes_turns.load(Relaxed) && crate::render::shared::allowed_by_queues() {
            crate::engine::pool::turn_of(address)
        } else {
            None
        }
    }

    /// Evicts any stale turn-shared granules in `[address, address + len)` whose previous pool layout or step window differs.
    pub(super) fn turns_end(&self, b: &mut Backing, address: u64, len: u64) -> Vec<u64> {
        if b.turns.of.is_empty() || !Self::holds(address, len) {
            return Vec::new();
        }
        let over = |g: &u64| b.turns.turn(*g).is_some_and(|had| Some(had) != self.turn_of((*g * GRANULE).max(address)));
        let gone: Vec<u64> = Self::touched(address, len).map(|(g, _)| g).filter(over).collect();
        for &g in &gone {
            b.turns.leaves(g);
            b.places.remove(&g);
            self.set_also_before(g, false);
        }
        if !gone.is_empty() {
            self.counts.given_back.fetch_add(gone.len() as u64 * GRANULE, Relaxed);
        }
        gone
    }

    /// Allocates or reuses a non-overlapping physical tile for granule `g` during `turn`.
    pub(super) fn tile_in_turns(&self, b: &mut Backing, g: u64, turn: Turn, from: &mut usize) -> Result<(u32, u32), String> {
        if let Some(tile) = b.turns.take(g, turn, from) {
            return Ok(tile);
        }
        let heap = self.heap_of(self.heap_bytes, UPLOAD, D3D12_HEAP_FLAG_CREATE_NOT_ZEROED)?;
        let n = b.vacant.pop_first().unwrap_or(b.heaps.len() as u32);
        match b.heaps.get_mut(n as usize) {
            Some(tiles) => *tiles = Tiles::whole(heap),
            None => b.heaps.push(Tiles::whole(heap)),
        }
        b.turns.tiles.extend((0..(self.heap_bytes / GRANULE) as u32).map(|t| Tile { at: (n, t), who: Vec::new() }));
        b.turns.take(g, turn, from).ok_or_else(|| "no tile".into())
    }

    pub(super) fn turns_line(&self) -> String {
        let b = self.lock();
        if b.turns.tiles.is_empty() {
            return String::new();
        }
        let used = b.turns.tiles.iter().filter(|t| !t.who.is_empty()).count() as u64;
        let of = |n: u64| n * GRANULE >> 20;
        format!(
            "; {} MiB of the engine's pool of buffers lie on {} MiB, in heaps of {}",
            of(b.turns.of.len() as u64),
            of(used),
            of(b.turns.tiles.len() as u64)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::pool;
    use crate::render::testgpu::Gpu;

    #[test]
    fn a_tile_is_shown_twice_only_where_nobody_needs_both() {
        let mut turns = Turns { tiles: (0..4).map(|t| Tile { at: (7, t), who: Vec::new() }).collect(), of: HashMap::new() };
        let take = |turns: &mut Turns, gs: std::ops::Range<u64>, steps, round| {
            let mut from = 0;
            gs.map(|g| turns.take(g, (steps, round), &mut from).map(|t| t.1)).collect::<Vec<_>>()
        };
        assert_eq!(take(&mut turns, 0..2, [1, 3], 1), [Some(0), Some(1)]);
        assert_eq!(take(&mut turns, 10..12, [3, 5], 1), [Some(2), Some(3)]);
        assert_eq!(take(&mut turns, 20..23, [4, 6], 1), [Some(0), Some(1), None]);
        assert_eq!(take(&mut turns, 30..34, [6, 6], 1), [Some(2), Some(3), None, None]);
        assert!(turns.leaves(20) && !turns.leaves(20) && !turns.leaves(99));
        assert_eq!(take(&mut turns, 40..41, [6, 7], 1), [Some(0)]);
        // Re-layout round 2 can reuse tiles while round 1 is still draining.
        assert_eq!(take(&mut turns, 50..54, [1, 9], 2), [Some(0), Some(1), Some(2), Some(3)]);
    }

    /// Two buffers with disjoint render-graph lifetimes share the exact same physical tiles on the GPU,
    /// while a concurrent buffer gets disjoint tiles and re-layouts (same or new address) stay sound.
    #[test]
    fn buffers_of_the_pool_lie_over_one_another() {
        let Some(gpu) = Gpu::get() else { return };
        let _one = pool::ONE.lock().unwrap_or_else(|e| e.into_inner());
        let space = Space::new(&gpu.device).expect("the space");
        space.takes_turns(true);
        let at = 0x7B_0000_0000u64;
        let all = [([1u32, 2], 3u64), ([3, 4], 5), ([2, 3], 2), ([0, 9], 1)];
        let mut next = at;
        let place = |&(steps, n): &([u32; 2], u64)| {
            next += n * GRANULE;
            (next - n * GRANULE, n * GRANULE, steps)
        };
        let laid: Vec<_> = all.iter().map(place).collect();
        pool::comes(laid.clone(), 1);
        laid.iter().for_each(|&(address, len, _)| assert_eq!(space.hold(address, len), Ok(false)));
        let places = |n: usize| -> Vec<(u32, u32)> {
            let b = space.lock();
            (0..laid[n].1 / GRANULE).map(|g| b.places[&(laid[n].0 / GRANULE + g)]).collect()
        };
        assert_eq!(places(0)[..], places(1)[..3], "disjoint step buffers share physical tiles");
        assert!(places(2).iter().all(|t| !places(0).contains(t) && !places(1).contains(t)), "overlapping step buffer gets disjoint tiles");
        assert_ne!(places(3)[0].0, places(0)[0].0, "whole-frame buffer stays in regular heaps");
        let words = |n: u32| (0..64u32).flat_map(|i| (i * 7 + n).to_le_bytes()).collect::<Vec<u8>>();
        let read = |n: usize| {
            let (buffer, at) = space.place(laid[n].0 + 2 * GRANULE).unwrap();
            gpu.read_buffer(buffer, at, 256)
        };
        for round in 0..3u32 {
            for n in 0..2 {
                let (buffer, at) = space.place(laid[n].0 + 2 * GRANULE).unwrap();
                gpu.write_buffer(buffer, at, &words(round * 10 + n as u32));
                assert_eq!(read(n), words(round * 10 + n as u32));
            }
            assert_eq!(read(0), read(1), "both addresses map to the same physical tile");
        }
        assert_eq!(space.turns_line(), format!("; 0 MiB of the engine's pool of buffers lie on 0 MiB, in heaps of {}", HEAP >> 20));
        // Re-layout at a new address while old buffers are still held reuses the same tiles cleanly.
        let old = places(0);
        let anew = at + 0x1000_0000;
        pool::comes(vec![(anew, 3 * GRANULE, [1, 2]), (anew + 3 * GRANULE, GRANULE, [0, 9])], 2);
        space.hold(anew, 3 * GRANULE).unwrap();
        let now: Vec<_> = (0..3).map(|g| space.lock().places[&(anew / GRANULE + g)]).collect();
        assert_eq!(now, old);
        laid.iter().for_each(|&(address, len, _)| space.let_go(address, len));
        (0..FRAMES + 1).for_each(|_| space.frame());
        assert_eq!(space.lock().turns.of.len(), 3);
        assert!(space.backed(anew, 3 * GRANULE) && !space.backed(laid[1].0, 1));
        // Re-layout at the SAME address with no pool entry moves granules cleanly to regular heaps (`turns_end`).
        pool::comes(Vec::new(), 3);
        space.let_go(anew, 3 * GRANULE);
        space.hold(anew, 3 * GRANULE).unwrap();
        assert!(Space::touched(anew, 3 * GRANULE).all(|(g, _)| space.lock().turns.turn(g).is_none()));
        assert!(space.backed(anew, 3 * GRANULE));
        // Multi-buffer span in a single `hold(address, len)` assigns each granule its own buffer turn (and excludes full-frame neighbors).
        let span = at + 0x2000_0000;
        pool::comes(
            vec![
                (span, 2 * GRANULE, [10, 20]),
                (span + 2 * GRANULE, 2 * GRANULE, [30, 40]),
                (span + 4 * GRANULE, GRANULE, [0, 100]),
            ],
            4,
        );
        space.hold(span, 5 * GRANULE).unwrap();
        {
            let b = space.lock();
            assert_eq!(b.turns.turn(span / GRANULE), Some(([10, 20], 4)));
            assert_eq!(b.turns.turn(span / GRANULE + 1), Some(([10, 20], 4)));
            assert_eq!(b.turns.turn(span / GRANULE + 2), Some(([30, 40], 4)));
            assert_eq!(b.turns.turn(span / GRANULE + 3), Some(([30, 40], 4)));
            assert_eq!(b.turns.turn(span / GRANULE + 4), None, "full-frame neighbor must not inherit preceding turn");
        }
        space.let_go(span, 5 * GRANULE);
        pool::comes(Vec::new(), 0);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}
