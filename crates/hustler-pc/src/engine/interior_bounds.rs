// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! An interior without bounds yet is passed over by the title's scan of its interiors.
//!
//! The scan (title+0x50E7220) goes through the places of a pool, takes from each the object that holds its bounds, and asks
//! a function of two instructions for the bounds' address, which is the object's plus 70h. A place that is taken but not
//! filled in yet has no such object: the address is then 70h, and the scan ends the game with a read there. The processors
//! with much cache were the ones that met it.
//!
//! That one call goes to [`bounds`] now, which answers a box whose least corner lies above its greatest for such a place.
//! The scan compares the two next and passes over an empty box by itself. Every other place gets what it got.
//!
//! From PengVIn by PengVIn (`x3d_fixes.rs`, `interior_pool_aabb`, 2aba0df3, GPL-3.0-or-later), whose head names
//! mythical-larp and VIne-xmem as where its fixes come from. Brought to this engine by Suspect on 2026-12-25, with a switch.
//! `LARP_PC_GAME_GUARDS=0` leaves the title's code as it is.
//!
//! Taken from Suspect Native 3.1.1 (github.com/DKSus17/Suspect, GPL-3.0-or-later).
//! From Suspect Classic (`apps/suspect/src/interior_bounds.rs`), where the title is the game, on 2026-12-28.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::engine::title_code::{self, Site};

/// In the scan: `mov rcx, [rbx+r13+188h]`, the call, `vmovaps xmm1, [rax]; vmovaps xmm2, [rax+10h]`, and the test that
/// leaves for title+0x50E73E6 unless xmm1 <= xmm2 on all three axes.
const SCAN: Site = Site {
    at: 0x50E_7321,
    bytes: &[
        0x4A, 0x8B, 0x8C, 0x2B, 0x88, 0x01, 0x00, 0x00, 0xE8, 0xE2, 0x02, 0x00, 0x00, 0xC5, 0xF8, 0x28, 0x08, 0xC5, 0xF8, 0x28,
        0x50, 0x10, 0xC5, 0xF0, 0xC2, 0xC2, 0x02, 0xC5, 0xF8, 0x50, 0xC0, 0xF6, 0xD0, 0xA8, 0x07, 0x0F, 0x85, 0x9C, 0x00, 0x00,
        0x00,
    ],
};
/// Where the call is in it.
const CALL: usize = 8;
const CALL_BYTES: [u8; 5] = [0xE8, 0xE2, 0x02, 0x00, 0x00];
/// What it calls: `lea rax, [rcx+70h]; ret`.
const BOUNDS_OF: Site = Site { at: 0x50E_7610, bytes: &[0x48, 0x8D, 0x41, BOUNDS as u8, 0xC3] };
/// Where an object has its bounds: the least corner, then the greatest, of four floats each.
const BOUNDS: usize = 0x70;

/// The scan loads both corners with instructions that need them aligned.
#[allow(dead_code, reason = "the title's code reads it")]
#[repr(C, align(16))]
struct Box3 {
    least: [f32; 4],
    greatest: [f32; 4],
}

static EMPTY: Box3 = Box3 { least: [1.0, 1.0, 1.0, 0.0], greatest: [-1.0, -1.0, -1.0, 0.0] };

/// How many places without bounds were passed over: each would have ended the game.
static PASSED: AtomicU64 = AtomicU64::new(0);

/// In place of the function that answers where an object's bounds are.
extern "system" fn bounds(object: usize) -> usize {
    if object != 0 {
        return object.wrapping_add(BOUNDS);
    }
    let passed = PASSED.fetch_add(1, Relaxed) + 1;
    if title_code::to_say(passed) {
        tracing::info!("interior bounds: {passed} interiors without bounds passed over so far (said at 1, 2, 4, 8, ...)");
    }
    &raw const EMPTY as usize
}

/// Compares the scan and the function it calls, and then puts ours in that one call.
///
/// # Safety
/// `base` is a mapped image that reaches past both, and no title code runs yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: by the contract.
    unsafe { title_code::compare(base, &[&SCAN, &BOUNDS_OF]) }?;
    // SAFETY: a direct call, compared above; ours takes and answers the same.
    unsafe { larp_loader::call_site(base + SCAN.at + CALL, &CALL_BYTES, bounds as *const () as usize) }
        .map_err(|e| e.to_string())
}

/// Puts the guard in the image at `base`. Call before the title runs.
pub(super) fn install(base: usize) {
    title_code::guard(
        title_code::GUARDS,
        "interior bounds",
        "an interior without bounds ends the game",
        // SAFETY: the mapped image of the build, before any title thread runs.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_is_the_one_of_the_function_that_answers_the_bounds() {
        assert_eq!(SCAN.bytes[CALL..CALL + 5], CALL_BYTES);
        let distance = u32::from_le_bytes(CALL_BYTES[1..].try_into().unwrap()) as usize;
        assert_eq!(SCAN.at + CALL + 5 + distance, BOUNDS_OF.at);
    }

    #[test]
    fn an_object_answers_as_before_and_none_an_empty_box() {
        assert_eq!(bounds(0x1234_5000), 0x1234_5070);
        let at = bounds(0);
        assert_eq!(at % 16, 0);
        // SAFETY: the box above.
        let empty = unsafe { &*(at as *const Box3) };
        assert!((0..3).all(|axis| empty.least[axis] > empty.greatest[axis]));
    }

    mod run {
        use super::*;
        use crate::engine::title_code::image::Image;

        /// What the title keeps for an interior: here only its bounds.
        #[allow(dead_code, reason = "the title's code reads it")]
        #[repr(C, align(16))]
        struct Interior {
            before: [u8; BOUNDS],
            bounds: Box3,
        }

        /// `scan(place) -> 1` if the place's bounds are a box, 0 if it is passed over: the title's own code of the scan.
        type Scan = extern "system" fn(*const usize) -> u32;

        #[test]
        fn the_scan_passes_over_an_interior_without_bounds() {
            // The title's own instructions need it.
            if !std::arch::is_x86_feature_detected!("avx") {
                return;
            }
            let image = Image::new(&[&SCAN, &BOUNDS_OF]);
            // push rbx; push r13; sub rsp, 28h; mov rbx, rcx; xor r13d, r13d
            let before = [0x53, 0x41, 0x55, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCB, 0x45, 0x31, 0xED];
            image.write(SCAN.at - before.len(), &before);
            // mov eax, 1 (or 0); add rsp, 28h; pop r13; pop rbx; ret
            let leave = |answer| [0xB8, answer, 0, 0, 0, 0x48, 0x83, 0xC4, 0x28, 0x41, 0x5D, 0x5B, 0xC3];
            image.write(SCAN.at + SCAN.bytes.len(), &leave(1));
            image.write(0x50E_73E6, &leave(0));
            // SAFETY: the code just written, for this signature.
            let scan = unsafe { std::mem::transmute::<usize, Scan>(image.base + SCAN.at - before.len()) };
            let ask = |object: usize| {
                let mut place = [0usize; 0x190 / 8];
                place[0x188 / 8] = object;
                scan(place.as_ptr())
            };

            let interior = |least, greatest| Interior { before: [0; BOUNDS], bounds: Box3 { least, greatest } };
            let whole = interior([-1.0, -2.0, -3.0, 0.0], [1.0, 2.0, 3.0, 0.0]);
            let turned = interior([-1.0, 5.0, -3.0, 0.0], [1.0, 2.0, 3.0, 0.0]);
            assert_eq!(std::mem::offset_of!(Interior, bounds), BOUNDS);
            let both = || (ask(&raw const whole as usize), ask(&raw const turned as usize));
            assert_eq!(both(), (1, 0), "as the title has it");

            // SAFETY: the code of the test's own image, which nothing runs now.
            unsafe { place(image.base) }.unwrap();
            assert_eq!(both(), (1, 0), "as before");
            // Before, this read address 70h.
            assert_eq!(ask(0), 0);
        }

        #[test]
        fn other_code_is_left_as_it_is() {
            let sites = [&SCAN, &BOUNDS_OF];
            Image::new(&sites).refuses_other_code(&sites, place);
        }
    }
}
