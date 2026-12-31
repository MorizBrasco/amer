// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Room in the card's memory for rows on their way to the title's processor ("What the processor reads" in docs/PC_RENDER.md).
//!
//! What a list of a compute queue wrote goes to the title's memory right behind it, and that way leads over the bus: ~0.17 ms at the end of a list
//! while the graphics queue stands and waits for the list's word. So the list only puts the rows here on local VRAM (~0.07 ms), and a list behind
//! the word ([`super::submit::Order::Late`]) carries them over PCIe asynchronously after the graphics queue is unblocked.
//!
//! Adapted from Tequila `shelf.rs` (GPL-3.0-or-later).
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;

use super::sheet;

/// Bytes of it: ~2.7 MiB go this way in a frame, and up to four frames are in flight.
const SHELF: u64 = 16 << 20;
/// Where rows may begin.
const STEP: u64 = D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as u64;

/// Whether rows go this way (`LARP_PC_RENDER_ROWS_LATE=0`: the list that wrote them carries them itself, in front of its word).
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PC_RENDER_ROWS_LATE").map_or(true, |v| v.trim() != "0"))
}

struct Piece {
    id: u64,
    from: u64,
    to: u64,
    over: bool,
}

/// Pieces one behind the other, around the end: the oldest goes first.
struct Ring {
    len: u64,
    next: u64,
    ids: u64,
    going: VecDeque<Piece>,
}

impl Ring {
    fn take(&mut self, len: u64) -> Option<(u64, u64)> {
        let len = len.max(1).next_multiple_of(STEP);
        let from = match self.going.front().map(|p| p.from) {
            None if len <= self.len => 0,
            Some(oldest) if self.next > oldest && self.next + len <= self.len => self.next,
            // (Never up to the oldest: then it would look as if there were none.)
            Some(oldest) if self.next > oldest && len < oldest => 0,
            Some(oldest) if self.next < oldest && self.next + len < oldest => self.next,
            _ => return None,
        };
        self.next = from + len;
        self.ids += 1;
        self.going.push_back(Piece { id: self.ids, from, to: self.next, over: false });
        Some((self.ids, from))
    }

    fn over(&mut self, id: u64) {
        if let Some(p) = self.going.iter_mut().find(|p| p.id == id) {
            p.over = true;
        }
        while self.going.front().is_some_and(|p| p.over) {
            self.going.pop_front();
        }
    }

    fn used(&self) -> u64 {
        self.going.iter().map(|p| p.to - p.from).sum()
    }
}

/// A piece of the shelf. It is free again when this goes: with the list that reads it ([`super::recorder::Open::holds`]).
pub(crate) struct Room {
    ring: Arc<Mutex<Ring>>,
    id: u64,
}

impl Drop for Room {
    fn drop(&mut self) {
        lock(&self.ring).over(self.id);
    }
}

fn lock(ring: &Mutex<Ring>) -> MutexGuard<'_, Ring> {
    ring.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) struct Shelf {
    /// Made when it is needed first: without asynchronous compute it never is.
    buffer: OnceLock<Option<ID3D12Resource>>,
    ring: Arc<Mutex<Ring>>,
    /// Rows that went this way, that found no room, and that were written more than once in a frame.
    pub(crate) went: AtomicU64,
    pub(crate) full: AtomicU64,
    pub(crate) twice: AtomicU64,
}

impl Default for Shelf {
    fn default() -> Self {
        let ring = Arc::new(Mutex::new(Ring { len: SHELF, next: 0, ids: 0, going: VecDeque::new() }));
        Shelf { buffer: OnceLock::new(), ring, went: AtomicU64::new(0), full: AtomicU64::new(0), twice: AtomicU64::new(0) }
    }
}

impl Shelf {
    /// Room for so many bytes of rows: until when, in which buffer, and where. `None`: there is none now.
    pub(crate) fn take(&self, device: &ID3D12Device, len: u64) -> Option<(Room, &ID3D12Resource, u64)> {
        let made = || sheet::buffer(device, SHELF, D3D12_HEAP_TYPE_DEFAULT).inspect_err(|why| tracing::warn!(why, "PC renderer: no room for rows on their way")).ok();
        let buffer = self.buffer.get_or_init(made).as_ref()?;
        let taken = lock(&self.ring).take(len);
        let count = if taken.is_some() { &self.went } else { &self.full };
        count.fetch_add(1, Relaxed);
        let (id, at) = taken?;
        Some((Room { ring: self.ring.clone(), id }, buffer, at))
    }

    /// So many bytes of it are taken.
    pub(crate) fn used(&self) -> u64 {
        lock(&self.ring).used()
    }

    /// For the log.
    pub(crate) fn line(&self) -> String {
        let [went, full, twice] = [&self.went, &self.full, &self.twice].map(|n| n.load(Relaxed));
        if went + full + twice == 0 {
            return String::new();
        }
        let used = self.used() >> 10;
        format!("; {went} of a compute queue's went behind its word, {full} found no room for that, {twice} were not the first of a frame, {used} KiB are on their way")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rooms_never_meet_and_come_back_in_any_order() {
        let mut r = Ring { len: 16 * STEP, next: 0, ids: 0, going: VecDeque::new() };
        assert_eq!(r.take(17 * STEP), None);
        let mut held: Vec<(u64, u64, u64)> = Vec::new();
        let (mut seed, mut refused) = (7u64, 0);
        for n in 0..20_000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let len = 1 + (seed >> 33) % (6 * STEP);
            if (seed >> 60) < 9 {
                if let Some((id, from)) = r.take(len) {
                    let to = from + len;
                    assert!(to <= r.len && from.is_multiple_of(STEP), "{n}: {from} to {to}");
                    assert!(held.iter().all(|&(_, a, b)| to <= a || b <= from), "{n}: {from} to {to} of {held:?}");
                    held.push((id, from, to));
                } else {
                    refused += 1;
                }
            } else if !held.is_empty() {
                let (id, ..) = held.swap_remove((seed >> 20) as usize % held.len());
                r.over(id);
            }
        }
        assert!(refused > 100, "it was never full");
        held.iter().for_each(|h| r.over(h.0));
        assert_eq!((r.used(), r.take(16 * STEP).map(|t| t.1)), (0, Some(0)));
    }
}
