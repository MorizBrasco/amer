// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The game's check "is this model loaded", asked about the handle that means no model.
//!
//! The check (+0x4E68560) takes a handle whose low 28 bits index a table of four-byte entries. For the handle that means no model (those bits all set)
//! it makes the index 0xFFFFFFFF and reads the table all the same, 16 GB past it, which ends the game at +0x4E68581. The branch taken for that handle
//! now answers "not loaded", the check's own answer for a model that has not arrived yet, and leaves by its own way out. A handle that names a model
//! never comes there. `LARP_PC_GAME_GUARDS=0` leaves the check as it is.
//!
//! The site and the answer are of Kelvaroq-Resurrectum 0.4.0 (`model_check.rs`, GPL-3.0-or-later), by way of Suspect Classic
//! (`apps/suspect/src/model_check.rs`). Changed here on 2026-12-28: the answer fits in the branch itself, so there is no stub and no count.
use crate::engine::title_code::{self, Site};

const CHECK: Site = Site {
    at: 0x4E6_8560,
    bytes: &[
        0x56, 0x53, 0x48, 0x83, 0xEC, 0x28, // push rsi; push rbx; sub rsp, 28h
        0x89, 0xC8, 0x89, 0xCE, // mov eax, ecx; mov esi, ecx
        0x25, 0xFF, 0xFF, 0xFF, 0x0F, 0x3D, 0xFF, 0xFF, 0xFF, 0x0F, // and eax, 0FFFFFFFh; cmp eax, 0FFFFFFFh
        0x74, 0x4B, // je to the branch for no model
        0x48, 0x8B, 0x0D, 0x1B, 0x40, 0xD6, 0x05, // mov rcx, [+0xABCC598]: the table
        0x89, 0xC0, 0xB3, 0x01, // mov eax, eax; mov bl, 1
        0x66, 0x83, 0x3C, 0x81, 0xFF, // cmp word ptr [rcx+rax*4], 0FFFFh: the read
    ],
};
/// `mov eax, ebx; add rsp, 28h; pop rbx; pop rsi; ret`.
const LEAVE: Site = Site { at: 0x4E6_8593, bytes: &[0x89, 0xD8, 0x48, 0x83, 0xC4, 0x28, 0x5B, 0x5E, 0xC3] };
/// `mov eax, 0FFFFFFFFh; jmp` back to the read.
const NONE: Site = Site { at: 0x4E6_85C1, bytes: &[0xB8, 0xFF, 0xFF, 0xFF, 0xFF, 0xEB, 0xAE] };
/// `xor eax, eax; jmp` to the `add rsp` of the way out; the rest is never run.
const NOT_LOADED: [u8; 7] = [0x31, 0xC0, 0xEB, 0xD0, 0xCC, 0xCC, 0xCC];
const SITES: [&Site; 3] = [&CHECK, &LEAVE, &NONE];

/// # Safety
/// `base` is the mapped program of the build, of which nothing runs yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: by contract.
    unsafe {
        title_code::compare(base, &SITES)?;
        larp_loader::patch(base + NONE.at, NONE.bytes, &NOT_LOADED).map_err(|e| e.to_string())
    }
}

/// Call before the game runs.
pub(super) fn install(base: usize) {
    // SAFETY: the mapped program of the build, before any thread of the game runs.
    title_code::guard(title_code::GUARDS, "the check of a model that is none", "an object without a model ends the game at +0x4e68581", || unsafe { place(base) });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::title_code::image::Image;

    const TABLE: usize = 0xABC_C598;

    /// The check as it is, with a table of these entries; between the read and the way out stands `setne bl`.
    fn image(table: &[u32]) -> Image {
        let image = Image::new(&SITES);
        image.write(CHECK.at + CHECK.bytes.len(), &[0x90; LEAVE.at - CHECK.at - CHECK.bytes.len()]);
        image.write(CHECK.at + CHECK.bytes.len(), &[0x0F, 0x95, 0xC3]);
        image.write(TABLE, &(table.as_ptr() as u64).to_le_bytes());
        image
    }

    fn ask(image: &Image, handle: u32) -> u8 {
        // SAFETY: the check, with the signature it was compiled for.
        unsafe { std::mem::transmute::<usize, extern "system" fn(u32) -> u8>(image.base + CHECK.at)(handle) }
    }

    #[test]
    fn no_model_is_not_loaded_and_every_other_handle_is_checked_as_before() {
        let table = [0x0003_0001, 0x0007_FFFF, 0, 0xFFFF_FFFF];
        let image = image(&table);
        let all = || (0..16u32).flat_map(|top| (0..4).map(move |index| top << 28 | index)).map(|handle| ask(&image, handle)).collect::<Vec<_>>();
        let before = all();
        assert_eq!(before[..4], [1, 0, 1, 0]);
        // SAFETY: the test's own image.
        unsafe { place(image.base) }.unwrap();
        assert_eq!(all(), before);
        // (Without the guard each of these reads 16 GB past the table.)
        for top in 0..16u32 {
            assert_eq!(ask(&image, top << 28 | 0x0FFF_FFFF), 0);
        }
    }

    #[test]
    fn other_code_is_left_as_it_is() {
        Image::new(&SITES).refuses_other_code(&SITES, place);
    }
}
