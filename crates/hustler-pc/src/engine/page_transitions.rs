// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! A page of the title's menus that moves to another screen forgets the animation it had on the last one.
//!
//! What shows a page (title+0x2A2ECF0, called when one comes in and when one goes out) first asks whether its last animation
//! still plays, to stop it. It keeps that animation as a number and the address of its screen's animations. If the page is on
//! another screen by now, the old one may be gone, and the question ends the game with a read of its memory.
//!
//! Both calls go to [`play`] first. When the address kept is not the one of the screen the page is on, both are set to what
//! the title has for no animation (its own test, title+0x597EE0, is a number of -1 or an address of 0), so nothing is asked of
//! the old screen, and then the title's function runs as it is.
//!
//! From PengVIn by PengVIn (`page_transitions.rs`, 789ee140, GPL-3.0-or-later). Brought to this engine by Suspect on
//! 2026-12-25, with a switch and with tests. `LARP_PC_GAME_GUARDS=0` leaves the title's code as it is.
//!
//! Taken from Suspect Native 3.1.1 (github.com/DKSus17/Suspect, GPL-3.0-or-later).
//! From Suspect Classic (`apps/suspect/src/page_transitions.rs`), where the title is the game, on 2026-12-28.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use crate::engine::title_code::{self, Site};

/// The function that shows a page, up to where it has stopped the last animation. It reads the reference to the animated
/// widget at 308h, and the last animation at 2D8h and 2E0h.
const PLAY: Site = Site {
    at: 0x2A2_ECF0,
    bytes: &[
        0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x38, 0x48, 0x89, 0xCB, 0x48, 0x89, 0xD1, 0x44,
        0x89, 0xC7, 0x48, 0x89, 0xD6, 0xE8, 0x42, 0x3F, 0xAD, 0xFE, 0x48, 0x8B, 0x8B, 0x08, 0x03, 0x00, 0x00, 0xE8, 0x26, 0xD3,
        0xFF, 0xFF, 0x48, 0x85, 0xC0, 0x0F, 0x84, 0x94, 0x00, 0x00, 0x00, 0x8B, 0x8B, 0xD8, 0x02, 0x00, 0x00, 0x48, 0x8B, 0x93,
        0xE0, 0x02, 0x00, 0x00, 0x49, 0x89, 0xC7, 0x4C, 0x8D, 0xB3, 0xD8, 0x02, 0x00, 0x00, 0xE8, 0x61, 0x91, 0xB6, 0xFD, 0x84,
        0xC0, 0x74, 0x08, 0x4C, 0x89, 0xF1, 0xE8, 0x75, 0x59, 0x00, 0xFF,
    ],
};
/// Its two calls: for the page that comes in, and for the one that goes out.
const ENTERS_CALL: [u8; 5] = [0xE8, 0x51, 0x03, 0x00, 0x00];
const LEAVES_CALL: [u8; 5] = [0xE8, 0xFD, 0x00, 0x00, 0x00];
const ENTERS: Site = Site { at: 0x2A2_E99A, bytes: &ENTERS_CALL };
const LEAVES: Site = Site { at: 0x2A2_EBEE, bytes: &LEAVES_CALL };
/// The widget a reference names, or 0. The title's function asks it for the same reference.
const WIDGET_OF: Site = Site {
    at: 0x2A2_C040,
    bytes: &[0x48, 0x85, 0xC9, 0x74, 0x09, 0x48, 0x8B, 0x49, 0x08, 0xE9, 0x12, 0x53, 0xB6, 0xFD, 0x31, 0xC0, 0xC3],
};
/// The address of the animations of a widget's screen. The title's function asks it for the same widget, further on.
const ANIMATIONS_OF: Site = Site {
    at: 0x1A3_47F0,
    bytes: &[
        0x48, 0x83, 0xEC, 0x28, 0xE8, 0x77, 0x77, 0xD3, 0xFE, 0x48, 0x89, 0xC1, 0x48, 0x83, 0xC4, 0x28, 0xE9, 0x6B, 0x8C, 0x8D,
        0x03,
    ],
};
const SITES: [&Site; 5] = [&PLAY, &ENTERS, &LEAVES, &WIDGET_OF, &ANIMATIONS_OF];

/// In the object that shows pages: the last animation's number (u32), the address of its screen's animations, and the
/// reference to the widget that is animated.
const NUMBER: usize = 0x2D8;
const ANIMATIONS: usize = 0x2E0;
const ANIMATED: usize = 0x308;

type Play = unsafe extern "system" fn(usize, usize, u32) -> usize;
type Lookup = unsafe extern "system" fn(usize) -> usize;

/// The image's base, set before the hook goes in.
static BASE: AtomicUsize = AtomicUsize::new(0);
/// How many animations were forgotten.
static FORGOTTEN: AtomicU64 = AtomicU64::new(0);

/// In place of the title's function at its two calls.
///
/// # Safety
/// The arguments are the title's, and the image at `BASE` is the one the sites were compared in.
unsafe extern "system" fn play(shows: usize, started: usize, name: u32) -> usize {
    let base = BASE.load(Relaxed);
    // SAFETY: functions of the title, compared before the hook went in, with their signatures; the fields are those the
    // title's function reads next, on this thread.
    unsafe {
        let widget_of = std::mem::transmute::<usize, Lookup>(base + WIDGET_OF.at);
        let animations_of = std::mem::transmute::<usize, Lookup>(base + ANIMATIONS_OF.at);
        let original = std::mem::transmute::<usize, Play>(base + PLAY.at);
        let animations = (shows + ANIMATIONS) as *mut usize;
        if animations.read() != 0 {
            let widget = widget_of(((shows + ANIMATED) as *const usize).read());
            if widget != 0 && animations.read() != animations_of(widget) {
                ((shows + NUMBER) as *mut u32).write(u32::MAX);
                animations.write(0);
                let forgotten = FORGOTTEN.fetch_add(1, Relaxed) + 1;
                if title_code::to_say(forgotten) {
                    tracing::info!(
                        "page transitions: a page moved to another screen and its last animation is forgotten ({forgotten} times \
                         so far; said at 1, 2, 4, 8, ...)"
                    );
                }
            }
        }
        original(shows, started, name)
    }
}

/// Compares every site, and then puts ours in the two calls.
///
/// # Safety
/// `base` is a mapped image that holds every site for good, and no title code runs yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: by the contract.
    unsafe { title_code::compare(base, &SITES) }?;
    BASE.store(base, Relaxed);
    for (site, call) in [(&ENTERS, &ENTERS_CALL), (&LEAVES, &LEAVES_CALL)] {
        // SAFETY: a direct call of the title's function, compared above; ours takes and answers the same. Each works
        // without the other.
        unsafe { larp_loader::call_site(base + site.at, call, play as *const () as usize) }
            .map_err(|e| format!("title+{:#x}: {e}", site.at))?;
    }
    Ok(())
}

/// Puts the guard in the image at `base`. Call once, before the title runs.
pub(super) fn install(base: usize) {
    title_code::guard(
        title_code::GUARDS,
        "page transition",
        "a menu page that moved to another screen can end the game",
        // SAFETY: the mapped image of the build, before any title thread runs.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where a direct call or jump at `at` in `site` goes.
    fn goes_to(site: &Site, at: usize) -> usize {
        let distance = i32::from_le_bytes(site.bytes[at + 1..at + 5].try_into().unwrap());
        (site.at + at + 5).wrapping_add_signed(distance as isize)
    }

    #[test]
    fn the_calls_are_those_of_the_function() {
        assert_eq!((goes_to(&ENTERS, 0), goes_to(&LEAVES, 0)), (PLAY.at, PLAY.at));
        assert_eq!(goes_to(&PLAY, 37), WIDGET_OF.at);
    }

    mod run {
        use super::*;
        use crate::engine::title_code::image::Image;
        use std::sync::atomic::Ordering::SeqCst;

        /// The address the title's function asked about, and how often it was asked.
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        static TIMES: AtomicUsize = AtomicUsize::new(0);

        /// The title's own code of [`SITES`], with stand-ins for what it calls: a reference's second word is the widget, a
        /// widget's first word its screen, and a screen's animations lie 40h into it.
        fn image() -> Image {
            let image = Image::new(&SITES);
            image.write(goes_to(&PLAY, 25), &[0xC3]); // ret
            image.write(goes_to(&WIDGET_OF, 9), &[0x48, 0x89, 0xC8, 0xC3]); // mov rax, rcx; ret
            image.write(goes_to(&ANIMATIONS_OF, 4), &[0x48, 0x8B, 0x01, 0xC3]); // mov rax, [rcx]; ret
            image.write(goes_to(&ANIMATIONS_OF, 16), &[0x48, 0x8D, 0x41, 0x40, 0xC3]); // lea rax, [rcx+40h]; ret
            // Whether it plays: mov rax, ASKED; mov [rax], rdx; mov rax, TIMES; lock inc qword ptr [rax]; xor eax, eax; ret
            let mut plays = vec![0x48, 0xB8];
            plays.extend((ASKED.as_ptr() as u64).to_le_bytes());
            plays.extend([0x48, 0x89, 0x10, 0x48, 0xB8]);
            plays.extend((TIMES.as_ptr() as u64).to_le_bytes());
            plays.extend([0xF0, 0x48, 0xFF, 0x00, 0x31, 0xC0, 0xC3]);
            image.write(goes_to(&PLAY, 74), &plays);
            // The end of the title's function, at once: add rsp, 38h; pop rbx, rdi, rsi, r12, r14, r15; ret
            let end = [0x48, 0x83, 0xC4, 0x38, 0x5B, 0x5F, 0x5E, 0x41, 0x5C, 0x41, 0x5E, 0x41, 0x5F, 0xC3];
            image.write(PLAY.at + PLAY.bytes.len(), &end);
            image.write(PLAY.at + 51 + 0x94, &end);
            for call in [&ENTERS, &LEAVES] {
                image.write(call.at - 4, &[0x48, 0x83, 0xEC, 0x28]); // sub rsp, 28h
                image.write(call.at + 5, &[0x48, 0x83, 0xC4, 0x28, 0xC3]); // add rsp, 28h; ret
            }
            image
        }

        /// The only test that sets `BASE`.
        #[test]
        fn a_page_on_another_screen_asks_nothing_of_the_last_one() {
            let image = image();
            let screens = [[0usize; 16]; 2];
            let animations = |n: usize| &raw const screens[n] as usize + 0x40;
            // The page is on the second screen.
            let widget = [&raw const screens[1] as usize];
            let reference = [0usize, widget.as_ptr() as usize];
            let show = |call: &Site, number: u32, last: usize, reference: usize| {
                let mut shows = [0usize; ANIMATED / 8 + 1];
                shows[NUMBER / 8] = number as usize;
                shows[ANIMATIONS / 8] = last;
                shows[ANIMATED / 8] = reference;
                ASKED.store(0xBAD, SeqCst);
                let times = TIMES.load(SeqCst);
                // SAFETY: the code round the call, for this signature.
                unsafe { std::mem::transmute::<usize, Play>(image.base + call.at - 4)(shows.as_mut_ptr() as usize, 0, 7) };
                let asked = (TIMES.load(SeqCst) - times == 1).then(|| ASKED.load(SeqCst));
                (asked, shows[NUMBER / 8] as u32, shows[ANIMATIONS / 8])
            };
            let (old, new) = (animations(0), animations(1));
            let named = reference.as_ptr() as usize;

            // As the title has it, the screen that may be gone is asked.
            assert_eq!(show(&ENTERS, 5, old, named), (Some(old), 5, old));

            // SAFETY: the code of the test's own image, which nothing runs now.
            unsafe { place(image.base) }.unwrap();
            for call in [&ENTERS, &LEAVES] {
                assert_eq!(show(call, 5, old, named), (Some(0), u32::MAX, 0), "the old screen");
                assert_eq!(show(call, 5, new, named), (Some(new), 5, new), "the same screen");
                assert_eq!(show(call, u32::MAX, 0, named), (Some(0), u32::MAX, 0), "no animation yet");
                // Without a widget the title's function leaves before it asks.
                assert_eq!(show(call, 5, old, 0), (None, 5, old), "no widget");
            }
        }

        #[test]
        fn other_code_is_left_as_it_is() {
            Image::new(&SITES).refuses_other_code(&SITES, place);
        }
    }
}
