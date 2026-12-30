// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
// Ported from the author's own panels for VIctory and Darner (their `hud.rs`): the palette.
//! What a painted panel is drawn from: the figures of the moment ([`Snapshot`]) and the palette.

/// The figures a painted panel is drawn from, taken every 250–500 ms.
#[derive(Clone, Default)]
pub(super) struct Snapshot {
    /// True for F9 Full (`Size::Medium`), false for F9 Compact (`Size::Small`).
    pub(super) full: bool,
    /// The title's frame rate, its frame time and the 1% / 0.1% lows + max frame.
    pub(super) fps: f64,
    pub(super) frame_ms: f64,
    pub(super) low1_fps: f64,
    pub(super) low1_ms: f64,
    pub(super) low01_fps: f64,
    pub(super) low01_ms: f64,
    pub(super) max_ms: f64,
    /// Frame generation: frames shown for each of the title's (0: off), and whether it is AMD's.
    pub(super) generation: (u32, bool),
    /// Short active FG backend name (`"XeSS"`, `"DLSS"`, `"FSR"`, `"MVFG"`, or `""`).
    pub(super) fg_name: &'static str,
    /// The frames a second the screen shows (generated ones included).
    pub(super) screen_fps: f64,
    /// Whether any frame counts yet (until then the figures show "--").
    pub(super) counted: bool,
    /// Recent frametimes in ms (oldest first) for the F9 Full graph.
    pub(super) recent_ms: Vec<f32>,
    /// Live GPU busy %, VRAM [used, budget], RAM commit bytes, and shaders compiling.
    pub(super) gpu_busy: Option<f32>,
    pub(super) vram: Option<[u64; 2]>,
    pub(super) ram_bytes: u64,
    pub(super) compiling: u64,
    /// Compact 3-line hardware summary `[CPU, GPU (VRAM), RAM]`.
    pub(super) specs: [String; 3],
    pub(super) height: u32,
}

// AMER 7.0 Obsidian Carbon + Crimson HUD palette (F9 Full, unified across Native PC, AmerAsli & Legacy).
pub(super) const O_HEAD: [u8; 3] = [19, 21, 26];      // #13151A
pub(super) const O_LINE: [u8; 3] = [35, 38, 46];      // #23262E
pub(super) const O_EDGE: [u8; 3] = [56, 60, 71];      // #383C47
pub(super) const O_WHITE: [u8; 3] = [245, 246, 248];  // #F5F6F8
pub(super) const O_LABEL: [u8; 3] = [161, 168, 184];  // #A1A8B8
pub(super) const O_MUTED: [u8; 3] = [108, 115, 132];  // #6C7384
pub(super) const O_FG: [u8; 3] = [52, 211, 153];      // #34D399 Emerald
pub(super) const O_WARN: [u8; 3] = [251, 191, 36];    // #FBBF24 Amber
pub(super) const O_BAD: [u8; 3] = [244, 63, 94];      // #F43F5E Rose
pub(super) const O_ACCENT: [u8; 3] = [217, 33, 54];   // #D92136 Crimson

// AMER S6 Edge-Fade Vignette palette (F9 Small, unified across Native PC, AmerAsli & Legacy).
pub(super) const O_S6_WHITE: [u8; 3] = [244, 240, 242];
pub(super) const O_S6_LABEL: [u8; 3] = [180, 164, 170];
pub(super) const O_S6_FG: [u8; 3] = [140, 224, 168];
pub(super) const O_S6_NATIVE: [u8; 3] = [242, 201, 76];
