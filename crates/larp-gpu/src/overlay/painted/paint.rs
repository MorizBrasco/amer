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
    /// Live GPU busy %, VRAM [used, budget], CPU [game%, sys%], RAM commit/free bytes, and shaders compiling.
    pub(super) gpu_busy: Option<f32>,
    pub(super) vram: Option<[u64; 2]>,
    pub(super) cpu: Option<[f32; 2]>,
    pub(super) ram_bytes: u64,
    pub(super) ram_free_bytes: u64,
    pub(super) compiling: u64,
    /// Compact 3-line hardware summary `[CPU, GPU (VRAM), RAM]`.
    pub(super) specs: [String; 3],
    /// Universal hardware sensors populated on the background painter thread.
    pub(super) gpu_watt: Option<f32>,
    pub(super) gpu_tgp: Option<f32>,
    pub(super) gpu_temp: Option<f32>,
    pub(super) gpu_clock_mhz: Option<u32>,
    pub(super) cpu_temp: Option<f32>,
    pub(super) height: u32,
}

// AMER S6 Edge-Fade Vignette palette (F9 Small, unified across Native PC, AmerAsli & Legacy).
pub(super) const O_S6_WHITE: [u8; 3] = [244, 240, 242];
pub(super) const O_S6_LABEL: [u8; 3] = [180, 164, 170];
pub(super) const O_S6_FG: [u8; 3] = [140, 224, 168];
pub(super) const O_S6_NATIVE: [u8; 3] = [242, 201, 76];
