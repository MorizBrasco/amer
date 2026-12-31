// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Two questions the title asks about a part of an entity that may not be there.
//!
//! An entity's parts are looked up when they are needed. Two short functions use what the lookup gives without a look at
//! whether it gave anything, and end the game with a read near address 0 when the entity has no such part (any more): is
//! the part inactive (title+0x69AF23), and is a ped writhing on the ground (title+0x44F41A4). Without the part the answers
//! are now yes and no, which is what an entity gets that has nothing to do there. With it nothing changes.
//!
//! From PengVIn by PengVIn (`entity_components.rs`, 2aba0df3, GPL-3.0-or-later). Its third fix, for the opacity an entity
//! takes over from another, is not here. Brought to this engine by Suspect on 2026-12-25, with a switch and with tests.
//! `LARP_PC_GAME_GUARDS=0` leaves the title's code as it is.
//!
//! Taken from Suspect Native 3.1.1 (github.com/DKSus17/Suspect, GPL-3.0-or-later).
//! From Suspect Classic (`apps/suspect/src/entity_components.rs`), where the title is the game, on 2026-12-28.

use crate::engine::title_code::{self, Site};

/// `test byte ptr [rax+20h], 1; sete al`: whether the part is inactive.
const INACTIVE: Site = Site { at: 0x69_AF23, bytes: &[0xF6, 0x40, 0x20, 0x01, 0x0F, 0x94, 0xC0] };
/// `mov al, [rax+0E5Dh]; and al, 40h; shr al, 6`: whether the ped writhes.
const WRITHING: Site =
    Site { at: 0x44F_41A4, bytes: &[0x8A, 0x80, 0x5D, 0x0E, 0x00, 0x00, 0x24, 0x40, 0xC0, 0xE8, 0x06] };
/// Each with the bytes of its first instruction, the one that reads the part.
const SITES: [(&Site, u8); 2] = [(&INACTIVE, 4), (&WRITHING, 6)];

/// The title's instructions, without the first, `read` bytes long, when there is no part. rax is 0 then and the zero flag
/// set: `sete al` makes it 1, and the `and` and `shr` leave it 0.
fn stub(site: &Site, read: u8) -> Vec<u8> {
    let mut stub = vec![0x48, 0x85, 0xC0, 0x74, read]; // test rax, rax; jz behind the read
    stub.extend(site.bytes);
    stub.push(0xC3); // ret
    stub
}

/// Compares both places, and then puts a call of its stub in each.
///
/// # Safety
/// `base` is a mapped image that reaches past both, and no title code runs yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: by the contract.
    unsafe { title_code::compare(base, &SITES.map(|(site, _)| site)) }?;
    for (site, read) in SITES {
        // SAFETY: whole instructions, compared above, that no branch enters but at the first. The stub changes what they
        // change, rax and the flags. Each works without the other.
        unsafe { larp_loader::call_stub(base + site.at, site.bytes, &stub(site, read)) }
            .map_err(|e| format!("title+{:#x}: {e}", site.at))?;
    }
    Ok(())
}

/// Puts the guard in the image at `base`. Call before the title runs.
pub(super) fn install(base: usize) {
    title_code::guard(
        title_code::GUARDS,
        "entity parts",
        "a question about a part that an entity does not have ends the game",
        // SAFETY: the mapped image of the build, before any title thread runs.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stub_jumps_over_the_read_alone() {
        for (site, read) in SITES {
            let code = stub(site, read);
            assert!(code.len() <= 48);
            assert_eq!(&code[5..5 + site.bytes.len()], site.bytes);
            assert_eq!(code.last(), Some(&0xC3));
        }
        assert_eq!(INACTIVE.bytes[4..], [0x0F, 0x94, 0xC0]);
        assert_eq!(WRITHING.bytes[6..], [0x24, 0x40, 0xC0, 0xE8, 0x06]);
    }

    mod run {
        use super::*;
        use crate::engine::title_code::image::Image;

        /// The title's instructions as a function of the part's address, which answers in al.
        type Ask = extern "system" fn(*const u8) -> u8;

        #[test]
        fn a_part_answers_as_before_and_none_is_inactive_and_does_not_writhe() {
            let image = Image::new(&[&INACTIVE, &WRITHING]);
            let [inactive, writhing] = [&INACTIVE, &WRITHING].map(|site| {
                // sub rsp, 28h; mov rax, rcx
                let before = [0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xC8];
                image.write(site.at - before.len(), &before);
                // add rsp, 28h; ret
                image.write(site.at + site.bytes.len(), &[0x48, 0x83, 0xC4, 0x28, 0xC3]);
                // SAFETY: the code just written, for this signature.
                unsafe { std::mem::transmute::<usize, Ask>(image.base + site.at - before.len()) }
            });
            let every = || {
                for flags in 0..=u8::MAX {
                    let mut part = vec![!flags; 0xE60];
                    (part[0x20], part[0xE5D]) = (flags, flags);
                    assert_eq!(inactive(part.as_ptr()), u8::from(flags & 1 == 0), "{flags:#x}");
                    assert_eq!(writhing(part.as_ptr()), flags >> 6 & 1, "{flags:#x}");
                }
            };
            every();
            // SAFETY: the code of the test's own image, which nothing runs now.
            unsafe { place(image.base) }.unwrap();
            every();
            // Before, these read addresses 20h and 0E5Dh.
            assert_eq!((inactive(std::ptr::null()), writhing(std::ptr::null())), (1, 0));
        }

        #[test]
        fn other_code_is_left_as_it_is() {
            let sites = [&INACTIVE, &WRITHING];
            Image::new(&sites).refuses_other_code(&sites, place);
        }
    }
}
