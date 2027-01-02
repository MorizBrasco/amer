// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Beer 0.15.6 / Tequila / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The game's warm yellow-green timecycle tint, as strong as asked (`yellow_filter` in settings.ini / F10,
//! `LARP_YELLOW_FILTER` env): `1.0` (`100%`) is the game's own look (0-byte write), `0.0` (`0%`) removes it at the root.
//!
//! Every frame the title mixes the weather's and the place's values into one array of floats. One function reads the
//! array's `color_temperature_target` and `color_temperature_tint` for the picture. Ours runs right before that call
//! and, while less than `1.0` is requested, scales those two floats by `share` (`0.0` = neutral). At `1.0` nothing is
//! written and the title's next frame has its own values again. Both indices are discovered dynamically by JOAAT hash
//! in the title's own table.
//!
//! Adapted from Beer 0.15.6 (`crates/beer-hle/src/timecycle.rs`) and Tequila Native (`engine/color_filter.rs`),
//! GPL-3.0-or-later.

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};

use super::image::{BUILD, read};

/// The function that consumes the timecycle color temperature (no arguments).
const READER: usize = 0x49_6BF0;
/// Its single call site in build 1.0.2.1 (`call 0x496bf0`).
const READ_CALL: (usize, [u8; 5]) = (0x52A_9BF6, [0xE8, 0xF5, 0xCF, 0x1E, 0xFB]);
/// Base of the frame's blended timecycle float array and max float count up to `.data` end.
const FRAME: usize = 0xAB4_8D40;
const CELLS: u32 = 0x2_1596;
/// The table of parameter names populated at startup: pointer to `(hash, index)` pairs, entry count (`u16`),
/// and completion flag (`1` when populated).
const NAMES: usize = 0x764_B2C8;
const NAME_COUNT: usize = 0x764_B2D0;
const NAMES_WHOLE: usize = 0x764_B2C0;
/// Upper bound sanity check on table size.
const MOST_NAMES: usize = 8192;

/// `joaat("color_temperature_target")` and `joaat("color_temperature_tint")`.
const WANTED: [u32; 2] = [0x9130_F059, 0x9C27_E2F7];

/// Default share of the game's warm yellow-green timecycle tint (`0.60` = 60%: trims 40% of the haze
/// while preserving warm Vice City sunlight; `0.0` = removed completely, `1.0` = untouched vanilla).
pub const DEFAULT_SHARE: f32 = 0.60;

/// Share of the tint that stays (`0.0..=1.0`, default [`DEFAULT_SHARE`] = `60%`).
static SHARE: AtomicU32 = AtomicU32::new(DEFAULT_SHARE.to_bits());

const NOT_HOOKED: u8 = 0;
const HOOKED: u8 = 1;
const MISSING: u8 = 2;
static HOOK: AtomicU8 = AtomicU8::new(NOT_HOOKED);

static BASE: AtomicUsize = AtomicUsize::new(0);
/// Discovered addresses of the two floats (`0` until found; slot `0` published with `Release` last).
static FOUND: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
/// Bit pattern last written by us, so we never scale the same unmodified frame value twice.
static WROTE: [AtomicU32; 2] = [const { AtomicU32::new(f32::NAN.to_bits()) }; 2];

/// Sets how much of the game's warm yellow-green timecycle tint stays (`0.0..=1.0`; `None` = [`DEFAULT_SHARE`] `60%`).
pub fn set(share: Option<f32>) {
    let share = share.filter(|s| s.is_finite()).map_or(DEFAULT_SHARE, |s| s.clamp(0.0, 1.0));
    SHARE.store(share.to_bits(), Relaxed);
}

/// Computes the scaled value to write in place of `found`, or `None` if `found` is non-finite or still equals our
/// previous write (the title has not refreshed the cell yet).
fn toned(found: f32, share: f32, wrote: u32) -> Option<f32> {
    (found.is_finite() && found.to_bits() != wrote).then_some(found * share)
}

/// Locates both [`WANTED`] parameter indices in the title's `(hash, index)` table and bounds-checks them.
fn places(table: impl IntoIterator<Item = (u32, u32)>) -> Option<[u32; 2]> {
    let mut found = [None; 2];
    for (hash, place) in table {
        if let Some(n) = WANTED.iter().position(|w| *w == hash) {
            found[n].get_or_insert(place);
        }
    }
    let [Some(a), Some(b)] = found else { return None };
    (a < CELLS && b < CELLS).then_some([a, b])
}

/// Resolves and caches the runtime addresses of both floats once the title finishes filling its name table.
fn cells(base: usize) -> Option<[usize; 2]> {
    let first = FOUND[0].load(Acquire);
    if first != 0 {
        return Some([first, FOUND[1].load(Relaxed)]);
    }
    // SAFETY: globals of build 1.0.2.1 at `base`.
    let (whole, table, count) = unsafe {
        (
            ((base + NAMES_WHOLE) as *const u8).read_volatile(),
            ((base + NAMES) as *const usize).read_volatile(),
            usize::from(((base + NAME_COUNT) as *const u16).read_volatile()),
        )
    };
    if whole != 1 || table == 0 || count == 0 {
        return None;
    }
    let mut bytes = vec![0; count.min(MOST_NAMES) * 8];
    let u32_at = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let places = (count <= MOST_NAMES && read(table, &mut bytes))
        .then(|| places(bytes.chunks_exact(8).map(|pair| (u32_at(pair), u32_at(&pair[4..])))))
        .flatten();
    let Some(places) = places else {
        tracing::warn!("color filter: timecycle temperature entries not found among {count}; yellow tint unchanged");
        HOOK.store(MISSING, Release);
        return None;
    };
    tracing::info!("color filter: timecycle yellow filter active (indices {} and {} of {count})", places[0], places[1]);
    let at = places.map(|place| base + FRAME + place as usize * 4);
    FOUND[1].store(at[1], Relaxed);
    FOUND[0].store(at[0], Release);
    Some(at)
}

/// Scales the two timecycle cells in-place by `share`.
///
/// # Safety
/// Both addresses point to live `f32` cells in the title's timecycle array owned by the calling thread right now.
unsafe fn hold(cells: [usize; 2], share: f32) {
    for (at, wrote) in cells.into_iter().zip(&WROTE) {
        // SAFETY: by contract.
        let found = unsafe { (at as *const f32).read_volatile() };
        if let Some(toned) = toned(found, share, wrote.load(Relaxed)) {
            wrote.store(toned.to_bits(), Relaxed);
            // SAFETY: by contract.
            unsafe { (at as *mut f32).write_volatile(toned) };
        }
    }
}

/// Hook replacing the call to [`READER`] on the thread that just filled the frame's timecycle array.
extern "system" fn before_reader() -> u64 {
    let (base, share) = (BASE.load(Acquire), f32::from_bits(SHARE.load(Relaxed)));
    if share < 1.0 && HOOK.load(Acquire) == HOOKED {
        if let Some(cells) = cells(base) {
            // SAFETY: bounds-checked floats in the title's timecycle array on its owning thread.
            unsafe { hold(cells, share) };
        }
    }
    // SAFETY: byte-verified target function taking no arguments.
    let reader: extern "system" fn() -> u64 = unsafe { std::mem::transmute(base + READER) };
    reader()
}

/// Installs [`before_reader`] at [`READ_CALL`]. Fails soft (leaves game tint untouched) on any mismatch.
///
/// # Safety
/// The program whose BLAKE3 is `hash` is mapped at `base`, and none of its threads are running yet.
pub(super) unsafe fn install(hash: &str, base: usize) {
    if hash != BUILD {
        tracing::warn!("color filter: unsupported title build; yellow tint unchanged");
        return;
    }
    BASE.store(base, Release);
    let (rva, bytes) = READ_CALL;
    // SAFETY: by contract; bytes are verified before patching and the hook forwards to `READER`.
    match unsafe { larp_loader::call_site(base + rva, &bytes, before_reader as *const () as usize) } {
        Ok(()) => HOOK.store(HOOKED, Release),
        Err(e) => tracing::warn!("color filter: title+{rva:#x} not patched ({e}); yellow tint unchanged"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joaat(name: &str) -> u32 {
        let mut h = 0u32;
        for b in name.bytes() {
            h = h.wrapping_add(u32::from(b));
            h = h.wrapping_add(h << 10);
            h ^= h >> 6;
        }
        h = h.wrapping_add(h << 3);
        h ^= h >> 11;
        h.wrapping_add(h << 15)
    }

    #[test]
    fn the_places_belong_together() {
        assert_eq!(WANTED, ["color_temperature_target", "color_temperature_tint"].map(joaat));
        let (rva, bytes) = READ_CALL;
        let rel = i32::from_le_bytes(bytes[1..].try_into().unwrap()) as isize;
        assert_eq!((bytes[0], (rva + 5).wrapping_add_signed(rel)), (0xE8, READER));
        // Retail 1.0.2.1 `.data` virtual span.
        let data = 0x67E_2000..0x67E_2000 + 0x43E_C398;
        assert_eq!(FRAME + CELLS as usize * 4, data.end);
        assert!([FRAME, NAMES, NAME_COUNT, NAMES_WHOLE].iter().all(|at| data.contains(at)));
    }

    #[test]
    fn both_values_are_found_by_name_and_inside_the_array() {
        let [target, tint] = WANTED;
        assert_eq!(places([(1, 0), (tint, 7), (2, 8), (target, 3), (target, 9)]), Some([3, 7]));
        assert_eq!(places([(target, 3)]), None);
        assert_eq!(places([(target, 3), (tint, CELLS)]), None);
        assert_eq!(places([]), None);
    }

    #[test]
    fn a_share_is_taken_once_of_each_value_the_title_writes() {
        let mut array = [-8.0f32, 5.0];
        let at = [0, 1].map(|n| &raw mut array[n] as usize);
        let now = || at.map(|a| unsafe { (a as *const f32).read_volatile() });
        // SAFETY: local test array.
        let apply = |share| unsafe { hold(at, share) };
        apply(0.5);
        assert_eq!(now(), [-4.0, 2.5]);
        // Must not scale again if the title did not refresh the cell.
        apply(0.5);
        assert_eq!(now(), [-4.0, 2.5]);
        for (n, v) in [-8.0f32, f32::NAN].into_iter().enumerate() {
            unsafe { (at[n] as *mut f32).write_volatile(v) };
        }
        apply(0.0);
        assert!(now()[0] == 0.0 && now()[1].is_nan());

        for (asked, want) in [
            (None, DEFAULT_SHARE),
            (Some(0.0), 0.0),
            (Some(0.35), 0.35),
            (Some(1.0), 1.0),
            (Some(7.0), 1.0),
            (Some(f32::NAN), DEFAULT_SHARE),
        ] {
            set(asked);
            assert_eq!(f32::from_bits(SHARE.load(Relaxed)), want, "{asked:?}");
        }
        set(None);
    }
}
