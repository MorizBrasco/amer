// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) EngineHook / SavageCore contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Underwater glass refraction fix (`LARP_UNDERWATER_GLASS=0` opt-out).
//!
//! At `+0x20_5046`, the title tests whether a draw list is glass (`0x0B` or `0x2B`)
//! via `mov eax, esi; or eax, 0x20; cmp eax, 0x2B` and marks it without a scene copy
//! regardless of `edi` (`after_water`). Glass drawn after the water pass therefore
//! samples black instead of the refracted underwater scene.
//!
//! Replaces those 8 bytes with `lea eax, [rsi-0x0B]; and al, 0xDF; or al, dil`,
//! setting ZF iff `(list == 0x0B || list == 0x2B) && after_water == 0`.
//! Pure 8-byte in-place patch: zero hooks, zero runtime overhead. Build 1.0.2.1 only.

use super::title_code::{self, Site};

const SWITCH: &str = "LARP_UNDERWATER_GLASS";

const GLASS_SITE: Site = Site {
    at: 0x20_5046,
    bytes: &[0x89, 0xF0, 0x83, 0xC8, 0x20, 0x83, 0xF8, 0x2B],
};
const PATCHED: [u8; 8] = [0x8D, 0x46, 0xF5, 0x24, 0xDF, 0x40, 0x08, 0xF8];

const SITES: [&Site; 1] = [&GLASS_SITE];

/// # Safety
/// `base` is the mapped title image and no title thread is running yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: verifies exact 8 bytes before patching in place.
    unsafe { title_code::compare(base, &SITES) }?;
    // SAFETY: whole instructions verified above; title has not started.
    unsafe { larp_loader::patch(base + GLASS_SITE.at, GLASS_SITE.bytes, &PATCHED) }
        .map_err(|e| format!("+{:#x}: {e}", GLASS_SITE.at))
}

pub fn install(base: usize) {
    title_code::guard(
        SWITCH,
        "underwater glass scene-copy fix",
        "glass rendered after water may sample black",
        // SAFETY: called during engine::install before any title thread runs.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::title_code::image::Image;
    use std::ffi::c_void;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};

    #[test]
    fn glass_after_water_receives_scene_while_pre_water_glass_is_unchanged() {
        // push rsi, rdi; mov esi, ecx; mov edi, edx; <code>; sete al; movzx eax, al; pop rdi, rsi; ret
        const HEAD: [u8; 6] = [0x56, 0x57, 0x89, 0xCE, 0x89, 0xD7];
        const TAIL: [u8; 9] = [0x0F, 0x94, 0xC0, 0x0F, 0xB6, 0xC0, 0x5F, 0x5E, 0xC3];
        let run = |code: &[u8], list: u32, after_water: u32| -> bool {
            let full = [&HEAD[..], code, &TAIL].concat();
            // SAFETY: fresh executable test page, freed before returning.
            unsafe {
                let page = VirtualAlloc(std::ptr::null(), 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE);
                assert!(!page.is_null());
                std::ptr::copy_nonoverlapping(full.as_ptr(), page as *mut u8, full.len());
                let f: extern "system" fn(u32, u32) -> u32 = std::mem::transmute(page);
                let out = f(list, after_water) != 0;
                VirtualFree(page as *mut c_void, 0, MEM_RELEASE);
                out
            }
        };
        for list in 0..0x40u32 {
            let is_glass = list == 0x0B || list == 0x2B;
            for after_water in [0u32, 1] {
                assert_eq!(run(GLASS_SITE.bytes, list, after_water), is_glass);
                assert_eq!(run(&PATCHED, list, after_water), is_glass && after_water == 0, "list={list:#x} after={after_water}");
            }
        }
    }

    #[test]
    fn refuses_any_single_byte_mismatch_without_writing() {
        let image = Image::new(&SITES);
        image.refuses_other_code(&SITES, place);
    }
}
