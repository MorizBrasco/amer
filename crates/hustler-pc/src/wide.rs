// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Pictures of a size the engine does not list: 21:9, 32:9, 16:10.
//!
//! The engine has a list of five sizes, all 16:9, and makes everything for that shape: the camera, the interface, the map in the pause menu, the
//! loading pictures. For any other size its code has to be changed in some hundred places, before it runs. Which ones, and how, is
//! VI-Ultrawide's knowledge (by outcome, <https://github.com/outcome/VI-Ultrawide>), which `larp-ultrawide` holds. What memory such a picture
//! needs is measured elsewhere: [`crate::engine::budget`] for the back buffers, [`crate::system`] for the heaps.
//!
//! A size is given by `LARP_RESOLUTION`; `LARP_ULTRAWIDE=1` without one takes the screen's own. For a size of the engine's list nothing is
//! changed. If the changes do not fit (a mod was at the same code before), none is made, and the largest size of the list that fits is taken.
//!
//! The black bars of the cutscenes are drawn for 16:9 and would stop short of the sides of a wider picture, so there they are left out
//! (`LARP_NO_LETTERBOX`: `1` always, `0` never). The titles of the beginning are a film with the bars in it and keep them. The place is
//! DriveLab's (MIT), as weedude12 brought it to VODKA.
use std::sync::OnceLock;

use larp_game::settings::{align_output, title_lists};

use crate::{settings, system};

type Size = (u32, u32);

/// The size of the pictures, once it is settled here.
static MADE: OnceLock<Size> = OnceLock::new();

/// The size of the pictures, if the player gave one or the screen's was to be taken: one of the engine's list, or one it was changed for.
pub(crate) fn size() -> Option<Size> {
    MADE.get().copied()
}

/// The size the player wants. `screen`: what the screen shows.
fn wanted(given: Option<Size>, ultrawide: bool, screen: impl FnOnce() -> Option<Size>) -> Option<Size> {
    given.or_else(|| screen().filter(|_| ultrawide))
}

/// Where the height of the bars is worked out: a number read, `vmulps xmm0, xmm2, xmm0`, the result written.
const BARS: usize = 0x191_4942;
const BARS_AROUND: [(usize, [u8; 8]); 2] =
    [(0x191_4932, [0xC5, 0xFB, 0x10, 0x15, 0x92, 0xCD, 0xFA, 0x07]), (0x191_4946, [0xC5, 0xF8, 0x13, 0x05, 0x8A, 0xCD, 0xFA, 0x07])];
/// It, and `vxorps xmm0, xmm2, xmm2` in its place: nought.
const HEIGHT: [[u8; 4]; 2] = [[0xC5, 0xE8, 0x59, 0xC0], [0xC5, 0xE8, 0x57, 0xC2]];

/// Whether the cutscenes are to be without their bars. `size`: that of the picture, if it is known.
fn no_bars(value: Option<&str>, size: Option<Size>) -> bool {
    match value.map(str::trim) {
        Some("1" | "on") => true,
        Some("0" | "off") => false,
        // (A little over 16:9 is still 16:9.)
        _ => size.is_some_and(|(w, h)| u64::from(w) * 900 > u64::from(h) * 1616),
    }
}

/// Changes the engine for the size the player wants, if it does not list it, and takes the bars out of the cutscenes of a wide picture.
///
/// # Safety
/// The program of this build is mapped at `base` for good and nothing of it runs yet; the settings are loaded and not installed.
pub unsafe fn install(base: usize) {
    // SAFETY: by contract.
    unsafe {
        settle(base);
        if no_bars(std::env::var("LARP_NO_LETTERBOX").ok().as_deref(), size()) {
            let mut places: Vec<_> = BARS_AROUND.iter().map(|(at, code)| (*at, code.to_vec(), code.to_vec())).collect();
            places.push((BARS, HEIGHT[0].to_vec(), HEIGHT[1].to_vec()));
            match write(base, &places) {
                Ok(_) => tracing::info!("wide pictures: no black bars in cutscenes"),
                Err(why) => tracing::warn!("wide pictures: the black bars of the cutscenes stay: {why}"),
            }
        }
    }
}

/// # Safety
/// As for [`install`].
unsafe fn settle(base: usize) {
    let ultrawide = std::env::var("LARP_ULTRAWIDE").is_ok_and(|v| v.trim() == "1");
    let Some((raw_w, raw_h)) = wanted(settings::given_size(), ultrawide, system::window::screen_size) else { return };
    let (w, h) = align_output(raw_w, raw_h);
    if (w, h) != (raw_w, raw_h) {
        tracing::info!("wide pictures: aligned {raw_w}x{raw_h} -> {w}x{h} (16px-aligned width for RAGE9 post-process pyramids)");
    }
    if title_lists(w, h) {
        let _ = MADE.set((w, h));
        return;
    }
    // SAFETY: by contract; each place is compared before the first is written.
    let made = unsafe { larp_ultrawide::edits(base, (w, h)).and_then(|edits| write(base, &edits)) };
    let size = match made {
        Ok(places) => {
            tracing::info!("wide pictures: the engine is changed in {places} places for {w}x{h} (VI-Ultrawide, by outcome)");
            (w, h)
        }
        Err(why) => {
            let (lw, lh) = settings::listed(w, h);
            tracing::warn!("wide pictures: {lw}x{lh}, which the engine has itself, in place of {w}x{h}: {why}");
            (lw, lh)
        }
    };
    let _ = MADE.set(size);
}

/// # Safety
/// As for [`install`]; all places were compared.
unsafe fn write(base: usize, edits: &[larp_ultrawide::Edit]) -> Result<usize, String> {
    for (i, (at, old, new)) in edits.iter().enumerate() {
        // SAFETY: by contract; the bytes are compared once more.
        if let Err(e) = unsafe { larp_loader::patch(base + at, old, new) } {
            // Half of them would be worse than none.
            for (at, old, new) in edits[..i].iter().rev() {
                // SAFETY: as above; these were written just now.
                unsafe { larp_loader::patch(base + at, new, old) }.map_err(|e| format!("+{at:#x} could not be put back: {e}"))?;
            }
            return Err(format!("+{at:#x}: {e}"));
        }
    }
    Ok(edits.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_given_size_comes_before_the_screens() {
        let screen = || Some((5120, 1440));
        assert_eq!(wanted(Some((3440, 1440)), true, screen), Some((3440, 1440)));
        assert_eq!(wanted(None, true, screen), Some((5120, 1440)));
        assert_eq!(wanted(None, false, screen), None);
        assert_eq!(wanted(None, true, || None), None);
    }

    #[test]
    fn every_size_to_choose_is_the_engines_or_can_be_made() {
        let of_the_option = larp_game::settings::SETTINGS.iter().find(|s| s.key == "resolution").unwrap().choices;
        for (w, h) in of_the_option.iter().map(|c| larp_game::settings::size_of(c.value)) {
            assert!(title_lists(w, h) || larp_ultrawide::covers((w, h)), "{w}x{h}");
            // The back buffers' block has room for the interface as those changes lay it out.
            if !title_lists(w, h) {
                assert_eq!(larp_game::settings::ui_plane(w, h), larp_ultrawide::ui_size((w, h)), "{w}x{h}");
            }
        }
        assert!(!larp_ultrawide::covers((7680, 2160)) && !larp_ultrawide::covers((320, 200)));
    }

    #[test]
    fn the_bars_go_only_from_wide_pictures_unless_asked() {
        let by_size = |w, h| no_bars(None, Some((w, h)));
        assert!(by_size(3440, 1440) && by_size(5120, 1440) && by_size(3840, 1600));
        assert!(!by_size(3840, 2160) && !by_size(1664, 936) && !by_size(2560, 1600) && !no_bars(None, None));
        assert!(no_bars(Some("1"), None) && !no_bars(Some(" 0 "), Some((3440, 1440))) && no_bars(Some("auto"), Some((3440, 1440))));
        // The changed instruction still writes the register the next one keeps, and is as long.
        assert_eq!(HEIGHT[0][..2], HEIGHT[1][..2]);
    }

    #[test]
    fn all_of_the_changes_are_made_or_none() {
        let mut code = vec![1u8, 2, 3, 4, 5, 6];
        let base = code.as_mut_ptr() as usize;
        let good = vec![(0, vec![1, 2], vec![9, 8]), (4, vec![5], vec![7])];
        // SAFETY: this test's own bytes.
        unsafe {
            let mut bad = good.clone();
            bad.push((3, vec![0], vec![1]));
            assert!(write(base, &bad).is_err());
            assert_eq!(std::slice::from_raw_parts(base as *const u8, 6), [1, 2, 3, 4, 5, 6]);
            assert_eq!(write(base, &good), Ok(2));
            assert_eq!(std::slice::from_raw_parts(base as *const u8, 6), [9, 8, 3, 4, 7, 6]);
        }
        drop(code);
    }
}
