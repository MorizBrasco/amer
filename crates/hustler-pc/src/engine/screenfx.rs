// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Live post-processing effect toggles (`film_grain`, `chromatic_aberration`,
//! `lens_flares`) via call-site redirect on the engine's postfx builder
//! (`0x14162dda4 -> 0x14162ddb0`, build 1.0.2.1).
//!
//! Temporarily neutralizes selected time-of-day float slots in `VALUES`
//! (`0x0ab4_8d40`) before the builder runs and restores them on return, so
//! toggling off/on in a single session is lossless and requires zero shader edits.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use larp_loader::callhook::{self, Regs};

const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";
const BUILD_CALL_SITE: usize = 0x0162_dda4;
const BUILDER: usize = 0x0162_ddb0;
const VALUES: usize = 0x0ab4_8d40;

/// `(first_index, count, neutral_value)` in the title's `0x1465D9A20` postfx table.
type Neutral = (usize, usize, f32);

/// `postfx_noise`.
const FILM_GRAIN: &[Neutral] = &[(0x28f, 1, 0.0)];
/// `postfx_lens_flares_intensity`.
const LENS_FLARES: &[Neutral] = &[(0x33c, 1, 0.0)];
/// `chrom_aberration_coeff` (`0x336`) and `chrom_aberration_coeff2` (`0x337`).
const CHROMATIC_ABERRATION: &[Neutral] = &[(0x336, 2, 0.0)];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    FilmGrain = 0,
    LensFlares = 1,
    ChromaticAberration = 2,
}

impl Effect {
    pub const ALL: [Effect; 3] = [Effect::FilmGrain, Effect::LensFlares, Effect::ChromaticAberration];

    const fn neutral(self) -> &'static [Neutral] {
        match self {
            Effect::FilmGrain => FILM_GRAIN,
            Effect::LensFlares => LENS_FLARES,
            Effect::ChromaticAberration => CHROMATIC_ABERRATION,
        }
    }
}

static OFF: [AtomicBool; 3] = [AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(false)];
static BASE: AtomicUsize = AtomicUsize::new(0);
static RETURN_STUB: AtomicUsize = AtomicUsize::new(0);

struct UnderWay {
    back: u64,
    values: Vec<(usize, f32)>,
}

thread_local! {
    static UNDER_WAY: RefCell<UnderWay> = const { RefCell::new(UnderWay { back: 0, values: Vec::new() }) };
}

pub fn set(effect: Effect, off: bool) {
    OFF[effect as usize].store(off, Ordering::Release);
}

pub fn is_off(effect: Effect) -> bool {
    OFF[effect as usize].load(Ordering::Acquire)
}

unsafe fn neutralise(values: *mut f32, neutral: &[Neutral], saved: &mut Vec<(usize, f32)>) {
    for &(first, count, to) in neutral {
        for index in first..first + count {
            // SAFETY: `values` points to the title's time-of-day postfx float table.
            unsafe {
                saved.push((index, values.add(index).read()));
                values.add(index).write(to);
            }
        }
    }
}

unsafe fn put_back(values: *mut f32, saved: &mut Vec<(usize, f32)>) {
    while let Some((index, was)) = saved.pop() {
        // SAFETY: as above.
        unsafe { values.add(index).write(was) };
    }
}

unsafe extern "C" fn building(regs: *mut Regs) {
    let off = Effect::ALL.map(is_off);
    let base = BASE.load(Ordering::Acquire);
    let stub = RETURN_STUB.load(Ordering::Acquire);
    if off == [false; 3] || base == 0 || stub == 0 {
        return;
    }
    let values = (base + VALUES) as *mut f32;
    UNDER_WAY.with_borrow_mut(|under_way| {
        // SAFETY: build 1.0.2.1 verified at install; `regs` is callhook's saved frame.
        unsafe {
            for effect in Effect::ALL {
                if off[effect as usize] {
                    neutralise(values, effect.neutral(), &mut under_way.values);
                }
            }
            under_way.back = (*regs).ret;
            (*regs).ret = stub as u64;
        }
    });
}

unsafe extern "C" fn built(_rax: u64, back_to: *mut u64) {
    UNDER_WAY.with_borrow_mut(|under_way| {
        let base = BASE.load(Ordering::Acquire);
        // SAFETY: restores the exact values saved in `building` on this thread.
        unsafe {
            put_back((base + VALUES) as *mut f32, &mut under_way.values);
            *back_to = under_way.back;
        }
    });
}

/// Installs the live postfx builder callhook for build 1.0.2.1.
///
/// # Safety
/// `base` is the mapped title image and no title thread is running yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1) {
        tracing::warn!("screenfx: build mismatch; film_grain, chromatic_aberration, and lens_flares are inactive");
        return;
    }
    let stub = match callhook::after_stub(built) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "screenfx: failed to allocate return stub");
            return;
        }
    };
    BASE.store(base, Ordering::Release);
    RETURN_STUB.store(stub, Ordering::Release);
    // SAFETY: build 1.0.2.1 verified; `redirect_call` validates the 5-byte call opcode first.
    match unsafe { callhook::redirect_call(base + BUILD_CALL_SITE, base + BUILDER, building) } {
        Ok(()) => tracing::info!("screenfx: postfx callhook installed (film_grain, chromatic_aberration, lens_flares)"),
        Err(e) => tracing::warn!(error = %e, "screenfx: failed to hook postfx builder"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_neutralise_disjoint_slots_and_restore_losslessly() {
        let before: Vec<f32> = (0..0x400).map(|i| i as f32 * 0.25 + 1.0).collect();
        let mut seen = Vec::new();
        for effect in Effect::ALL {
            let mut now = before.clone();
            let mut saved = Vec::new();
            // SAFETY: local buffer covers all indices up to 0x3FF.
            unsafe { neutralise(now.as_mut_ptr(), effect.neutral(), &mut saved) };
            let changed: Vec<usize> = (0..now.len()).filter(|&i| now[i] != before[i]).collect();
            assert!(!changed.is_empty(), "{effect:?} changed nothing");
            for i in &changed {
                assert!(!seen.contains(i), "overlap at {i:#x}");
            }
            seen.extend(changed);
            // SAFETY: restores all saved entries.
            unsafe { put_back(now.as_mut_ptr(), &mut saved) };
            assert_eq!(now, before);
            assert!(saved.is_empty());
        }
        assert_eq!(Effect::FilmGrain.neutral(), &[(0x28f, 1, 0.0)]);
        assert_eq!(Effect::LensFlares.neutral(), &[(0x33c, 1, 0.0)]);
        assert_eq!(Effect::ChromaticAberration.neutral(), &[(0x336, 2, 0.0)]);
    }
}
