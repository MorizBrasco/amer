// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The frame rate that the game tells its scripts.
//!
//! One of the commands a script of the game has (title+0x3E87E6E) answers how many frames a second the title runs for. On a
//! console that is 30, 40 or 60. Without a frame-rate limit the engine asks the title for 1,000, and that is what the scripts
//! heard. One that turns seconds into frames by this number waits many times too long at the rate a PC really has. Without a
//! limit they hear 60 now, the fastest of the title's own modes. A limit that is set is told as it is, and the rate itself
//! stays as it was asked for.
//!
//! From Coroq by the Coroq contributors (`title_opt/clock.rs`, dd078818, GPL-3.0-or-later). Brought to this engine by Suspect
//! on 2026-12-25, with its own switch and test; Coroq tells 60 for every limit above it too. `LARP_SCRIPT_RATE=0` gives the title's own answer back.
//!
//! From Suspect Classic (`apps/suspect/src/script_rate.rs`), where the title is the game, on 2026-12-28.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use crate::engine::title_code::{self, Site};

const ASK_CALL: [u8; 5] = [0xE8, 0x5D, 0x77, 0x02, 0x00];
/// The command: it calls [`RATE`] and writes the answer, made 64 bits wide, where the script wants it.
const ASK: Site = Site {
    at: 0x3E8_7E6E,
    bytes: &[0xE8, 0x5D, 0x77, 0x02, 0x00, 0x48, 0x8B, 0x4E, 0x08, 0x48, 0x98, 0x48, 0x89, 0x01],
};
/// The title's function that answers the rate it runs for.
const RATE: usize = 0x3EA_F5D0;
const FASTEST_MODE: i32 = 60;
/// The highest limit there is to set. No limit is 1,000 for the title.
const HIGHEST_LIMIT: i32 = 300;

/// The address of the title's function, set before the hook goes in.
static OWN: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn rate() -> i32 {
    static SAID: AtomicBool = AtomicBool::new(false);
    // SAFETY: the function the compared call went to: no arguments, a number back.
    let asked = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn() -> i32>(OWN.load(Relaxed))() };
    let told = if asked > HIGHEST_LIMIT { FASTEST_MODE } else { asked };
    if !SAID.swap(true, Relaxed) {
        tracing::info!("script rate: a script asked for the frame rate and was told {told}; the title runs for {asked}");
    }
    told
}

/// # Safety
/// `base` is the mapped image of the build, before any title thread runs.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: by the contract.
    unsafe { title_code::compare(base, &[&ASK]) }?;
    OWN.store(base + RATE, Relaxed);
    // SAFETY: a direct call of the title's function, compared above; ours takes and answers the same.
    unsafe { larp_loader::call_site(base + ASK.at, &ASK_CALL, rate as *const () as usize) }.map_err(|e| e.to_string())
}

/// Puts the hook in the image at `base`. Call once, before the title runs.
pub(super) fn install(base: usize) {
    title_code::guard(
        "LARP_SCRIPT_RATE",
        "script frame rate",
        "without a frame-rate limit scripts are told 1,000 frames a second",
        // SAFETY: the mapped image of the build, before any title thread runs.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_is_that_of_the_function() {
        let distance = i32::from_le_bytes(ASK_CALL[1..].try_into().unwrap());
        assert_eq!((ASK.at + 5).wrapping_add_signed(distance as isize), RATE);
        assert_eq!(ASK.bytes[..5], ASK_CALL);
    }

    #[cfg(windows)]
    #[test]
    fn scripts_hear_the_limit_and_without_one_the_fastest_mode() {
        use crate::engine::title_code::image::Image;
        let image = Image::new(&[&ASK]);
        // push rsi; sub rsp, 20h; mov rsi, rcx; the command; add rsp, 20h; pop rsi; ret
        image.write(ASK.at - 8, &[0x56, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xCE]);
        image.write(ASK.at + ASK.bytes.len(), &[0x48, 0x83, 0xC4, 0x20, 0x5E, 0xC3]);
        let told = |asked: u32| {
            let [a, b, c, d] = asked.to_le_bytes();
            image.write(RATE, &[0xB8, a, b, c, d, 0xC3]); // mov eax, asked; ret
            let mut answer = i64::MIN;
            let call = [0, &raw mut answer as usize];
            // SAFETY: the code written above, given what the title gives its commands.
            unsafe {
                std::mem::transmute::<usize, unsafe extern "system" fn(*const usize)>(image.base + ASK.at - 8)(call.as_ptr());
            }
            answer
        };
        assert_eq!([30, 60, 1000].map(told), [30, 60, 1000]);
        // SAFETY: the test's own image.
        unsafe { place(image.base) }.unwrap();
        assert_eq!([0, 30, 40, 60, 61, 120, 300, 999, 1000].map(told), [0, 30, 40, 60, 61, 120, 300, 60, 60]);
        // SAFETY: as above.
        assert!(unsafe { place(image.base) }.is_err(), "placed once");
    }
}
