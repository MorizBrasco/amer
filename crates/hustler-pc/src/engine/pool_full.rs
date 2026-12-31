// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! A take from one of the game's pools of elements that comes back empty instead of ending the game.
//!
//! The take (+0xC32580) pops the pool's free list and makes an element there. With no element left, or for a pool whose storage was never made, it runs
//! `int3` at +0xC32642 and the process ends with `0x80000003`. Its other way out, for a key it does not know, returns 0, and every caller already checks
//! for that (+0x665418, +0x6655F4, +0x1BD8CCD, +0x549D228). The trap becomes a jump to that way out. `LARP_PC_GAME_GUARDS=0` leaves the trap.
//!
//! From Suspect Classic (`apps/suspect/src/poolfull.rs`), on 2026-12-28, without its count of the empty takes.
use crate::engine::title_code::{self, Site};

/// The take's entry.
const TAKE: Site = Site { at: 0xC3_2580, bytes: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53] };
/// `xor edi, edi; jmp` to the epilogue (the way out with 0), the trap, and the `xor edi, edi` behind it.
const TRAP: Site = Site { at: 0xC3_263B, bytes: &[0x31, 0xFF, 0xE9, 0xA6, 0x00, 0x00, 0x00, 0xCC, 0x31, 0xFF] };
/// The trap is `jmp` back to the first `xor`. (What followed it was only reached past the trap.)
const TURNED: [u8; 10] = [0x31, 0xFF, 0xE9, 0xA6, 0x00, 0x00, 0x00, 0xEB, 0xF7, 0xCC];
const SITES: [&Site; 2] = [&TAKE, &TRAP];

/// # Safety
/// `base` is the mapped program of the build, of which nothing runs yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: by contract.
    unsafe {
        title_code::compare(base, &SITES)?;
        larp_loader::patch(base + TRAP.at, TRAP.bytes, &TURNED).map_err(|e| e.to_string())
    }
}

/// Call before the game runs.
pub(super) fn install(base: usize) {
    // SAFETY: the mapped program of the build, before any thread of the game runs.
    title_code::guard(title_code::GUARDS, "a take from a full pool", "it ends the game at +0xc32642", || unsafe { place(base) });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::title_code::image::Image;

    const WINDOW: usize = 0x5F;
    const BUILT: usize = 0x69;
    const DONE: usize = 0x10C;

    /// A take in the shape of the game's, `take(pool) -> element or 0`, around the bytes at [`TRAP`]: the same pop of the free list and the same two
    /// branches to the trap (an empty list, no storage), what makes an element, and the epilogue where the way out lands.
    fn image() -> Image {
        let head: &[u8] = &[
            0x57, 0x31, 0xFF, 0x48, 0x8B, 0x41, 0x20, 0x3D, 0xFE, 0xFF, 0x01, 0x00, 0x74, 0x58, 0x4C, 0x8B, 0x59, 0x28, 0x41, 0x89, 0xC1, 0x49, 0x89, 0xC2, 0x89, 0xC2, 0x49, 0xB8,
            0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x4D, 0x21, 0xC2, 0x47, 0x8B, 0x1C, 0x8B, 0x41, 0x81, 0xE3, 0xFF, 0xFF, 0x01, 0x00, 0x4D, 0x09, 0xD3, 0xF0, 0x4C, 0x0F,
            0xB1, 0x59, 0x20, 0x75, 0xCA, 0xF0, 0xFF, 0x41, 0x10, 0x8B, 0x41, 0x30, 0x4C, 0x8B, 0x41, 0x28, 0x43, 0x09, 0x04, 0x88, 0x48, 0x8B, 0x39, 0x48, 0x85, 0xFF, 0x74, 0x12,
            0x8B, 0x41, 0x08, 0x0F, 0xAF, 0xC2, 0x48, 0x01, 0xC7, 0xEB, 0x0A,
        ];
        assert_eq!(head.len(), WINDOW);
        let image = Image::new(&SITES);
        let start = TRAP.at - WINDOW;
        image.write(start, head);
        image.write(start + BUILT, &[0x48, 0xC7, 0x41, 0x38, 0x01, 0x00, 0x00, 0x00, 0xE9, 0x96, 0x00, 0x00, 0x00]);
        image.write(start + DONE, &[0x48, 0x89, 0xF8, 0x5F, 0xC3]);
        image
    }

    /// The pool's words: storage, stride and count, elements in use, one unread, the head, the links, the mask, and what `BUILT` sets.
    fn take(image: &Image, pool: &mut [u64; 8]) -> usize {
        // SAFETY: the code just written, with this signature.
        unsafe { std::mem::transmute::<usize, extern "system" fn(*mut u64) -> usize>(image.base + TRAP.at - WINDOW)(pool.as_mut_ptr()) }
    }

    #[test]
    fn a_full_pool_and_one_without_storage_answer_nothing() {
        let image = image();
        // SAFETY: the test's own image.
        unsafe { place(image.base) }.unwrap();
        let mut storage = vec![0u8; 0x130 * 3];
        let base = storage.as_mut_ptr() as usize;
        let mut links = [1 | 0x2_0000u32, 2 | 0x2_0000, 0x3_FFFE];
        let mut pool = [base as u64, 0x130 | 3 << 32, 0, 0, 0, links.as_mut_ptr() as u64, 0x1_FFFF, 0];
        let mut got = Vec::new();
        for _ in 0..4 {
            pool[7] = 0;
            got.push((take(&image, &mut pool), pool[7]));
        }
        assert_eq!(got, [(base, 1), (base + 0x130, 1), (base + 0x260, 1), (0, 0)]);
        let mut links = [1 | 0x2_0000u32, 0x3_FFFE];
        let mut unbacked = [0, 0x130 | 2 << 32, 0, 0, 0, links.as_mut_ptr() as u64, 0x1_FFFF, 0];
        assert_eq!((take(&image, &mut unbacked), unbacked[7]), (0, 0));
    }

    #[test]
    fn other_code_is_left_as_it_is() {
        Image::new(&SITES).refuses_other_code(&SITES, place);
    }
}
