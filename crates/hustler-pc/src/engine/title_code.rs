// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / Tequila / Suspect / community contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What the changes brought from Suspect Classic share: the comparison of the game's code before any of it changes, the switches, and the one line each
//! says at the start. From Suspect Native 3.1.1 (`engine/title_code.rs`, github.com/DKSus17/Suspect, GPL-3.0-or-later).
//!
//! One that does not fit is left out and said, and the game starts: each of them stands alone, and the game goes without as it did before.

/// The guards against ends of the game: `LARP_PC_GAME_GUARDS=0` leaves them all out.
pub const GUARDS: &str = "LARP_PC_GAME_GUARDS";

/// Code of the game: its offset in the program, and its bytes.
pub struct Site {
    pub at: usize,
    pub bytes: &'static [u8],
}

fn wanted(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim).map(str::to_ascii_lowercase).as_deref(), Some("0" | "off" | "false" | "no"))
}

/// Puts a change in with `place`, unless its switch says no, and says in the log what came of it. `without` is what the game does without it.
pub fn guard(switch: &str, what: &str, without: &str, place: impl FnOnce() -> Result<(), String>) {
    if !wanted(std::env::var(switch).ok().as_deref()) {
        tracing::info!("the engine: {what}: as the game has it ({switch})");
        return;
    }
    match place() {
        Ok(()) => tracing::info!("the engine: {what}: in place"),
        Err(why) => tracing::warn!("the engine: {what}: left out: {why}; {without}"),
    }
}

/// Compares all of `sites` with the image, before a guard writes to any of them.
///
/// # Safety
/// `base` is a mapped image that reaches past every site.
pub unsafe fn compare(base: usize, sites: &[&Site]) -> Result<(), String> {
    for site in sites {
        // SAFETY: inside the image, by the contract.
        if unsafe { std::slice::from_raw_parts((base + site.at) as *const u8, site.bytes.len()) } != site.bytes {
            return Err(format!("+{:#x} is not the code this was written for", site.at));
        }
    }
    Ok(())
}

/// Whether a count is one to say in the log: 1, 2, 4, 8, ...
pub fn to_say(count: u64) -> bool {
    count.is_power_of_two()
}

/// Memory laid out as the title's image, for the guards' tests: only the pages that are written exist.
#[cfg(test)]
pub mod image {
    use super::Site;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS, VirtualAlloc, VirtualFree,
    };

    /// Past every offset the guards name.
    const SIZE: usize = 0xB00_0000;

    pub struct Image {
        pub base: usize,
    }

    impl Image {
        pub fn new(sites: &[&Site]) -> Self {
            // SAFETY: addresses kept for this test alone.
            let base = unsafe { VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
            assert_ne!(base, 0);
            let image = Self { base };
            for site in sites {
                image.write(site.at, site.bytes);
            }
            image
        }

        pub fn write(&self, at: usize, bytes: &[u8]) {
            assert!(at + bytes.len() <= SIZE);
            // SAFETY: inside the addresses kept above; the pages of these bytes are made first (again changes nothing).
            unsafe {
                let made = VirtualAlloc((self.base + at) as *const _, bytes.len(), MEM_COMMIT, PAGE_EXECUTE_READWRITE);
                assert!(!made.is_null());
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), (self.base + at) as *mut u8, bytes.len());
            }
        }

        /// Bytes that were written before.
        pub fn read(&self, at: usize, len: usize) -> Vec<u8> {
            // SAFETY: made in `write`.
            unsafe { std::slice::from_raw_parts((self.base + at) as *const u8, len) }.to_vec()
        }

        /// With any one byte of `sites` changed, `place` refuses and changes nothing at any of them. What `place` writes
        /// must lie in `sites`.
        pub fn refuses_other_code(&self, sites: &[&Site], place: unsafe fn(usize) -> Result<(), String>) {
            let all = || sites.iter().map(|s| self.read(s.at, s.bytes.len())).collect::<Vec<_>>();
            for site in sites {
                for n in 0..site.bytes.len() {
                    let at = site.at + n;
                    let was = self.read(at, 1)[0];
                    self.write(at, &[was ^ 1]);
                    let before = all();
                    // SAFETY: the code of the test's own image, which nothing runs now.
                    let why = unsafe { place(self.base) }.expect_err("another build's code");
                    assert!(why.contains("not the code"), "+{at:#x}: {why}");
                    assert_eq!(all(), before, "+{at:#x}");
                    self.write(at, &[was]);
                }
            }
        }
    }

    impl Drop for Image {
        fn drop(&mut self) {
            // SAFETY: made in `new`, and nothing runs in it any more.
            unsafe { VirtualFree(self.base as *mut _, 0, MEM_RELEASE) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_no_leaves_a_change_out() {
        for on in [None, Some(""), Some("1"), Some("on")] {
            assert!(wanted(on), "{on:?}");
        }
        for off in ["0", "off", " OFF ", "false", "no"] {
            assert!(!wanted(Some(off)), "{off}");
        }
    }
}
