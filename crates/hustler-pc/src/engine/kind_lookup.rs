// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! A search for the type of an entry that finds nothing. `LARP_PC_GAME_GUARDS=0` leaves the game's code as it is.
//!
//! The title (Series X 1.0.2.1) asks three tables in turn (title+0x56ed70).
//! It allows for no answer from the first two, but reads a byte of the third
//! one's without looking, and on some PCs that ended the game on its title
//! screen. No answer becomes an entry whose byte is 255 here, which is what
//! the title itself takes for "no type".
//!
//! A second reader of the third table, the one that gives an entry's size
//! (title+0x28cde50), looks at the byte behind that one, unchecked too. It is
//! 0 in our entry, and for 0 that reader answers "nothing".
//!
//! One caller cannot take "no type": the registration of a pack itself
//! (title+0x1deeaea) makes an array index of what comes back and writes
//! there. It still gets no answer, so the game stops as it would have, and
//! does not write outside the array.
//!
//! The second reader and that caller are from Clancy by ka1qux
//! (`entry_type.rs`, 438d71cd and 73446a07, GPL-3.0-or-later). Brought to
//! Suspect Classic (`crates/suspect-loader/src/kind_lookup.rs`) on 2026-12-25, which
//! has the first from tomk134's Polka (GPL-3.0-or-later); from there here on 2026-12-28.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::engine::title_code::{self, Site};

const CALL: usize = 0x56_eda6;
const THIRD: usize = 0x28c_d220;
/// The call to the third table's search, and the read of its answer behind
/// it: `mov al, [rax+0Eh]`.
const CODE: [u8; 8] = [0xe8, 0x75, 0xe4, 0x35, 0x02, 0x8a, 0x40, 0x0e];
const CALL_CODE: [u8; 5] = [CODE[0], CODE[1], CODE[2], CODE[3], CODE[4]];

/// The same search in the reader of an entry's size, and the look at its
/// answer: `cmp byte [rax+0Fh], 0`.
const SIZE_CALL: usize = 0x28c_deb8;
const SIZE_CODE: [u8; 9] = [0xe8, 0x63, 0xf3, 0xff, 0xff, 0x80, 0x78, 0x0f, 0x00];
const SIZE_CALL_CODE: [u8; 5] = [SIZE_CODE[0], SIZE_CODE[1], SIZE_CODE[2], SIZE_CODE[3], SIZE_CODE[4]];
/// The call that registers a pack itself.
const OWN_CALL: usize = 0x1de_eaea;
const REGISTER: usize = 0x258_e220;
const OWN_CALL_CODE: [u8; 5] = [0xe8, 0x31, 0xf7, 0x79, 0x00];

/// No type at 0Eh, no size at 0Fh.
static NONE: [u8; 16] = {
    let mut entry = [0; 16];
    entry[0xe] = 0xff;
    entry
};
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_REGISTER: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// This thread registers a pack itself.
    static OWN: Cell<bool> = const { Cell::new(false) };
}

extern "system" fn third(list: usize, which: u32) -> *const u8 {
    // SAFETY: `ORIGINAL` is the title's own function, stored before the call
    // was made to come here, and gets its own arguments.
    let original: extern "system" fn(usize, u32) -> *const u8 =
        unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let there = original(list, which);
    if !there.is_null() {
        return there;
    }
    if OWN.get() {
        tracing::error!(
            "type search: a pack of the game's files has no type where it is listed (entry {which}); the game cannot go on from here. Check the game's files: one is damaged or was changed"
        );
        return there;
    }
    NONE.as_ptr()
}

/// In place of the registration of a pack itself: `(handle, entry)`.
extern "system" fn register_own(handle: usize, entry: u32) -> usize {
    // SAFETY: `ORIGINAL_REGISTER` is the title's own function, stored before
    // the call was made to come here, and gets its own arguments.
    let original: extern "system" fn(usize, u32) -> usize =
        unsafe { std::mem::transmute(ORIGINAL_REGISTER.load(Ordering::Acquire)) };
    let before = OWN.replace(true);
    let result = original(handle, entry);
    OWN.set(before);
    result
}

const SITES: [&Site; 3] =
    [&Site { at: CALL, bytes: &CODE }, &Site { at: SIZE_CALL, bytes: &SIZE_CODE }, &Site { at: OWN_CALL, bytes: &OWN_CALL_CODE }];

/// Call before the game runs.
pub(super) fn install(base: usize) {
    title_code::guard(
        title_code::GUARDS,
        "a search for a type that finds nothing",
        "it ends the game at +0x56edab",
        // SAFETY: the mapped program of the build, before any thread of the game runs.
        || unsafe { place(base) },
    );
}

/// # Safety
/// `base` is the mapped program of the build, of which nothing runs yet; the bytes at the sites are compared.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: by contract.
    unsafe { title_code::compare(base, &SITES) }?;
    ORIGINAL.store(base + THIRD, Ordering::Release);
    ORIGINAL_REGISTER.store(base + REGISTER, Ordering::Release);
    // The registration first: without it "no type" must not be told.
    for (call, code, hook) in [
        (OWN_CALL, &OWN_CALL_CODE, register_own as *const () as usize),
        (SIZE_CALL, &SIZE_CALL_CODE, third as *const () as usize),
        (CALL, &CALL_CODE, third as *const () as usize),
    ] {
        // SAFETY: a direct call in mapped code whose bytes were just compared;
        // each hook has the signature of the function called there and is
        // never freed.
        unsafe { larp_loader::call_site(base + call, code, hook) }.map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "system" fn found(list: usize, which: u32) -> *const u8 {
        if which == 7 { list as *const u8 } else { std::ptr::null() }
    }

    extern "system" fn registers(handle: usize, entry: u32) -> usize {
        // The registration searches on the same thread.
        // SAFETY: the test's own word.
        unsafe { *(handle as *mut usize) = third(0, entry) as usize };
        5
    }

    #[test]
    fn only_a_packs_own_registration_gets_no_answer() {
        ORIGINAL.store(found as *const () as usize, Ordering::Release);
        ORIGINAL_REGISTER.store(registers as *const () as usize, Ordering::Release);
        assert_eq!(third(0, 8), NONE.as_ptr());
        let mut handle = usize::MAX;
        assert_eq!((register_own(&raw mut handle as usize, 8), handle), (5, 0));
        assert_eq!(third(0, 8), NONE.as_ptr(), "and an entry again behind it");
        assert_eq!((NONE[0xe], NONE[0xf]), (0xff, 0));
    }

    #[test]
    fn no_answer_is_an_entry_of_no_type_and_an_answer_stays() {
        ORIGINAL.store(found as *const () as usize, Ordering::Release);
        let entry = [3u8; 16];
        let at = entry.as_ptr() as usize;
        assert_eq!(third(at, 7), entry.as_ptr());
        // SAFETY: both have sixteen bytes.
        assert_eq!(unsafe { [*third(at, 7).add(0xe), *third(at, 8).add(0xe)] }, [3, 0xff]);
    }

    #[test]
    fn the_call_expected_is_the_one_to_the_third_table() {
        let to = |call: usize, code: &[u8]| {
            (call + 5).wrapping_add_signed(i32::from_le_bytes([code[1], code[2], code[3], code[4]]) as isize)
        };
        assert_eq!(to(CALL, &CODE), THIRD);
        assert_eq!(to(SIZE_CALL, &SIZE_CODE), THIRD);
        assert_eq!(to(OWN_CALL, &OWN_CALL_CODE), REGISTER);
    }

    #[test]
    fn other_code_is_left_alone() {
        crate::engine::title_code::image::Image::new(&SITES).refuses_other_code(&SITES, place);
    }
}
