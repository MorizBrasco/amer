// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Optical color grading, de-wash, exposure, and CAS-lite clarity fused into the
//! presentation pass (`shaders/screen.hlsl`) with zero extra render targets, zero
//! VRAM overhead, and zero shader-cache invalidation.
//!
//! Runs strictly on the 3D scene plane (`under`) before HUD (`over`) and F9/F10
//! panels are composited. When all controls are at neutral/off, [`active`] is
//! `false` and the shader skips grading completely (0 extra ALU/fetches).

use std::sync::atomic::{AtomicU32, Ordering};

/// Maximum supported preset ID (`0` = Off, `1..=7` = Classic presets incl. `5` = Natural, `8` = Next-Gen).
pub const MAX_PRESET: u32 = 8;

/// Built-in color filter preset (`0` = Off, `5` = Natural, `8` = Next-Gen, `1..4,6..7` = cinematic looks).
static FILTER_PRESET: AtomicU32 = AtomicU32::new(0);
/// Blend intensity for the active color preset (`0.0..=1.0`, default `1.0`).
static FILTER_STRENGTH: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
/// Additional linear black-floor de-wash strength (`0.0..=1.0`, default `0.0`).
static FILTER_BLACK_LEVEL: AtomicU32 = AtomicU32::new(0);
/// Skin-protected color vibrance (`-0.20..=0.40`, default `0.0`).
static FILTER_VIBRANCE: AtomicU32 = AtomicU32::new(0);
/// Filmic S-curve contrast (`-0.15..=0.25`, default `0.0`).
static FILTER_CONTRAST: AtomicU32 = AtomicU32::new(0);
/// Edge-aware CAS-lite sharpening (`0.0..=0.50`, default `0.0`).
static FILTER_SHARPEN: AtomicU32 = AtomicU32::new(0);
/// Live scene exposure offset in EV (`-2.0..=2.0`, default `0.0`).
static EXPOSURE_EV: AtomicU32 = AtomicU32::new(0);

/// Packed GPU root-constant parameters appended to `screen.hlsl`'s `cbuffer C`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Params {
    pub(crate) active: bool,
    pub(crate) preset: u32,
    pub(crate) strength: f32,
    pub(crate) black_level: f32,
    pub(crate) vibrance: f32,
    pub(crate) contrast: f32,
    pub(crate) sharpen: f32,
    pub(crate) exposure_mul: f32,
}

pub fn set_preset(preset: u32) {
    FILTER_PRESET.store(preset.min(MAX_PRESET), Ordering::Relaxed);
}

pub fn set_strength(strength: f64) {
    let clamped = if strength.is_finite() { (strength as f32).clamp(0.0, 1.0) } else { 1.0 };
    FILTER_STRENGTH.store(clamped.to_bits(), Ordering::Relaxed);
}

pub fn set_black_level(level: f64) {
    let clamped = if level.is_finite() { (level as f32).clamp(0.0, 1.0) } else { 0.0 };
    FILTER_BLACK_LEVEL.store(clamped.to_bits(), Ordering::Relaxed);
}

pub fn set_vibrance(v: f64) {
    let clamped = if v.is_finite() { (v as f32).clamp(-0.20, 0.40) } else { 0.0 };
    FILTER_VIBRANCE.store(clamped.to_bits(), Ordering::Relaxed);
}

pub fn set_contrast(c: f64) {
    let clamped = if c.is_finite() { (c as f32).clamp(-0.15, 0.25) } else { 0.0 };
    FILTER_CONTRAST.store(clamped.to_bits(), Ordering::Relaxed);
}

pub fn set_sharpen(s: f64) {
    let clamped = if s.is_finite() { (s as f32).clamp(0.0, 0.50) } else { 0.0 };
    FILTER_SHARPEN.store(clamped.to_bits(), Ordering::Relaxed);
}

pub fn set_exposure(ev: f64) {
    let clamped = if ev.is_finite() { (ev as f32).clamp(-2.0, 2.0) } else { 0.0 };
    EXPOSURE_EV.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Snapshot of the current grading parameters for one present draw.
pub(crate) fn snapshot() -> Params {
    let preset = FILTER_PRESET.load(Ordering::Relaxed);
    let strength = f32::from_bits(FILTER_STRENGTH.load(Ordering::Relaxed));
    let black_level = f32::from_bits(FILTER_BLACK_LEVEL.load(Ordering::Relaxed));
    let vibrance = f32::from_bits(FILTER_VIBRANCE.load(Ordering::Relaxed));
    let contrast = f32::from_bits(FILTER_CONTRAST.load(Ordering::Relaxed));
    let sharpen = f32::from_bits(FILTER_SHARPEN.load(Ordering::Relaxed));
    let ev = f32::from_bits(EXPOSURE_EV.load(Ordering::Relaxed));
    let active = (preset != 0 && strength > 1e-4)
        || black_level > 1e-4
        || vibrance.abs() > 1e-4
        || contrast.abs() > 1e-4
        || sharpen > 1e-4
        || ev.abs() > 1e-4;
    Params {
        active,
        preset,
        strength,
        black_level,
        vibrance,
        contrast,
        sharpen,
        exposure_mul: if ev.abs() > 1e-4 { ev.exp2() } else { 1.0 },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    static ONE: Mutex<()> = Mutex::new(());

    fn reset() {
        set_preset(0);
        set_strength(1.0);
        set_black_level(0.0);
        set_vibrance(0.0);
        set_contrast(0.0);
        set_sharpen(0.0);
        set_exposure(0.0);
    }

    #[test]
    fn defaults_are_inactive_and_clamped() {
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        let p = snapshot();
        assert!(!p.active);
        assert_eq!(p.preset, 0);
        assert_eq!(p.exposure_mul, 1.0);

        set_preset(99);
        assert_eq!(snapshot().preset, MAX_PRESET);
        assert!(snapshot().active);

        set_strength(0.0);
        assert!(!snapshot().active, "zero strength disables preset");

        set_strength(f64::NAN);
        assert_eq!(snapshot().strength, 1.0);
        set_black_level(2.0);
        assert_eq!(snapshot().black_level, 1.0);
        set_vibrance(-9.0);
        assert_eq!(snapshot().vibrance, -0.20);
        set_contrast(9.0);
        assert_eq!(snapshot().contrast, 0.25);
        set_sharpen(9.0);
        assert_eq!(snapshot().sharpen, 0.50);
        set_exposure(1.0);
        assert!((snapshot().exposure_mul - 2.0).abs() < 1e-5);
        reset();
    }
}
