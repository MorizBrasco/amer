// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Tequila / Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! On-demand 2 MiB VRAM backing for the engine's 45–120 MiB hair strand buffer (`LARP_PC_DYNAMIC_HAIR=0` backs all at once).
//!
//! The engine allocates one 90 MiB buffer (45–120 MiB by setting) for visible hair strands, but typically uses only
//! 0–6 MiB on the street and ~20 MiB in dense crowds. Each frame it deals out `PARTS` sub-ranges; we back each 2 MiB
//! piece on demand right after `deal` before command recording references the new range, keeping the buffer's single
//! virtual address intact and marking every backed piece `card_writes` so cold compaction / L0 spill never touches it.
//!
//! Credits: engine part layout discovered by recompdev#634; piece-wise backing design from Tequila v2.0.0.
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::{STATE, listening};
use crate::render::buffers::Buffers;
use crate::render::space::{STEP, Space};
use crate::system::{memory, pieces};
use crate::title::get;

/// Engine function that creates the hair strand buffer and publishes `POINTER`.
const MAKE: usize = 0x0570_1E00;
const MAKE_BYTES: &[u8] = &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x60];
/// Engine function that partitions the hair strand buffer each frame.
const DEAL: usize = 0x00C1_E9B0;
const DEAL_BYTES: &[u8] = &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20];
/// Engine globals: pointer to the buffer object and the 7 `(offset, size)` sub-ranges dealt for this frame.
const POINTER: usize = 0x07C1_77F0;
const DEALT: usize = 0x07C1_7800;
const PARTS: usize = 7;
/// Code-signature anchors verifying the writes to `POINTER`, first part, and last part.
const CODE: &[(usize, &[u8])] = &[
    (0x0570_1E63, &[0x48, 0x89, 0x05, 0x86, 0x59, 0x51, 0x02]),
    (0x00C1_EAF5, &[0xC7, 0x05, 0x01, 0x8D, 0xFF, 0x06, 0x00, 0x00, 0x00, 0x00]),
    (0x00C1_EBEA, &[0x89, 0x05, 0x44, 0x8C, 0xFF, 0x06]),
];

/// Valid hair strand buffer sizes (engine function at `+0xCB_D480`).
const SIZES: [u64; 4] = [45 << 20, 60 << 20, 90 << 20, 120 << 20];
/// Raw 4-byte SRV+UAV buffer descriptor fields.
const STRIDE: u16 = 4;
const BIND: u16 = 0x88;
const RAW: u16 = 0x1380;
const FORM: u16 = 0x1F80;

/// Backing piece granularity (matches a 2 MiB tight Space heap).
const PIECE: u64 = 2 << 20;
/// Backoff frames after an allocation failure before retrying.
const LATER: u32 = 30;

type Parts = [[u32; 2]; PARTS];

fn enabled_from(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

fn count(len: u64) -> u32 {
    len.div_ceil(PIECE) as u32
}

/// Bitmask with one bit per `PIECE` in `len`.
fn all(len: u64) -> u64 {
    u64::MAX >> (64 - count(len))
}

/// Pieces touched by the frame's non-empty dealt ranges. `None` if any range escapes `len`.
fn touched(parts: &Parts, len: u64) -> Option<u64> {
    parts.iter().filter(|part| part[1] != 0).try_fold(0, |pieces, &[begins, bytes]| {
        let (begins, end) = (u64::from(begins), u64::from(begins) + u64::from(bytes));
        (end <= len).then(|| (begins / PIECE..=(end - 1) / PIECE).fold(pieces, |pieces, i| pieces | 1 << i))
    })
}

/// Rounds requests to aligned pairs of pieces (`4 MiB`) to reduce mapping frequency.
fn by_twos(pieces: u64, len: u64) -> u64 {
    const EVEN: u64 = 0x5555_5555_5555_5555;
    (pieces | (pieces & EVEN) << 1 | (pieces >> 1) & EVEN) & all(len)
}

/// Initial working set (16 MiB) covering start, middle, and ping-pong end regions at boot.
fn at_first(len: u64) -> u64 {
    let (middle, last) = (len / 2 / PIECE, u64::from(count(len)) - 1);
    (0b1111 | 0b11 << middle | 1 << last | 1 << (last - 1)) & all(len)
}

/// Contiguous `(start_piece, count)` runs in a bitmask.
fn runs(mut pieces: u64) -> impl Iterator<Item = (u64, u64)> {
    std::iter::from_fn(move || {
        let from = (pieces != 0).then(|| pieces.trailing_zeros())?;
        let n = (pieces >> from).trailing_ones();
        pieces &= !((u64::MAX >> (64 - n)) << from);
        Some((from.into(), n.into()))
    })
}

struct Hair {
    object: usize,
    address: u64,
    len: u64,
    held: u64,
    holds: Vec<(u64, u64)>,
    beside: bool,
    whole: bool,
    wait: u32,
}

impl Hair {
    fn new(object: usize, address: u64, len: u64, beside: bool) -> Hair {
        Hair { object, address, len, held: 0, holds: Vec::new(), beside, whole: false, wait: 0 }
    }

    /// Backs newly needed pieces in local VRAM and marks them `card_writes` so `space_compact` never touches them.
    fn hold(&mut self, space: &Space, pieces: u64) -> Result<(), String> {
        for (from, n) in runs(pieces & !self.held) {
            let (at, bytes) = (self.address + from * PIECE, (n * PIECE).min(self.len - from * PIECE));
            space.hold_on_card(at, bytes)?;
            self.holds.push((at, bytes));
            self.held |= (u64::MAX >> (64 - n)) << from;
            if self.beside {
                // SAFETY: permanent committed processor memory (`first_bytes`); card backing was just mapped.
                unsafe { space.write(at, at as *const u8, bytes)? };
            }
        }
        Ok(())
    }

    fn let_go(&mut self, space: &Space) {
        self.holds.drain(..).for_each(|(at, bytes)| space.let_go(at, bytes));
        self.held = 0;
    }

    fn dealt(&mut self, space: &Space, parts: &Parts) {
        if !self.whole {
            let why = match touched(parts, self.len) {
                None => Some(format!("a part ends outside: {parts:x?}")),
                Some(_) if space.any_shown(self.address, self.len) => Some("the processor sees some of it".into()),
                Some(_) => None,
            };
            if let Some(why) = why {
                tracing::warn!("PC renderer: hair: falling back to full buffer backing: {why}");
                self.whole = true;
            }
        }
        let wanted = match touched(parts, self.len) {
            Some(pieces) if !self.whole => pieces,
            _ => all(self.len),
        };
        if wanted & !self.held == 0 {
            return;
        }
        if self.wait != 0 {
            self.wait -= 1;
            return;
        }
        match self.hold(space, by_twos(wanted, self.len)) {
            Ok(()) => tracing::info!(
                "PC renderer: hair: {} of {} MiB backed ({} MiB non-local)",
                self.mib(),
                self.len >> 20,
                self.beside_card(space),
            ),
            Err(why) => {
                self.wait = LATER;
                tracing::warn!(
                    why,
                    "PC renderer: hair: could not back new piece, {} of {} MiB currently backed",
                    self.mib(),
                    self.len >> 20,
                );
            }
        }
    }

    fn beside_card(&self, space: &Space) -> u64 {
        self.holds.iter().map(|&(at, bytes)| space.beside_card(at, bytes)).sum::<u64>() >> 20
    }

    fn mib(&self) -> u64 {
        self.holds.iter().map(|(_, bytes)| bytes).sum::<u64>() >> 20
    }
}

static HAIR: Mutex<Option<Hair>> = Mutex::new(None);
static O_MAKE: AtomicUsize = AtomicUsize::new(0);
static O_DEAL: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static MAKING: Cell<bool> = const { Cell::new(false) };
}

fn hair() -> MutexGuard<'static, Option<Hair>> {
    HAIR.lock().unwrap_or_else(PoisonError::into_inner)
}

/// # Safety
/// `object` is a live engine buffer object for the call.
unsafe fn looks_right(object: usize) -> Option<(u64, u64)> {
    // SAFETY: the caller's.
    unsafe {
        let stride = get::<u16>(object + 0xc) & 0xfff;
        let len = u64::from(get::<u32>(object + 8)) * u64::from(stride);
        let right = stride == STRIDE && SIZES.contains(&len) && get::<u16>(object + 0xe) == BIND && get::<u16>(object + 0x10) & FORM == RAW;
        right.then(|| (get(object + 0x18), len))
    }
}

/// Whether `object` just created on this thread is the hair strand buffer and was taken for piece-wise backing.
pub(super) fn taken(object: usize) -> bool {
    let mut is = false;
    if MAKING.get() {
        // SAFETY: only set around `make`; `object` is a live buffer object just created by the engine.
        listening("the hair's buffer", |s| is = unsafe { take(&mut hair(), object, &s.r.space, &s.buffers, first_bytes) });
    }
    is
}

/// Whether `address..address+len` has initial processor bytes to seed new pieces, or lives in the GPU-only render-target pool (`Some(false)`).
/// `None` if the memory may be unmapped later.
fn first_bytes(address: u64, len: u64) -> Option<bool> {
    if memory::pool_range_of(address as usize).is_some() {
        Some(false)
    } else {
        pieces::committed(address as usize, len as usize).then_some(true)
    }
}

/// # Safety
/// As [`looks_right`].
unsafe fn take(hair: &mut Option<Hair>, object: usize, space: &Space, buffers: &Buffers, first: impl FnOnce(u64, u64) -> Option<bool>) -> bool {
    // SAFETY: the caller's.
    let Some((address, len)) = (unsafe { looks_right(object) }) else { return false };
    if hair.as_ref().is_some_and(|h| (h.object, h.address, h.len) == (object, address, len)) {
        return true;
    }
    let first = first(address, len);
    let why = if !Space::holds(address, len) || address / STEP != (address + len - 1) / STEP {
        Some("over the end of a window")
    } else if first.is_none() {
        Some("in memory that may go")
    } else if space.in_arena(address) {
        Some("in the frames' data")
    } else if space.any_shown(address, len) {
        Some("where the card sees the processor's memory")
    } else {
        None
    };
    let (None, Some(beside)) = (why, first) else {
        tracing::warn!(
            "PC renderer: hair: {} MiB at {address:#x} lie {}, backing as a whole",
            len >> 20,
            why.unwrap_or_default(),
        );
        return false;
    };
    // Any piece that still shows a retired tile from a previous allocation is backed immediately with fresh memory.
    let old = (0..u64::from(count(len)))
        .filter(|i| !space.shows_nothing(address + i * PIECE, PIECE.min(len - i * PIECE)))
        .fold(0, |old, i| old | 1 << i);
    let mut new = Hair::new(object, address, len, beside);
    if let Err(why) = new.hold(space, at_first(len) | old) {
        tracing::warn!(why, "PC renderer: hair: could not back initial pieces");
        new.let_go(space);
        return false;
    }
    buffers.released(object);
    tracing::info!(
        "PC renderer: hair: {} of {} MiB at {address:#x} backed on-demand ({} MiB non-local; LARP_PC_DYNAMIC_HAIR=0 disables)",
        new.mib(),
        len >> 20,
        new.beside_card(space),
    );
    if let Some(mut old) = hair.replace(new) {
        old.let_go(space);
    }
    true
}

extern "system" fn make(a: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: original engine function with its own arguments.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { std::mem::transmute(O_MAKE.load(Ordering::Acquire)) };
    MAKING.set(true);
    let result = original(a, b, c, d);
    MAKING.set(false);
    listening("the hair's buffer", |s| {
        let mut hair = hair();
        // SAFETY: engine global just written on this thread.
        let now = unsafe { get::<usize>(s.base + POINTER) };
        if let Some(mut old) = hair.take_if(|h| h.object != now) {
            old.let_go(&s.r.space);
        }
    });
    result
}

extern "system" fn deal(a: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: original engine function with its own arguments.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { std::mem::transmute(O_DEAL.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    listening("the hair's parts", |s| {
        let mut hair = hair();
        // SAFETY: engine globals just written on this thread.
        let (now, parts) = unsafe { (get::<usize>(s.base + POINTER), get::<Parts>(s.base + DEALT)) };
        if let Some(h) = hair.as_mut().filter(|h| h.object == now) {
            h.dealt(&s.r.space, &parts);
        }
    });
    result
}

/// Installs the hair buffer detours if enabled and all engine code anchors match.
///
/// # Safety
/// The image at `base` is mapped permanently and none of its code runs yet.
pub(super) unsafe fn install(base: usize) {
    if STATE.get().is_none() || !enabled_from(std::env::var("LARP_PC_DYNAMIC_HAIR").ok().as_deref()) {
        return;
    }
    // SAFETY: mapped code of the image.
    let other = CODE.iter().find(|(at, code)| unsafe { std::slice::from_raw_parts((base + at) as *const u8, code.len()) } != *code);
    if let Some((at, _)) = other {
        tracing::warn!("PC renderer: hair: other code at +{at:#x}, keeping full buffer backing");
        return;
    }
    // SAFETY: caller's guarantee; prologues are whole instructions verified by `detour`.
    let done = unsafe {
        larp_loader::detour(base + DEAL, DEAL_BYTES, &[], deal as *const () as usize, &O_DEAL)
            .and_then(|()| larp_loader::detour(base + MAKE, MAKE_BYTES, &[], make as *const () as usize, &O_MAKE))
    };
    match done {
        Ok(()) => tracing::info!("PC renderer: hair: on-demand 2 MiB VRAM backing installed (LARP_PC_DYNAMIC_HAIR=0 disables)"),
        Err(e) => tracing::warn!("PC renderer: hair: keeping full buffer backing: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering::Relaxed;

    use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree};

    use super::*;
    use crate::render::testgpu::Gpu;

    const LEN: u64 = 90 << 20;
    const MIB: u32 = 1 << 20;

    fn parts(some: &[[u32; 2]]) -> Parts {
        let mut parts = Parts::default();
        parts[..some.len()].copy_from_slice(some);
        parts
    }

    fn object(address: u64, len: u64, stride: u16, bind: u16, flags: u16) -> Box<[u64; 9]> {
        let mut o = Box::new([0u64; 9]);
        o[1] = len / u64::from(stride) | u64::from(stride) << 32 | u64::from(bind) << 48;
        o[2] = u64::from(flags);
        o[3] = address;
        o
    }

    fn at(o: &[u64; 9]) -> usize {
        o.as_ptr() as usize
    }

    #[test]
    fn env_switch_defaults_on_and_honors_disable() {
        assert!([None, Some(""), Some("1"), Some("on")].into_iter().all(enabled_from));
        assert!([Some("0"), Some("off"), Some("FALSE"), Some(" no ")].into_iter().all(|v| !enabled_from(v)));
    }

    #[test]
    fn parts_at_the_start_in_the_middle_and_at_the_end_name_their_pieces() {
        assert_eq!(touched(&Parts::default(), LEN), Some(0), "nobody has hair");
        assert_eq!(touched(&parts(&[[0, 2 * MIB + 1], [88 * MIB - 1, 2 * MIB + 1]]), LEN), Some(0b11 | 0b11 << 43));
        assert_eq!(touched(&parts(&[[88 * MIB, 2 * MIB], [0, 2 * MIB], [45 * MIB, MIB + 1]]), LEN), Some(1 | 0b11 << 22 | 1 << 44));
        assert_eq!(touched(&parts(&[[90 * MIB, 0]]), LEN), Some(0), "an empty part lies nowhere");
        assert_eq!(touched(&parts(&[[89 * MIB, MIB + 1]]), LEN), None);
        assert_eq!(touched(&parts(&[[u32::MAX, u32::MAX]]), LEN), None);
    }

    #[test]
    fn memory_comes_by_twos_and_never_past_the_end() {
        assert_eq!(by_twos(0, LEN), 0);
        assert_eq!(by_twos(0b1, LEN), 0b11);
        assert_eq!(by_twos(0b1000, LEN), 0b1100);
        assert_eq!(by_twos(1 << 44, LEN), 1 << 44, "the last of 45 has no neighbour");
        for len in SIZES {
            assert_eq!(all(len).count_ones(), count(len));
            assert_eq!(by_twos(all(len), len), all(len));
            assert_eq!(at_first(len) & !all(len), 0);
            assert!(at_first(len) & 1 << (count(len) - 1) != 0 && at_first(len).count_ones() <= 8);
        }
    }

    #[test]
    fn runs_are_the_same_bits() {
        assert_eq!(runs(0).count(), 0);
        assert_eq!(runs(0b1011 | 1 << 63).collect::<Vec<_>>(), [(0, 2), (3, 1), (63, 1)]);
        assert_eq!(runs(u64::MAX).collect::<Vec<_>>(), [(0, 64)]);
    }

    #[test]
    fn only_what_looks_as_it_always_does_is_taken_for_it() {
        const AT: u64 = 0x1_6452_0000;
        // SAFETY: objects of the test's.
        let looks = |o: Box<[u64; 9]>| unsafe { looks_right(at(&o)) };
        for len in SIZES {
            assert_eq!(looks(object(AT, len, 4, BIND, 0x1385)), Some((AT, len)));
        }
        for other in [
            object(AT, 89 << 20, 4, BIND, 0x1385),
            object(AT, LEN, 36, BIND, 0x1385),
            object(AT, LEN, 4, 0x80, 0x1385),
            object(AT, LEN, 4, BIND, 0x1505),
        ] {
            assert_eq!(looks(other), None);
        }
    }

    #[test]
    fn a_piece_has_memory_from_the_first_part_in_it_until_the_buffer_goes() {
        let Some(gpu) = Gpu::get() else { return };
        // SAFETY: a reservation of the test's own: an address the processor has no memory at.
        let memory = unsafe { VirtualAlloc(None, 2 * LEN as usize, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!memory.is_null());
        let (from, seam) = (memory as u64, (memory as u64).next_multiple_of(STEP));
        let address = if from + LEN <= seam || from == seam { from } else { seam };
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        let buffers = Buffers::new(space.clone(), Box::new(|_| {}), Box::new(|_, _| {}));
        let it = object(address, LEN, 4, BIND, 0x1385);
        let backed = || space.counts.backed.load(Relaxed);
        let mib = |n: u64| address + (n << 20);
        let mut hair = None;
        // SAFETY: objects of the test's.
        unsafe {
            let over = object(STEP - (1 << 20), LEN, 4, BIND, 0x1385);
            assert!(!take(&mut hair, at(&over), &space, &buffers, |_, _| Some(false)) && hair.is_none(), "over the end of a window");
            assert!(!take(&mut hair, at(&it), &space, &buffers, |_, _| None) && hair.is_none() && backed() == 0);
            assert!(take(&mut hair, at(&it), &space, &buffers, |_, _| Some(false)));
        }
        assert_eq!(backed(), 16 << 20);
        assert!(space.backed(address, 8 << 20) && space.backed(mib(45), 1 << 20) && space.backed(mib(86), 4 << 20));
        assert!(!space.backed(address, LEN) && !space.backed(mib(8), 4));
        // Backed hair pieces MUST be marked `card_writes` (`only_ours().is_none()`) so `space_compact` / L0 spill never touches them.
        assert!(space.only_ours(address, 4).is_none() && space.only_ours(mib(86), 4).is_none());

        assert_eq!(space.show(address, LEN, crate::render::space::Wants::Always("a test")), Ok(false));

        let h = hair.as_mut().unwrap();
        h.dealt(&space, &parts(&[[0, MIB], [89 * MIB, MIB]]));
        assert_eq!(backed(), 16 << 20, "it was there");
        h.dealt(&space, &parts(&[[0, 9 * MIB]]));
        assert_eq!(backed(), 20 << 20);
        assert!(space.only_ours(mib(8), 4).is_none(), "newly grown hair piece is also card_writes-protected");
        h.dealt(&space, &parts(&[]));
        assert!(space.backed(mib(8), 4 << 20) && !h.whole, "and stays");

        // SAFETY: objects of the test's.
        assert!(unsafe { take(&mut hair, at(&it), &space, &buffers, |_, _| Some(false)) } && backed() == 20 << 20, "made again at the same place");

        let h = hair.as_mut().unwrap();
        h.dealt(&space, &parts(&[[89 * MIB, 2 * MIB]]));
        assert!(h.whole && space.backed(address, LEN) && backed() == LEN, "a part outside: all of it");
        h.let_go(&space);
        hair = None;
        (0..10).for_each(|_| space.frame());
        assert!(!space.backed(address, 4) && !space.backed(mib(89), 4));
        let clean = space.shows_nothing(address, LEN);
        // SAFETY: as above.
        assert!(unsafe { take(&mut hair, at(&it), &space, &buffers, |_, _| Some(false)) });
        assert!(clean || space.backed(mib(8), 4) && space.backed(mib(20), 4));
        drop((hair, buffers, space));
        // SAFETY: the test's own reservation, which nobody uses any more.
        unsafe { VirtualFree(memory, 0, MEM_RELEASE).expect("given back") };
    }

    #[test]
    fn a_piece_begins_with_the_processors_bytes_where_there_are_some() {
        let Some(gpu) = Gpu::get() else { return };
        // SAFETY: memory of the test's own.
        let memory = unsafe { VirtualAlloc(None, 2 * LEN as usize, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!memory.is_null());
        let (from, seam) = (memory as u64, (memory as u64).next_multiple_of(STEP));
        let address = if from + LEN <= seam || from == seam { from } else { seam };
        let mib = |n: u64| address + (n << 20);
        for n in [0, 8, 20, 89] {
            // SAFETY: inside the memory above.
            unsafe { (mib(n) as *mut u64).write(0x1234_5678 + n) };
        }
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        let buffers = Buffers::new(space.clone(), Box::new(|_| {}), Box::new(|_, _| {}));
        // SAFETY: card memory that the processor can read.
        let on_card = |n: u64| space.pointer(mib(n)).map(|p| unsafe { p.cast::<u64>().read() });
        let it = object(address, LEN, 4, BIND, 0x1385);
        let mut hair = None;
        // SAFETY: an object of the test's.
        assert!(unsafe { take(&mut hair, at(&it), &space, &buffers, |_, _| Some(true)) });
        assert_eq!([on_card(0), on_card(8), on_card(20), on_card(89)], [Some(0x1234_5678), None, None, Some(0x1234_5678 + 89)]);

        assert_eq!(space.show(address, LEN, crate::render::space::Wants::Always("a test")), Ok(false));
        assert!(!space.any_shown(address, LEN));

        let h = hair.as_mut().unwrap();
        h.dealt(&space, &parts(&[[0, 9 * MIB]]));
        assert_eq!([on_card(8), on_card(20)], [Some(0x1234_5678 + 8), None]);
        assert!(!h.whole && space.pointer(mib(8)) != Some(mib(8) as *mut u8), "the card's own");
        h.let_go(&space);
        drop((hair, buffers, space));
        // SAFETY: the test's own memory, which nobody uses any more.
        unsafe { VirtualFree(memory, 0, MEM_RELEASE).expect("given back") };
    }
}
