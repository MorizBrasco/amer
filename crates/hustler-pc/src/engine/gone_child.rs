// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! A child of a composite entity that is no longer there.
//!
//! Such an entity passes its state on to each child with a virtual call (+0xDAB0F1) and later asks each child what it is (+0xDAB162). Where the child's
//! first eight bytes are nought (the object is gone and its memory was cleared, which the console never shows) both read a null table of functions and
//! the game ends (read of 0x28). Such a child is stepped over: nothing is called on it and nothing written to it.
//! `LARP_PC_GAME_GUARDS=0` leaves the code as it is.
//!
//! From Suspect Classic (`crates/suspect-hle/src/crashguard.rs`), on 2026-12-28.
use crate::engine::title_code::{self, Site};

/// `mov rax, [r15]; call [rax+28h]`, in the loop that passes the state on.
const PASS_ON: Site = Site { at: 0xDA_B0EE, bytes: &[0x49, 0x8B, 0x07, 0xFF, 0x50, 0x28] };
/// `mov rax, [r15]; test rax, rax; jz skip; jmp [rax+28h]; skip: add qword [rsp], 2Ch; ret`: to the loop's test at +0xDAB11F, past the copy into the child.
const PASS_ON_STUB: [u8; 17] = [0x49, 0x8B, 0x07, 0x48, 0x85, 0xC0, 0x74, 0x03, 0xFF, 0x60, 0x28, 0x48, 0x83, 0x04, 0x24, 0x2C, 0xC3];
/// `mov edx, 1D458290h`, the first of the questions asked of each child.
const ASK: Site = Site { at: 0xDA_B157, bytes: &[0xBA, 0x90, 0x82, 0x45, 0x1D] };
/// `cmp qword [rdi], 0; je skip; mov edx, 1D458290h; ret; skip: add qword [rsp], 3Ah; ret`: to the next child at +0xDAB196.
const ASK_STUB: [u8; 18] = [0x48, 0x83, 0x3F, 0x00, 0x74, 0x06, 0xBA, 0x90, 0x82, 0x45, 0x1D, 0xC3, 0x48, 0x83, 0x04, 0x24, 0x3A, 0xC3];
const SITES: [&Site; 2] = [&PASS_ON, &ASK];

/// # Safety
/// `base` is the mapped program of the build, of which nothing runs yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: by contract; whole instructions, compared.
    unsafe {
        title_code::compare(base, &SITES)?;
        for (site, stub) in [(&PASS_ON, &PASS_ON_STUB[..]), (&ASK, &ASK_STUB)] {
            larp_loader::call_stub(base + site.at, site.bytes, stub).map_err(|e| format!("+{:#x}: {e}", site.at))?;
        }
    }
    Ok(())
}

/// Call before the game runs.
pub(super) fn install(base: usize) {
    // SAFETY: the mapped program of the build, before any thread of the game runs.
    title_code::guard(title_code::GUARDS, "a child that is gone", "it ends the game at +0xdab0f1 or +0xdab162", || unsafe { place(base) });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::title_code::image::Image;

    /// Where the two loops go on without the child.
    const PASSED: usize = 0xDA_B11F;
    const ASKED: usize = 0xDA_B196;

    extern "system" fn told() {
        TOLD.with(|n| n.set(n.get() + 1));
    }
    thread_local!(static TOLD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });

    #[test]
    fn only_a_child_that_is_gone_is_stepped_over() {
        let image = Image::new(&SITES);
        // `push r15; push rdi; sub rsp, 28h; mov r15, rcx; mov rdi, rcx` before each site; behind it an answer of 1 and where the skip lands one of 2,
        // each with the way out.
        let enter = [0x41, 0x57, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x49, 0x89, 0xCF, 0x48, 0x89, 0xCF];
        let leave = |answer: u8| [0xB8, answer, 0, 0, 0, 0x48, 0x83, 0xC4, 0x28, 0x5F, 0x41, 0x5F, 0xC3];
        for (site, skipped) in [(&PASS_ON, PASSED), (&ASK, ASKED)] {
            image.write(site.at - enter.len(), &enter);
            image.write(site.at + site.bytes.len(), &leave(1));
            image.write(skipped, &leave(2));
        }
        // SAFETY: the test's own image.
        unsafe { place(image.base) }.unwrap();
        let table = [told as *const () as usize; 6];
        let (there, gone) = ([table.as_ptr() as usize], [0usize]);
        let run = |site: &Site, child: &[usize; 1]| {
            // SAFETY: the code just written.
            unsafe { std::mem::transmute::<usize, extern "system" fn(*const usize) -> u32>(image.base + site.at - enter.len())(child.as_ptr()) }
        };
        assert_eq!((run(&PASS_ON, &there), TOLD.get()), (1, 1));
        assert_eq!((run(&PASS_ON, &gone), TOLD.get()), (2, 1));
        assert_eq!((run(&ASK, &there), run(&ASK, &gone)), (1, 2));
    }

    #[test]
    fn other_code_is_left_as_it_is() {
        Image::new(&SITES).refuses_other_code(&SITES, place);
    }
}
