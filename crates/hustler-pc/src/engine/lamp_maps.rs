// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) EngineHook / SavageCore contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Shared lamp shadow-map fix (`LARP_LAMP_MAPS=0` opt-out).
//!
//! A frame holds 20 local-lamp shadow maps: 2 large, 10 middle, and 8 small.
//! The title assigns each lamp `tier_end - tier_index`. Large and middle tiers
//! reject overflow, but the small tier accepts a 9th+ lamp and wraps into
//! middle-tier slots (index 11, 10, ...), causing two lamps to overwrite and
//! read the same shadow map (flickering / foreign shadows at night).
//!
//! Redirecting the 9th+ small lamp to borrow middle-tier maps from the far end
//! (2, 3, ...) prevents any collision within the engine's 17-lamp per-frame cap.
//! Build 1.0.2.1 only; all 3 sites are byte-verified before patching.

use std::sync::atomic::Ordering::{Acquire, Release};
use std::sync::atomic::AtomicUsize;
use std::sync::Once;

use super::title_code::{self, Site};

const SWITCH: &str = "LARP_LAMP_MAPS";
const SMALL: u8 = 1;

const COUNT_SITE: Site = Site { at: 0x151_99DD, bytes: &[0xE8, 0xFE, 0xB5, 0xAA, 0x03] }; // -> 0x4FC_4FE0
const EXTRA_COUNT_SITE: Site = Site { at: 0x328_1864, bytes: &[0xE8, 0x77, 0x37, 0xD4, 0x01] }; // -> 0x4FC_4FE0
const TIERS_PROBE: Site = Site { at: 0x4FC_5000, bytes: &[0x66, 0x83, 0x3D, 0xF0, 0x09, 0x4E, 0x03, 0x00] }; // -> 0x84A_59F8

const SITES: [&Site; 3] = [&COUNT_SITE, &EXTRA_COUNT_SITE, &TIERS_PROBE];

const COUNT_TARGET: usize = 0x4FC_4FE0;
const TIERS_GLOBAL: usize = 0x84A_59F8;

static COUNT_FN: AtomicUsize = AtomicUsize::new(0);
static TIERS_ADDR: AtomicUsize = AtomicUsize::new(0);

/// Returns the slot offset from the end of `tier` for lamp `n`, or `None` if
/// even the combined small + middle pool is exhausted.
fn slot_number(tier: u8, n: u32, maps: [u16; 4]) -> Option<u32> {
    let [_, small, middle, _] = maps.map(u32::from);
    if tier != SMALL || n <= small {
        return Some(n);
    }
    (n <= small + middle).then(|| 2 * small + middle + 1 - n)
}

extern "system" fn count_hook(tier: u8) -> u32 {
    let count_addr = COUNT_FN.load(Acquire);
    let tiers_addr = TIERS_ADDR.load(Acquire);
    // SAFETY: verified target function and `[u16; 4]` global table stored before patching.
    unsafe { ask(count_addr, tiers_addr, tier) }
}

/// # Safety
/// `count_addr` is `extern "system" fn(u8) -> u32` and `tiers_addr` points to a readable `[u16; 4]`.
unsafe fn ask(count_addr: usize, tiers_addr: usize, tier: u8) -> u32 {
    // SAFETY: caller's contract.
    let (n, maps) = unsafe {
        let count: extern "system" fn(u8) -> u32 = std::mem::transmute(count_addr);
        (count(tier), (tiers_addr as *const [u16; 4]).read_volatile())
    };
    match slot_number(tier, n, maps) {
        Some(ours) => {
            if ours != n {
                static FIRST: Once = Once::new();
                FIRST.call_once(|| {
                    tracing::info!(
                        small_lamp = n,
                        reassigned = ours,
                        "the engine: lamp_maps: redirected overflowing small lamp away from shared middle shadow map"
                    );
                });
            }
            ours
        }
        None => {
            static OVERFLOW: Once = Once::new();
            OVERFLOW.call_once(|| {
                tracing::warn!(
                    small_lamp = n,
                    maps = ?maps,
                    "the engine: lamp_maps: small+middle map pool exhausted; keeping title index"
                );
            });
            n
        }
    }
}

/// # Safety
/// `base` is the mapped title image and no title thread is running yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: compares all 3 sites before modifying any byte.
    unsafe { title_code::compare(base, &SITES) }?;
    COUNT_FN.store(base + COUNT_TARGET, Release);
    TIERS_ADDR.store(base + TIERS_GLOBAL, Release);
    let hook = count_hook as *const () as usize;
    for site in [&COUNT_SITE, &EXTRA_COUNT_SITE] {
        let old: &[u8; 5] = site.bytes.try_into().map_err(|_| format!("+{:#x}: not a 5-byte call", site.at))?;
        // SAFETY: verified 5-byte direct call; title has not started.
        unsafe { larp_loader::call_site(base + site.at, old, hook) }.map_err(|e| format!("+{:#x}: {e}", site.at))?;
    }
    Ok(())
}

pub fn install(base: usize) {
    title_code::guard(
        SWITCH,
        "shared lamp shadow maps fix",
        "overflowing small lamps may share middle-tier shadow maps",
        // SAFETY: called during engine::install before any title thread runs.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::title_code::image::Image;
    use std::sync::atomic::AtomicU32;
    use std::sync::atomic::Ordering::SeqCst;

    fn decode_rel32(site: &Site, operand: usize, tail: usize) -> usize {
        assert_eq!(operand + 4 + tail, site.bytes.len());
        let disp = i32::from_le_bytes(site.bytes[operand..operand + 4].try_into().unwrap());
        ((site.at + site.bytes.len()) as i64 + i64::from(disp)) as usize
    }

    #[test]
    fn site_encodings_match_build_1_0_2_1() {
        assert_eq!(COUNT_SITE.bytes[0], 0xE8);
        assert_eq!(EXTRA_COUNT_SITE.bytes[0], 0xE8);
        assert_eq!(decode_rel32(&COUNT_SITE, 1, 0), COUNT_TARGET);
        assert_eq!(decode_rel32(&EXTRA_COUNT_SITE, 1, 0), COUNT_TARGET);
        assert_eq!(decode_rel32(&TIERS_PROBE, 3, 1), TIERS_GLOBAL);
    }

    #[test]
    fn small_lamps_past_eight_borrow_middle_maps_from_far_end_without_collision() {
        let maps = [0u16, 8, 10, 2]; // 2 large (0..2), 10 middle (2..12), 8 small (12..20)
        let small_end = 20u32;
        let middle_end = 12u32;

        // First 8 small lamps keep their own slots 19..=12.
        for n in 1..=8 {
            assert_eq!(slot_number(SMALL, n, maps), Some(n));
            assert_eq!(small_end - n, 20 - n);
        }
        // Small lamps 9..=17 take middle slots from the far end (2, 3, ..., 10).
        let mut small_places = Vec::new();
        for n in 1..=17 {
            let num = slot_number(SMALL, n, maps).unwrap();
            small_places.push(small_end - num);
        }
        assert_eq!(&small_places[8..12], &[2, 3, 4, 5]);
        // Even with 17 total lamps split arbitrarily between small and middle, no two collide.
        for middle_count in 0..=10u32 {
            let small_count = 17 - middle_count;
            let mut used = std::collections::HashSet::new();
            for m in 1..=middle_count {
                let place = middle_end - slot_number(2, m, maps).unwrap();
                assert!(used.insert(place), "middle collision at {place}");
            }
            for s in 1..=small_count {
                let place = small_end - slot_number(SMALL, s, maps).unwrap();
                assert!(used.insert(place), "small/middle collision at {place} (m={middle_count}, s={small_count})");
            }
        }
        // Overflow past small + middle returns None (handled safely by ask()).
        assert_eq!(slot_number(SMALL, 19, maps), None);
        // Large and middle tiers are untouched.
        assert_eq!(slot_number(2, 5, maps), Some(5));
        assert_eq!(slot_number(3, 2, maps), Some(2));
    }

    #[test]
    fn ask_forwards_and_falls_back_safely_on_overflow() {
        static RET: AtomicU32 = AtomicU32::new(9);
        extern "system" fn mock_count(_tier: u8) -> u32 {
            RET.load(SeqCst)
        }
        let maps = [0u16, 8, 10, 2];
        // SAFETY: local mock function and stack array.
        unsafe {
            assert_eq!(ask(mock_count as *const () as usize, &raw const maps as usize, SMALL), 18);
            RET.store(19, SeqCst);
            assert_eq!(ask(mock_count as *const () as usize, &raw const maps as usize, SMALL), 19);
        }
    }

    #[test]
    fn refuses_any_single_byte_mismatch_without_writing() {
        let image = Image::new(&SITES);
        image.refuses_other_code(&SITES, place);
    }
}
