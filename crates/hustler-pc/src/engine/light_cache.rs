// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) EngineHook / SavageCore contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! RTGI indirect light cache allocation & reset fix (`LARP_LIGHT_CACHE=0` opt-out).
//!
//! Indirect lighting keeps a cascade cache around the camera (3 levels at Low,
//! 5 levels above Low). On a frame reset after raising GI quality from Low, the
//! title allocates the cache buffers/textures using two globals that it only
//! updates *after* allocation — leaving the two far levels backed by nothing
//! until a restart. In addition, the cache-clear request writes to `+0x6B4_DED8`
//! (immediately overwritten) instead of `+0x6B4_DED9` (the byte that triggers
//! cache clearing).
//!
//! Hooks `+0x570_97CC` to update both level globals from the setting row (`+0xF8`)
//! before allocating, and patches `+0x570_97D1` so the clear flag targets
//! `+0x6B4_DED9`. Build 1.0.2.1 only; all 6 sites are byte-verified first.

use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};
use std::sync::atomic::{AtomicU32, AtomicUsize};

use super::title_code::{self, Site};

const SWITCH: &str = "LARP_LIGHT_CACHE";

/// Offset of the cache level count (`u32`) inside a GI setting table row.
const LEVELS_OFFSET: usize = 0xF8;

const MAKE_CALL: Site = Site { at: 0x570_97CC, bytes: &[0xE8, 0x6F, 0xA3, 0x5C, 0xFB] }; // -> 0x0CD_3B40
const ASKED_PATCH: Site = Site { at: 0x570_97D1, bytes: &[0xC6, 0x05, 0x00, 0x47, 0x44, 0x01, 0x01] }; // -> 0x6B4_DED8
const ASKED_NEW: [u8; 7] = [0xC6, 0x05, 0x01, 0x47, 0x44, 0x01, 0x01]; // -> 0x6B4_DED9

const ROW_PROBE: Site = Site { at: 0x0CD_3B69, bytes: &[0xE8, 0xA2, 0xE2, 0x77, 0x04] }; // -> 0x545_1E10
const FIRST_PROBE: Site = Site { at: 0x0CD_7241, bytes: &[0x89, 0x15, 0x31, 0x6B, 0xE7, 0x05] }; // -> 0x6B4_DD78
const SECOND_PROBE: Site = Site { at: 0x0CD_7247, bytes: &[0x89, 0x15, 0xB7, 0x6B, 0xE7, 0x05] }; // -> 0x6B4_DE04
const LOADING_PROBE: Site = Site { at: 0x022_CCDE, bytes: &[0x38, 0x1D, 0xF5, 0x11, 0x92, 0x06] }; // -> 0x6B4_DED9

const SITES: [&Site; 6] = [
    &MAKE_CALL,
    &ASKED_PATCH,
    &ROW_PROBE,
    &FIRST_PROBE,
    &SECOND_PROBE,
    &LOADING_PROBE,
];

const MAKE_TARGET: usize = 0x0CD_3B40;
const ROW_TARGET: usize = 0x545_1E10;
const FIRST_GLOBAL: usize = 0x6B4_DD78;
const SECOND_GLOBAL: usize = 0x6B4_DE04;

static MAKE_FN: AtomicUsize = AtomicUsize::new(0);
static ROW_FN: AtomicUsize = AtomicUsize::new(0);
static FIRST_COUNT: AtomicUsize = AtomicUsize::new(0);
static SECOND_COUNT: AtomicUsize = AtomicUsize::new(0);

extern "system" fn make_hook(level: u32) -> u64 {
    let make_addr = MAKE_FN.load(Acquire);
    let row_addr = ROW_FN.load(Acquire);
    let counts = [FIRST_COUNT.load(Acquire), SECOND_COUNT.load(Acquire)];
    // SAFETY: verified target functions and aligned u32 globals stored before patching.
    unsafe { make_at(make_addr, row_addr, counts, level) }
}

/// # Safety
/// `make_addr` is `extern "system" fn(u32) -> u64`, `row_addr` is `extern "system" fn(u32) -> usize`,
/// and `counts` are valid aligned pointers to the two GI level-count `u32` globals.
unsafe fn make_at(make_addr: usize, row_addr: usize, counts: [usize; 2], level: u32) -> u64 {
    // SAFETY: caller's contract.
    unsafe {
        let row_fn: extern "system" fn(u32) -> usize = std::mem::transmute(row_addr);
        let row_ptr = row_fn(level);
        if row_ptr != 0 {
            let levels = ((row_ptr + LEVELS_OFFSET) as *const u32).read_volatile();
            let mut before = levels;
            for count in counts {
                before = (*(count as *const AtomicU32)).swap(levels, AcqRel);
            }
            if before != levels {
                tracing::info!(
                    before,
                    levels,
                    "the engine: light_cache: updated GI cache levels before allocation"
                );
            }
        }
        let make_fn: extern "system" fn(u32) -> u64 = std::mem::transmute(make_addr);
        make_fn(level)
    }
}

/// # Safety
/// `base` is the mapped title image and no title thread is running yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: verifies all 6 sites before writing anything.
    unsafe { title_code::compare(base, &SITES) }?;
    MAKE_FN.store(base + MAKE_TARGET, Release);
    ROW_FN.store(base + ROW_TARGET, Release);
    FIRST_COUNT.store(base + FIRST_GLOBAL, Release);
    SECOND_COUNT.store(base + SECOND_GLOBAL, Release);

    let old_call: &[u8; 5] = MAKE_CALL.bytes.try_into().map_err(|_| "make call not 5 bytes".to_string())?;
    // SAFETY: verified 5-byte call; title has not started.
    unsafe { larp_loader::call_site(base + MAKE_CALL.at, old_call, make_hook as *const () as usize) }
        .map_err(|e| format!("+{:#x}: {e}", MAKE_CALL.at))?;
    // SAFETY: verified 7-byte mov byte ptr [rip+disp], 1; title has not started.
    unsafe { larp_loader::patch(base + ASKED_PATCH.at, ASKED_PATCH.bytes, &ASKED_NEW) }
        .map_err(|e| format!("+{:#x}: {e}", ASKED_PATCH.at))
}

pub fn install(base: usize) {
    title_code::guard(
        SWITCH,
        "RTGI light cache allocation & clear fix",
        "changing GI quality from Low may leave far light-cache levels unallocated",
        // SAFETY: called during engine::install before any title thread runs.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::title_code::image::Image;
    use std::sync::atomic::Ordering::SeqCst;

    fn decode_rel32(rva: usize, bytes: &[u8], operand: usize, tail: usize) -> usize {
        assert_eq!(operand + 4 + tail, bytes.len());
        let disp = i32::from_le_bytes(bytes[operand..operand + 4].try_into().unwrap());
        ((rva + bytes.len()) as i64 + i64::from(disp)) as usize
    }

    #[test]
    fn site_encodings_and_rip_targets_match_build_1_0_2_1() {
        assert_eq!(decode_rel32(MAKE_CALL.at, MAKE_CALL.bytes, 1, 0), MAKE_TARGET);
        assert_eq!(decode_rel32(ROW_PROBE.at, ROW_PROBE.bytes, 1, 0), ROW_TARGET);
        assert_eq!(decode_rel32(FIRST_PROBE.at, FIRST_PROBE.bytes, 2, 0), FIRST_GLOBAL);
        assert_eq!(decode_rel32(SECOND_PROBE.at, SECOND_PROBE.bytes, 2, 0), SECOND_GLOBAL);
        assert_eq!(decode_rel32(ASKED_PATCH.at, ASKED_PATCH.bytes, 2, 1), 0x6B4_DED8);
        assert_eq!(decode_rel32(ASKED_PATCH.at, &ASKED_NEW, 2, 1), 0x6B4_DED9);
        assert_eq!(decode_rel32(LOADING_PROBE.at, LOADING_PROBE.bytes, 2, 0), 0x6B4_DED9);
    }

    #[test]
    fn updates_both_level_counts_before_calling_allocator() {
        static ROW_DATA: [u32; 0x100 / 4] = {
            let mut a = [0u32; 0x100 / 4];
            a[LEVELS_OFFSET / 4] = 5;
            a
        };
        static C1: AtomicU32 = AtomicU32::new(3);
        static C2: AtomicU32 = AtomicU32::new(3);
        static SEEN: AtomicU32 = AtomicU32::new(0);

        extern "system" fn mock_row(_level: u32) -> usize {
            ROW_DATA.as_ptr() as usize
        }
        extern "system" fn mock_make(level: u32) -> u64 {
            SEEN.store(C1.load(SeqCst) * 10 + C2.load(SeqCst), SeqCst);
            u64::from(level) + 42
        }

        // SAFETY: local static mock functions and atomics.
        let ret = unsafe {
            make_at(
                mock_make as *const () as usize,
                mock_row as *const () as usize,
                [C1.as_ptr() as usize, C2.as_ptr() as usize],
                2,
            )
        };
        assert_eq!(ret, 44);
        assert_eq!(SEEN.load(SeqCst), 55, "both globals must be 5 before make runs");
        assert_eq!((C1.load(SeqCst), C2.load(SeqCst)), (5, 5));
    }

    #[test]
    fn refuses_any_single_byte_mismatch_without_writing() {
        let image = Image::new(&SITES);
        image.refuses_other_code(&SITES, place);
    }
}
