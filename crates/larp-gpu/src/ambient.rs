// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::pipeline::builder_runs`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (`CS_ScreenProbes_TemporalResolve_*`) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! That a stand-in can be put there, and in which of the program's images,
//! is beloooo's find (VIctory-Belobug-AMD, 06031237, 4f45ab88, cd9f78ce,
//! GPL-3.0-or-later), which puts a constant there, shaded in creases from the
//! scene's depth. The estimate here is worked out from the frame instead, so
//! it follows the hour, the room and its lamps by itself: the light the
//! visible surfaces send out (the title keeps it for its own screen traces:
//! `CS_CacheScreenSpaceRadiance`, the frame before) is averaged in 64x36
//! cells, and every point gets the mean of the cells weighted by the share of
//! its surroundings they cover, as a directional value (first-order harmonics
//! at 160x90 points, taken between them by depth).
//!
//! What it assumes: what is not on screen sends out what is (with a slow
//! mean of the last seconds, so that turning into a dark corner is not black
//! at once). No occlusion but the creases'.
//!
//! With the builder running the title's rays find something and its traced
//! diffuse light is its own; but while the structures its rays walk are
//! partly wrong, that light flickers and goes black indoors (walls and
//! ceilings under lit lamps). `LARP_AMBIENT_RT=<least>,<most>` (off by
//! default, [`rt_band`]) keeps the diffuse stand-in on with rays too, and
//! keeps what the resolve left between `least` and `most` times the
//! estimate (`LARP_AMBIENT`'s share: without one, or with a constant,
//! the band does nothing); reflections and the air stay the title's then,
//! and `LARP_PROBE_NEUTRAL` does not replace the traced light.
//! From avatarmanz/VIctory-7900XTX 77137b9 and 126acb3 (GPL-3.0-or-later),
//! which ships it at 0.7,1.5.
//!
//! `LARP_AMBIENT`:
//! - unset or `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//! - `constant:<level>`: the constant, as beloooo's fork has it.
//!
//! `LARP_PROBE_NEUTRAL=<level>` replaces diffuse screen-probe light with
//! neutral irradiance (positive finite, capped at 2; unset/0: unchanged).
//! This opt-in workaround removes stale flashing colour and valid indirect
//! colour alike. It follows only direct, nonempty diffuse resolves, requires
//! the existing stand-in to be enabled, and does not read depth or UI pixels.
//!
//! `LARP_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//! `LARP_AMBIENT_ONCE=1`: one bounce of the title's own light, without the
//! stand-in's light coming back to it ([`once`]).
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `LARP_AMBIENT_AIR`
//! bounds what the air scatters by a multiple of the light around.
//!
//! Reflections are traced too, at half the picture's size: rays the
//! title's screen-space march resolves (`CS_ResolveScreenSpace`) take the
//! light seen on screen; the others go to the structures, find nothing, and
//! `CS_RayMiss` gives each the sky's light from the sky's cube maps (in a
//! cutscene frame, capture haze2: 10 to 30 against 0.01 to 0.1 for the room
//! the eyes and floors are in, and blue). `LARP_AMBIENT_SPECULAR` puts in,
//! right after that program, the same estimate taken along the reflected
//! direction ([`Role::Miss`]); the screen-space resolve that comes next
//! still writes what it found over it.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering as AtomicOrdering};

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

/// larp never builds the title's ray-tracing structures (LARP_RT_MISS): its rays find nothing.
fn builder_runs() -> bool {
    false
}

/// Programs of the title the stand-in follows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    /// Resolves the diffuse light.
    Resolve,
    /// Checkerboard `_CB` variant of `CS_ScreenProbes_TemporalResolve`, whose
    /// diffuse output is at `(1, 184)` instead of `(1, 176)`.
    ResolveCb,
    /// Keeps the light visible surfaces send out.
    Radiance,
    /// Adds the lamps' light to what the air scatters (the last program
    /// that writes that volume before it is summed up along the view).
    Air,
    /// Spatially filters the alpha light froxels (`CS_SpatialFilterAlpha`,
    /// 32x16x64 R11G11B10F read by glass, smoke, particles, air).
    Alpha,
    /// Gives the reflection rays that found nothing the sky's light
    /// (`CS_RayMiss`, not `CS_RayMiss_Volumetrics` nor the screen probes').
    Miss,
    /// Bounds missed screen-space reflections (`CS_ResolveScreenSpace`) by
    /// the visible/room light so interiors are not flooded with outdoor sky.
    Reflection,
    /// Bounds the final full-res R9G9B9E5 reflection resolve outputs
    /// (`CS_TemporalResolve2_Opaque`, `CS_TemporalResolve1_Opaque`,
    /// `CS_TemporalResolveOpaque`, `CS_TemporalResolve1_Alpha`) that lighting
    /// actually reads (including rough/cloth reflections and 1px seam edges).
    /// `0` = Resolve2_Opaque, `1` = Resolve1_Opaque/Alpha, `2` = ResolveOpaque.
    TemporalReflect(u8),
    /// Bounds the particle light atlas (`ptfx_CS_lightAtlas*`) by the room's
    /// slow average light so indoor dust motes do not receive un-occluded sky.
    Particles,
}

impl Role {
    pub(crate) const fn is_resolve(self) -> bool {
        matches!(self, Self::Resolve | Self::ResolveCb)
    }

    const fn log_bit(self) -> u32 {
        match self {
            Self::Resolve => 1 << 0,
            Self::ResolveCb => 1 << 1,
            Self::Radiance => 1 << 2,
            Self::Air => 1 << 3,
            Self::Alpha => 1 << 4,
            Self::Miss => 1 << 5,
            Self::Reflection => 1 << 6,
            Self::TemporalReflect(0) => 1 << 7,
            Self::TemporalReflect(1) => 1 << 8,
            Self::TemporalReflect(_) => 1 << 9,
            Self::Particles => 1 << 10,
        }
    }
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve_CB") {
        Some(Role::ResolveCb)
    } else if has(b"CS_ScreenProbes_TemporalResolve") {
        Some(Role::Resolve)
    } else if has(b"CS_CacheScreenSpaceRadiance") {
        Some(Role::Radiance)
    } else if has(b"CS_AccumulateLocalLightInscatteringVolume") {
        Some(Role::Air)
    } else if has(b"CS_SpatialFilterAlpha") {
        Some(Role::Alpha)
    } else if is_miss(container) {
        Some(Role::Miss)
    } else if has(b"CS_ResolveScreenSpace") {
        Some(Role::Reflection)
    } else if has(b"CS_TemporalResolve2_Opaque") {
        Some(Role::TemporalReflect(0))
    } else if has(b"CS_TemporalResolve1_Opaque") || has(b"CS_TemporalResolve1_Alpha") {
        Some(Role::TemporalReflect(1))
    } else if has(b"CS_TemporalResolveOpaque") {
        Some(Role::TemporalReflect(2))
    } else if has(b"ptfx_CS_lightAtlas") {
        Some(Role::Particles)
    } else {
        None
    }
}

/// `CS_RayMiss_` and the eight hex digits of a variant's hash.
fn is_miss(container: &[u8]) -> bool {
    const NAME: &[u8] = b"CS_RayMiss_";
    container.windows(NAME.len() + 9).any(|w| {
        w.starts_with(NAME) && w[NAME.len()..NAME.len() + 8].iter().all(u8::is_ascii_hexdigit) && w[NAME.len() + 8] == b'_'
    })
}

/// Where the resolve writes the diffuse light (R9G9B9E5 as 32-bit integers)
/// and reads the scene's depth, and where the other writes the light of
/// visible surfaces: root parameter and place in its table, in dwords.
pub(crate) const LIGHT: (u8, u32) = (1, 176);
pub(crate) const LIGHT_CB: (u8, u32) = (1, 184);
pub(crate) const SPECULAR_PACKED: (u8, u32) = (1, 152);
pub(crate) const SPECULAR_TRANS_PACKED: (u8, u32) = (1, 160);
pub(crate) const SPECULAR_TRANS: (u8, u32) = (1, 168);
pub(crate) const SPECULAR: (u8, u32) = (1, 192);
pub(crate) const SPECULAR_2_UNPACKED: (u8, u32) = (1, 200);
pub(crate) const DEPTH: (u8, u32) = (0, 464);
pub(crate) const RADIANCE: (u8, u32) = (1, 16);
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where `CS_SpatialFilterAlpha` writes the filtered alpha light froxels (32x16x64, R11G11B10F).
pub(crate) const ALPHA: (u8, u32) = (1, 24);
/// Where screen-space reflections are written (`CS_ResolveScreenSpace`).
pub(crate) const REFLECTION: (u8, u32) = (1, 128);
/// Final full-res R9G9B9E5 reflection outputs written by `CS_TemporalResolve*`.
pub(crate) const REFLECTED: [(u8, u32); 2] = [(1, 128), (1, 144)];
pub(crate) const REFLECTED_1: [(u8, u32); 2] = [(1, 136), (1, 152)];
pub(crate) const REFLECTED_PLAIN: [(u8, u32); 2] = [(1, 120), (1, 136)];
/// Where the particle light atlas is written (`ptfx_CS_lightAtlas*`, R9G9B9E5 as uint).
pub(crate) const PARTICLE_LIGHT: (u8, u32) = (1, 104);
/// Where the miss program writes the reflected light (R11G11B10, half the
/// picture's size) and where it reads the depth it is given (a 32-bit depth
/// of the picture's size).
pub(crate) const MISS_LIGHT: (u8, u32) = (1, 104);
pub(crate) const MISS_DEPTH: (u8, u32) = (0, 1000);
/// The miss program's first root constant: which surfaces its rays are of.
pub(crate) const MISS_OPAQUE: u32 = 0;
pub(crate) const MISS_ALPHA: u32 = 1;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Set {
    Off,
    Estimate(f32),
    Constant(f32),
}

fn parse(set: &str) -> Set {
    let set = set.trim();
    let number = |t: &str| t.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0);
    match set.strip_prefix("constant:") {
        Some(level) => number(level).map_or(Set::Off, Set::Constant),
        None => number(set).map_or(Set::Off, Set::Estimate),
    }
}

fn set_cell() -> &'static Mutex<Set> {
    static SET: OnceLock<Mutex<Set>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(parse(&std::env::var("LARP_AMBIENT").unwrap_or_default())))
}

fn set() -> Set {
    *set_cell().lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn set_live(spec: &str) {
    let parsed = parse(spec);
    *set_cell().lock().unwrap_or_else(|e| e.into_inner()) = parsed;
    tracing::info!(?parsed, "ambient stand-in: updated live from F1 menu");
}

/// Whether the stand-in runs after the title's program of `role`: set, and
/// the title's rays find nothing; or, with them, the band asked for, the
/// estimate on and the program one of the diffuse light's ([`runs`]). With
/// no stand-in set the builder is not asked (asking it can make its
/// pipelines).
pub(crate) fn on(role: Role) -> bool {
    watch_live();
    let set = set();
    if set == Set::Off && specular().is_none() {
        return false;
    }
    let builder = builder_runs();
    runs(role, true, matches!(set, Set::Estimate(_)), builder, builder && band_now().is_some())
}

/// `LARP_AMBIENT_LIVE=<file>` (larp port): the file is read again whenever it
/// changes (a thread of ours looks every half second), its `key=value` lines
/// setting the stand-in while the title runs: `ambient` (as `LARP_AMBIENT`;
/// `0`: off), `once`, `chroma` (`1`: on), `air`, `specular`, `hue`, `self`,
/// `calm`, `knee`, `least`, `most`, `night` (as their variables). For trying
/// settings without a restart.
fn watch_live() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let Some(path) = std::env::var_os("LARP_AMBIENT_LIVE").filter(|p| !p.is_empty()) else {
            return;
        };
        let path = std::path::PathBuf::from(path);
        let made = std::thread::Builder::new().name("larp-ambient-live".into()).spawn(move || {
            let mut seen = None;
            loop {
                let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
                if stamp.is_some() && stamp != seen {
                    seen = stamp;
                    if let Ok(text) = std::fs::read_to_string(&path) {
                        // `skip=<hash>,...`: programs dropped while the title runs (test builds);
                        // no such line clears them.
                        let skip = text.lines().find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == "skip"));
                        crate::pipeline::set_live_skips(skip.map_or("", |(_, v)| v.trim()));
                        for line in text.lines() {
                            let Some((key, value)) = line.split_once('=') else { continue };
                            let value = value.trim();
                            match key.trim() {
                                "ambient" => set_live(value),
                                "once" => set_once_live(value == "1"),
                                "air" => set_air_live(value),
                                "specular" => set_specular_live(value),
                                "chroma" => set_chroma_scrub_live(value == "1"),
                                "hue" => set_hue_live(value),
                                "self" => set_self_live(value),
                                "calm" => set_calm_live(value),
                                "knee" => set_knee_live(value),
                                "night" => set_night_live(value),
                                "evsoft" => crate::planes::set_exposure_soft_live(value),
                                "least" | "most" => set_bound_live(key.trim(), value),
                                "neutral" => set_neutral_live(value),
                                "raymiss" => {
                                    raymiss_keep_cell().store(value == "1", AtomicOrdering::Relaxed);
                                    tracing::info!(keep = value == "1", "reflections' miss program: updated live");
                                }
                                "replaced" => {
                                    miss_replaced_cell().store(value != "0", AtomicOrdering::Relaxed);
                                    tracing::info!(on = value != "0", "reflections' miss program left out where the stand-in replaces it: updated live");
                                }
                                _ => {}
                            }
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        });
        if let Err(e) = made {
            tracing::warn!(error = %e, "no thread to read LARP_AMBIENT_LIVE");
        }
    });
}

fn raymiss_keep_cell() -> &'static AtomicBool {
    static KEEP: OnceLock<AtomicBool> = OnceLock::new();
    KEEP.get_or_init(|| AtomicBool::new(std::env::var_os("LARP_RAYMISS_KEEP").is_some_and(|v| v == "1")))
}

/// Whether the reflections' miss program is left out for opaque and
/// transparent surfaces (`crate::draw`'s `sky_miss_left_out`): yes unless
/// `LARP_RAYMISS_KEEP=1` or `raymiss=1` in `LARP_AMBIENT_LIVE`.
pub(crate) fn skip_sky_miss() -> bool {
    watch_live();
    !raymiss_keep_cell().load(AtomicOrdering::Relaxed)
}

fn miss_replaced_cell() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    // Off unless asked (`LARP_RAYMISS_REPLACED=1`, or `replaced=1` live): the
    // stand-in leaves the sky's texels as they were, and with the program
    // left out nothing writes them again, so they keep the sky of the first
    // frames (a sunset's orange), which the title's resolve then spreads in
    // patches over cars and bins after the camera moves (7/12). No gain
    // measured against running the program (16.8 img/s either way).
    ON.get_or_init(|| AtomicBool::new(std::env::var_os("LARP_RAYMISS_REPLACED").is_some_and(|v| v == "1")))
}

/// Whether a kept miss program (`raymiss=1`) of opaque or transparent surfaces
/// may be left out when the reflections' stand-in records in its place
/// (`crate::draw`): with no share of the title's sky kept (`specular=<share>`
/// or `<share>,0`), the stand-in writes every texel but the sky's from its own
/// estimate (`reflect_light`: `lerp(found, was, 0)`), so the program's ~3 ms a
/// frame on a GTX 1080 (960x540) bought nothing but the sky's texels, which
/// keep what the screen-space passes found, as with `raymiss=0`. On unless
/// `LARP_RAYMISS_REPLACED=0` or `replaced=0` in `LARP_AMBIENT_LIVE`.
pub(crate) fn miss_replaced() -> bool {
    watch_live();
    miss_replaced_cell().load(AtomicOrdering::Relaxed) && matches!(specular(), Some(s) if s.sky == 0.0)
}

/// [`on`] from what it depends on: `any` stand-in set, the diffuse one an
/// `estimate`, the `builder` running, the `band` asked for. Frames where the
/// builder rests count as frames without rays, as for `LARP_AMBIENT`.
fn runs(role: Role, any: bool, estimate: bool, builder: bool, band: bool) -> bool {
    if builder {
        band && estimate && matches!(role, Role::Resolve | Role::ResolveCb | Role::Radiance)
    } else {
        any
    }
}

/// With ray tracing (`LARP_AMBIENT_RT=<least>,<most>`; unset: off, the
/// title's own light whenever the builder runs): the diffuse light the
/// title's resolve leaves is kept between `least` and `most` times the
/// estimate, its detail inside the band, its swings and black rooms not.
/// The estimate is `LARP_AMBIENT`'s share (`victory play` sets 0.8): with
/// it unset or a constant, the band does nothing, and says so once.
/// (77137b9's third field, a share of its own, is not taken.)
#[derive(Clone, Copy, PartialEq, Debug)]
struct Band {
    least: f32,
    most: f32,
}

/// What `LARP_AMBIENT_RT` is when only `LARP_AB` names it.
#[cfg(feature = "diagnostics")]
const BAND: Band = Band { least: 0.7, most: 1.5 };

fn parse_band(set: &str) -> Option<Band> {
    let mut parts = set.split(',').map(|p| p.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0));
    let least = parts.next().flatten()?;
    // The top is never under the floor; a missing top is four times, as without rays.
    let most = parts.next().flatten().unwrap_or(4.0).max(least).max(1e-3);
    Some(Band { least, most })
}

fn rt_band() -> Option<Band> {
    static SET: OnceLock<Option<Band>> = OnceLock::new();
    *SET.get_or_init(|| {
        let text = std::env::var("LARP_AMBIENT_RT").ok()?;
        let Some(band) = parse_band(&text) else {
            tracing::warn!(set = %text, "LARP_AMBIENT_RT is not <least>,<most>: no band");
            return None;
        };
        if !matches!(set(), Set::Estimate(_)) {
            tracing::warn!("LARP_AMBIENT_RT needs LARP_AMBIENT=<share> (the estimate): no band");
            return None;
        }
        if text.split(',').count() > 2 {
            tracing::warn!(set = %text, "LARP_AMBIENT_RT: only <least>,<most> are taken");
        }
        tracing::info!(least = band.least, most = band.most, "the stand-in keeps the traced indirect light in a band (LARP_AMBIENT_RT)");
        Some(band)
    })
}

/// The band now: with `LARP_AB` naming `LARP_AMBIENT_RT` (diagnostics
/// builds), on and off while the title runs, at its value or 0.7,1.5.
fn band_now() -> Option<Band> {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = None::<bool> {
        return on.then(|| rt_band().unwrap_or(BAND));
    }
    rt_band()
}

/// The multiples of the estimate the title's leftover light is kept
/// between ([`bounds_of`]).
fn bounds() -> (f32, f32) {
    let (least, most) = match band_now() {
        Some(band) => bounds_of(Some(band), builder_runs()),
        None => bounds_of(None, false),
    };
    let set_least = f32::from_bits(least_cell().load(AtomicOrdering::Relaxed));
    let set_most = f32::from_bits(most_cell().load(AtomicOrdering::Relaxed));
    let least = if set_least > 0.0 { set_least } else { least };
    (least, if set_most > 0.0 { set_most.max(least) } else { most })
}

/// `least=` / `most=` of the live file (`LARP_AMBIENT_LEAST`,
/// `LARP_AMBIENT_MOST`; 0 or unset: the band's, 1 and 4 without rays): the
/// floor and top of the title's own light, in multiples of the estimate.
/// A lower top: rooms darker by day (the sky the rays find through walls);
/// a higher one: more of the title's light outdoors.
fn least_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_LEAST").unwrap_or_default(), 0.0, 1.0e3).to_bits()))
}

fn most_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_MOST").unwrap_or_default(), 0.0, 1.0e3).to_bits()))
}

fn set_bound_live(which: &str, spec: &str) {
    let val = parse_factor(spec, 0.0, 1.0e3);
    let cell = if which == "least" { least_cell() } else { most_cell() };
    cell.store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(which, val, "the title's own light kept between multiples of the estimate: updated live");
}

/// With rays and a band, the band's; else at least the estimate and at most
/// four times it.
fn bounds_of(band: Option<Band>, builder: bool) -> (f32, f32) {
    match band {
        Some(b) if builder => (b.least, b.most),
        _ => (1.0, 4.0),
    }
}

/// `LARP_AMBIENT_SPECULAR=<share>[,<sky>]`: reflections whose rays found
/// nothing take `share` of the estimate along the reflected direction
/// instead of the sky's light; `sky` (0 to 1, 0 if not given) of them stays
/// the title's sky, made no brighter than the estimate. Unset or 0: the
/// title's sky.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Specular {
    share: f32,
    sky: f32,
}

fn parse_specular(set: &str) -> Option<Specular> {
    let mut parts = set.split(',').map(|t| t.trim().parse::<f32>().ok().filter(|v| v.is_finite()));
    let share = parts.next().flatten().filter(|v| *v > 0.0)?;
    let sky = parts.next().flatten().map_or(0.0, |v| v.clamp(0.0, 1.0));
    Some(Specular { share, sky })
}

fn specular_cell() -> &'static Mutex<Option<Specular>> {
    static SET: OnceLock<Mutex<Option<Specular>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(parse_specular(&std::env::var("LARP_AMBIENT_SPECULAR").unwrap_or_default())))
}

fn specular() -> Option<Specular> {
    *specular_cell().lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn set_specular_live(spec: &str) {
    let parsed = parse_specular(spec);
    *specular_cell().lock().unwrap_or_else(|e| e.into_inner()) = parsed;
    tracing::info!(?parsed, "ambient specular: updated live from F1 menu");
}

fn specular_alpha_cell() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| AtomicBool::new(!std::env::var("LARP_AMBIENT_SPECULAR_ALPHA").is_ok_and(|v| v.trim() == "0")))
}

pub(crate) fn specular_alpha() -> bool {
    specular_alpha_cell().load(AtomicOrdering::Relaxed)
}

pub(crate) fn set_specular_alpha_live(on: bool) {
    specular_alpha_cell().store(on, AtomicOrdering::Relaxed);
    tracing::info!(on, "ambient specular alpha layer: updated live from F1 menu");
}

/// `LARP_AMBIENT_ONCE=1`: the estimate is one bounce of the light the
/// title's own lighting put there, not of the stand-in's too.
///
/// The light the visible surfaces send out (the estimate's source) is that of
/// the frame before, which the stand-in had raised: its own light comes back
/// to it, reflected. With a share `level` of what surfaces send out, and
/// surfaces sending out a share `a` of the light they get (`e` their own),
/// the light settles at `level * e / (1 - level * a)` instead of
/// `level * (a * l + e)`: at 0.8 and walls that send out 0.6, 1.9 times
/// one bounce, more near pale surfaces and lamps (the overexposed rooms).
/// With this switch the raise notes, at the 25 places of each cell that the
/// next keep reads, which share of the light there is the title's own; the
/// keep counts each place's light by that share. Light that is the
/// surface's own (lamps) is counted down as well where the stand-in raised
/// it: shortcut, no albedo to tell the two apart.
fn once_cell() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| AtomicBool::new(std::env::var_os("LARP_AMBIENT_ONCE").is_some_and(|v| v == "1")))
}

fn once() -> bool {
    once_cell().load(AtomicOrdering::Relaxed)
}

pub(crate) fn set_once_live(on: bool) {
    once_cell().store(on, AtomicOrdering::Relaxed);
    tracing::info!(on, "ambient 1-bounce: updated live from F1 menu");
}

fn parse_air(spec: &str) -> f32 {
    spec.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
}

fn air_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_air(&std::env::var("LARP_AMBIENT_AIR").unwrap_or_default()).to_bits()))
}

/// The most the air scatters, as a multiple of the light around
/// (`LARP_AMBIENT_AIR=<multiple>`; unset or 0: what the title has).
fn air() -> f32 {
    f32::from_bits(air_cell().load(AtomicOrdering::Relaxed))
}

pub(crate) fn set_air_live(spec: &str) {
    let val = parse_air(spec);
    air_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "ambient fog cap: updated live from F1 menu");
}

fn chroma_scrub_cell() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| AtomicBool::new(chroma_scrub_for(std::env::var_os("LARP_AMBIENT_CHROMA_SCRUB").as_deref())))
}

/// Chromatic probe-garbage scrub (default ON; opt-out via
/// `LARP_AMBIENT_CHROMA_SCRUB=0`): drops magenta, violet, acid-green,
/// electric-cyan, and chartreuse/lime spikes left by unbuilt or stale screen
/// probes in No-RT mode while preserving neutral daylight, blue sky,
/// coastal/deep water tones, warm lighting, and natural foliage bounce.
fn chroma_scrub() -> bool {
    chroma_scrub_cell().load(AtomicOrdering::Relaxed)
}

pub(crate) fn set_chroma_scrub_live(on: bool) {
    chroma_scrub_cell().store(on, AtomicOrdering::Relaxed);
    tracing::info!(on, "ambient chroma scrub: updated live from F1 menu");
}

fn chroma_scrub_for(env: Option<&std::ffi::OsStr>) -> bool {
    !env.is_some_and(|v| v == "0")
}

/// The most missed reflections / resolve specular UAVs may carry, as a multiple
/// of the surrounding light (`LARP_AMBIENT_REFLECTION=<multiple>`, default 1.5;
/// `0`: off). Indoors, `filter_reflection` further tightens this to `0.25x`.
fn reflection_clamp() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| match std::env::var("LARP_AMBIENT_REFLECTION") {
        Ok(set) => set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v >= 0.0).unwrap_or(1.5),
        Err(_) => 1.5,
    })
}

/// The most the particle light atlas (`ptfx_CS_lightAtlas*`) may carry, as a
/// multiple of the slow room average light (`LARP_AMBIENT_PARTICLES=<multiple>`,
/// default 1.5; `0`: off).
fn particles_clamp() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| match std::env::var("LARP_AMBIENT_PARTICLES") {
        Ok(set) => set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v >= 0.0).unwrap_or(1.5),
        Err(_) => 1.5,
    })
}

/// A factor from a variable or a live line: empty is `default`, anything
/// not a finite number from 0 to `top` is `default` too.
fn parse_factor(spec: &str, default: f32, top: f32) -> f32 {
    match spec.trim() {
        "" => default,
        s => s.parse().ok().filter(|v: &f32| v.is_finite() && (0.0..=top).contains(v)).unwrap_or(default),
    }
}

/// Without rays the stand-in's light comes back to it: the estimate is made
/// from what the surfaces sent out the frame before, which it had raised.
/// Where surfaces send back a share `a` of it, the light settles at
/// `level * e / (1 - level * a)` and runs away once `level * a` nears 1: on a
/// GTX 1080 (7/12) the inside of Jason's house went all red at 3.5 (wood and
/// lamps send back most of the red), the canal at night pink at 4.5.
///
/// `LARP_AMBIENT_HUE=<multiple>` (default 1.6; `0`: no bound): no channel of
/// the stand-in's light above that multiple of its luminance, so no colour
/// can run away on its own (warm lamp light is ~1.5, red running away 3+).
fn hue_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_HUE").unwrap_or_default(), 1.6, 100.0).to_bits()))
}

fn hue() -> f32 {
    f32::from_bits(hue_cell().load(AtomicOrdering::Relaxed))
}

pub(crate) fn set_hue_live(spec: &str) {
    let val = parse_factor(spec, 1.6, 100.0);
    hue_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "ambient hue bound: updated live");
}

/// `LARP_AMBIENT_SELF=<share>` (0 to 1, default 0.7; `0`: off): at the 25
/// places of each cell the keep reads, the raise notes the light it left
/// there; the keep takes that share of it back off what the place sends out
/// (no more than the place sends). Places a lamp or the sun lights send out
/// far more than the stand-in put there and keep nearly all of it; places
/// lit by the stand-in alone keep `1 - share` of it. What comes back to the
/// stand-in is then mostly the title's own light: the level can go higher
/// before it runs away. Unlike `once`, which counted every place down by the
/// share of the title's light (nothing at all where the probes' rays are
/// left out), lit places are not taken away.
fn self_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_SELF").unwrap_or_default(), 0.7, 1.0).to_bits()))
}

fn self_share() -> f32 {
    f32::from_bits(self_cell().load(AtomicOrdering::Relaxed))
}

pub(crate) fn set_self_live(spec: &str) {
    let val = parse_factor(spec, 0.7, 1.0);
    self_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "ambient own light taken back: updated live");
}

/// `LARP_AMBIENT_CALM=<share>` (0 to 0.95, default 0.7; `0`: off): the share
/// of each cell's estimate kept from the frames before, the rest from this
/// frame. Made afresh every frame from what is on the screen, the estimate
/// moved with every step (the character covering other cells, the self share
/// of the frame before): on a GTX 1080 (7/12) the light of a house across the
/// canal rose and fell by a quarter in half a second with nothing moving but
/// the trees. At 0.7 a change is two thirds through in three frames.
fn calm_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_CALM").unwrap_or_default(), 0.7, 0.95).to_bits()))
}

fn calm() -> f32 {
    f32::from_bits(calm_cell().load(AtomicOrdering::Relaxed))
}

pub(crate) fn set_calm_live(spec: &str) {
    let val = parse_factor(spec, 0.7, 0.95);
    calm_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "ambient estimate kept from the frames before: updated live");
}

/// `LARP_AMBIENT_KNEE=<light>` (`0`, the default: off): the level is given in
/// full in the dark and less as the scene's slow mean (what the surfaces send
/// out, before the level) grows, half of it where the mean is `knee`. A level
/// that lit Jason's house at night (6 on a GTX 1080, 7/12) made it far too
/// bright in daylight. For the diffuse light only the floor eases (the top
/// of the title's own light stays whole): outdoors by day a floor of 6 times
/// the estimate was above the title's steady sky light and the light followed
/// what the screen showed while driving.
fn knee_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_KNEE").unwrap_or_default(), 0.0, 1.0e6).to_bits()))
}

fn knee() -> f32 {
    f32::from_bits(knee_cell().load(AtomicOrdering::Relaxed))
}

pub(crate) fn set_knee_live(spec: &str) {
    let val = parse_factor(spec, 0.0, 1.0e6);
    knee_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "ambient level eased in bright scenes: updated live");
}

/// `LARP_AMBIENT_NIGHT=<light>` (`0`, the default: off; live `night=`): the
/// least light the raise leaves anywhere, whatever the screen shows, in the
/// title's units (a luminance), times the creases' shade. For outdoors at
/// night away from lamps, where the estimate is near nothing.
fn night_cell() -> &'static AtomicU32 {
    static SET: OnceLock<AtomicU32> = OnceLock::new();
    SET.get_or_init(|| AtomicU32::new(parse_factor(&std::env::var("LARP_AMBIENT_NIGHT").unwrap_or_default(), 0.0, 1.0e6).to_bits()))
}

fn night() -> f32 {
    f32::from_bits(night_cell().load(AtomicOrdering::Relaxed))
}

pub(crate) fn set_night_live(spec: &str) {
    let val = parse_factor(spec, 0.0, 1.0e6);
    night_cell().store(val.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(val, "the raise's own floor at night: updated live");
}

/// Strength and radius of the creases' shade.
fn shade() -> [f32; 2] {
    static SET: OnceLock<[f32; 2]> = OnceLock::new();
    *SET.get_or_init(|| {
        let mut shade = [1.0, 0.6];
        let set = std::env::var("LARP_AMBIENT_SHADE").unwrap_or_default();
        for (to, v) in shade.iter_mut().zip(set.split(',')) {
            if let Ok(v) = v.trim().parse() {
                *to = v;
            }
        }
        shade
    })
}

const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=21, b0), DescriptorTable(SRV(t0, flags=DESCRIPTORS_VOLATILE)), DescriptorTable(UAV(u0)), UAV(u1), UAV(u2)"
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float once;
    uint chroma_scrub;
    float least;
    float hue; float self_k;
    float calm; float knee;
    float night;
    float refl; float particles;
};
Texture2D<float> depth : register(t0);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are, from SHARES on the share of the title's own
// light at each of the 25 places of a cell the keep reads (x) and the light
// the raise left there (yzw; all 0: never written), and at ROOM_IN the
// near-surface room mean (rgb) + upper-half sky openness (a).
#define SHARES (2 * CELLS + 1)
#define ROOM_IN (SHARES + 25 * CELLS)
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

float3 unpack(uint v) {
    return float3(v & 511, (v >> 9) & 511, (v >> 18) & 511) * exp2(float(v >> 27) - 24.0);
}
uint pack(float3 c) {
    c = clamp(c, 0.0, 65408.0);
    float top = max(c.r, max(c.g, c.b));
    int e = clamp(int(floor(log2(max(top, 1e-9)))) + 16, 0, 31);
    float scale = exp2(float(24 - e));
    if (top * scale >= 511.5) { e = min(e + 1, 31); scale = exp2(float(24 - e)); }
    uint3 m = min(uint3(c * scale + 0.5), 511u);
    return m.r | (m.g << 9) | (m.b << 18) | (uint(e) << 27);
}

// The share of `level` given in a scene as bright as the slow mean says
// (`knee`): all of it in the dark, half where the mean is `knee`, less in
// daylight.
float lit_share() {
    float m = dot(max(cells[CELLS].rgb, 0.0), LUMA);
    m = isnan(m) || isinf(m) ? 0.0 : m;
    return knee > 0.0 ? knee / (knee + m) : 1.0;
}

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

// Bilinear interpolation of `seen_there` across the coarse (PX, PY) probe grid.
float3 sample_seen_there(float2 uv) {
    float2 g = clamp(uv * float2(PX, PY) - 0.5, float2(0.0, 0.0), float2(PX - 1, PY - 1));
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float3 acc = 0.0;
    for (int k = 0; k < 4; k++) {
        int2 q = min(g0 + int2(k & 1, k >> 1), int2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        float3 s = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        float w = (k & 1 ? f.x : 1.0 - f.x) * (k >> 1 ? f.y : 1.0 - f.y);
        acc += w * s;
    }
    return acc;
}

// 5-rule chromatic probe-garbage detector (ported from AURA v1.1.0):
// catches NaN/Inf, magenta/pink, electric violet, acid green, electric cyan,
// and chartreuse/lime spikes from uninitialized/aliased probe memory in No-RT.
bool is_probe_garbage(float3 c) {
    if (any(isnan(c)) || any(isinf(c))) return true;
    if (c.g < 0.78 * min(c.r, c.b) && max(c.r, c.b) > 0.015) return true;
    if (c.b > 3.5 * c.g && c.b > 1.35 * c.r && c.b > 0.015) return true;
    if (c.g > 1.42 * max(c.r, c.b) && c.g > 0.015) return true;
    if (c.r < 0.30 * min(c.g, c.b) && c.g > 0.85 * c.b && max(c.g, c.b) > 0.015) return true;
    if (c.b < 0.25 * min(c.r, c.g) && c.g > 0.88 * c.r && max(c.r, c.g) > 0.04) return true;
    return false;
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    float3 sum = 0;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        uint2 p = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        float3 c = max(radiance[p], 0.0);
        c = any(isnan(c)) || any(isinf(c)) ? 0.0 : c;
        float4 share = cells[SHARES + (at.y * CX + at.x) * 25 + y * 5 + x];
        float3 own = max(share.yzw, 0.0);
        own = any(isnan(own)) || any(isinf(own)) ? 0.0 : own;
        // The stand-in's own light sent back (`self_k`): a lit place sends
        // out far more than it got from the stand-in and keeps nearly all.
        c -= self_k * min(c, own);
        // Lamps and glints count, but not for everything.
        c /= max(1.0, dot(c, LUMA) / 20.0);
        // Not the stand-in's own light, reflected (`once`).
        sum += once > 0.0 && dot(own, float3(1.0, 1.0, 1.0)) > 0.0 ? c * saturate(share.x) : c;
    }
    // Part of it kept from the frames before (`calm`): the light does not
    // jump with each step.
    float3 now = sum / 25.0;
    float4 was = cells[at.y * CX + at.x];
    bool held = was.a > 0.0 && !any(isnan(was.rgb)) && !any(isinf(was.rgb));
    cells[at.y * CX + at.x] = float4(held ? lerp(now, max(was.rgb, 0.0), saturate(calm)) : now, 1.0);
}
[RootSignature(RS)]
[numthreads(1, 1, 1)]
void mean() {
    float3 sum = 0;
    float3 near_sum = 0;
    float near_n = 0;
    float sky_top = 0;
    float valid_top = 0;
    for (uint i = 0; i < CELLS; i++) {
        float3 rgb = cells[i].rgb;
        sum += rgb;
        float4 pos = cells[CELLS + 1 + i];
        if (pos.w > 0.0) {
            if (pos.z < 40.0) {
                near_sum += rgb;
                near_n += 1.0;
            }
            if (i < CELLS / 2) {
                valid_top += 1.0;
                if (pos.z > 40.0) sky_top += 1.0;
            }
        }
    }
    float4 was = cells[CELLS];
    float3 now = sum / CELLS;
    cells[CELLS] = float4(was.a > 0.0 ? lerp(was.rgb, now, follow) : now, 1.0);

    float3 near_now = near_n > 0.0 ? (near_sum / near_n) : now;
    float open_now = valid_top > 0.0 ? (sky_top / valid_top) : 1.0;
    float4 was_in = cells[ROOM_IN];
    float3 near_rgb = was.a > 0.0 ? lerp(was_in.rgb, near_now, follow) : near_now;
    float open_val = was.a > 0.0 ? lerp(was_in.a, open_now, follow) : open_now;
    cells[ROOM_IN] = float4(near_rgb, open_val);
}
#endif

#ifdef PLACE
[RootSignature(RS)]
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
}
#endif

#ifdef GATHER
// 8 x 8 points a group (PY = 90: the last row of groups is partly past the
// points, those threads only help load). The cells come through the group's
// memory TILE at a time and each point sums them in the same order as one
// thread reading the buffer would: 16-thread groups that each read all 2304
// cells from the buffer took ~1.4 ms a call on a GTX 1080 (3 a frame).
// CELLS (2304) is 9 tiles.
#define TILE 256
groupshared float4 tile_at[TILE];
groupshared float3 tile_light[TILE];
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void gather(uint3 at : SV_DispatchThreadID, uint li : SV_GroupIndex) {
    bool inside = at.x < PX && at.y < PY;
    float2 size = float2(width, height);
    uint2 q = min(at.xy, uint2(PX - 1, PY - 1));
    float3 p = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size);
    float r2 = 0.25 + 0.0025 * p.z * p.z;
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    [loop]
    for (uint base = 0; base < CELLS; base += TILE) {
        GroupMemoryBarrierWithGroupSync();
        for (uint k = li; k < TILE; k += 64) {
            tile_at[k] = cells[CELLS + 1 + base + k];
            tile_light[k] = cells[base + k].rgb;
        }
        GroupMemoryBarrierWithGroupSync();
        [loop]
        for (uint j = 0; j < TILE; j++) {
            float4 c = tile_at[j];
            float3 L = tile_light[j];
            float3 d = c.xyz - p;
            float dd = dot(d, d);
            float w = c.w / (dd + r2);
            float3 dir = d / sqrt(dd + 0.25 * r2);
            whole += w;
            toward += w * dir;
            light += w * L;
            red += w * L.r * dir;
            green += w * L.g * dir;
            blue += w * L.b * dir;
        }
    }
    if (!inside) return;
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(red / whole - light.r * toward, light.r);
    points[at0 + 1] = float4(green / whole - light.g * toward, light.g);
    points[at0 + 2] = float4(blue / whole - light.b * toward, light.b);
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is).
[RootSignature(RS)]
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    float3 seen_there = sample_seen_there((float2(at.xy) + 0.5) / float2(w, h));
    float far = float(at.z) / float(d);
    float cap = air * lerp(dot(cells[CELLS].rgb, LUMA), dot(seen_there, LUMA), far);
    float3 c = scattered[at];
    if (chroma_scrub != 0 && is_probe_garbage(c)) {
        scattered[at] = 0.0;
        return;
    }
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef REFLECT
RWTexture2D<float3> reflected : register(u0);
// Each texel of the reflections' image (half the picture's size): the light
// the points around send along the reflected direction, as `raise` takes it
// along the normal; `level` is the share, `constant` the share of the
// title's sky kept, made no brighter than that.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void reflect_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float2 size = float2(width, height);
    int2 p = int2((float2(at.xy) + 0.5) * size / float2(w, h));
    float3 c = seen(p, size);
    // Nothing is reflected by the sky.
    if (c.z >= 999.0) return;
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    float3 v = normalize(c);
    float3 ray = v - 2.0 * dot(v, n) * n;
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float wgt = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += wgt * points[at0];
        sg += wgt * points[at0 + 1];
        sb += wgt * points[at0 + 2];
        sum += wgt;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    // Radiance from the first moments: three times the direction's share
    // for an even spread of directions, a little less for a smooth image.
    float3 found = all + 2.0 * float3(dot(sr.xyz, ray), dot(sg.xyz, ray), dot(sb.xyz, ray)) / sum;
    found = clamp(found, 0.1 * all, 3.0 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level * lit_share();
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    if (hue > 0.0) found = min(found, hue * dot(found, LUMA) + 1e-6);
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    if (chroma_scrub != 0 && is_probe_garbage(was)) was = 0.0;
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#ifdef BOUND
RWTexture2D<float3> reflected : register(u0);
// The same image where the scene's depth was not among the program's tables
// (no point, no normal, so no reflected direction): each texel takes the
// light the points around the surface seen there hold, whatever its
// direction, and the room's slow mean before any point was gathered
// (`strength`: 1 once they were). `level` and `constant` as above.
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void bound_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float3 found = cells[CELLS].rgb;
    if (strength > 0.0) {
        uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        found = lerp(seen_there, found, 0.2);
    }
    found *= level * lit_share();
    found = any(isnan(found)) || any(isinf(found)) ? 0.0 : max(found, 0.0);
    if (hue > 0.0) found = min(found, hue * dot(found, LUMA) + 1e-6);
    float3 was = reflected[at.xy];
    was = any(isnan(was)) || any(isinf(was)) ? 0.0 : max(was, 0.0);
    if (chroma_scrub != 0 && is_probe_garbage(was)) was = 0.0;
    float has = dot(was, LUMA);
    was *= min(1.0, dot(found, LUMA) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    // How open it is (as in beloooo's cd9f78ce).
    float open = 1.0;
    float px = min(radius * size.y / (2.0 * tan_y * c.z), 128.0);
    float noise = frac(52.9829189 * frac(dot(float2(p), float2(0.06711056, 0.00583715))));
    if (strength > 0.0 && px >= 1.5 && c.z < 400.0) {
        float sum = 0.0;
        const int N = 12;
        for (int i = 0; i < N; i++) {
            float a = i * 2.399963 + noise * 6.2831853;
            float2 o = float2(cos(a), sin(a)) * (sqrt((i + 0.5) / N) * px);
            float3 v = seen(p + int2(round(o)), size) - c;
            float vv = dot(v, v);
            float over = dot(v, n) - 0.004 * c.z - 0.005;
            sum += max(over, 0.0) / sqrt(vv + 1e-6) * saturate(1.0 - vv / (radius * radius));
        }
        open = saturate(1.0 - strength * 2.0 * sum / N);
    }
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    // Between the four points around, those at its own depth first; which
    // four is dithered a little.
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    float4 sr = 0, sg = 0, sb = 0;
    float sum = 0;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float z = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size).z;
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        float w = (b.x * b.y + 1e-3) / (0.02 + abs(z - c.z) / c.z);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = lerp(found, cells[CELLS].rgb, 0.2) * level * open;
    found = (isnan(found) || isinf(found)) ? 0.0 : max(found, 0.0);
    // No colour runs away on its own (`hue`).
    if (hue > 0.0) found = min(found, hue * dot(found, LUMA) + 1e-6);
    float3 was = unpack(light[p]);
    was = (isnan(was) || isinf(was)) ? 0.0 : max(was, 0.0);
    // Magenta/violet garbage the probes' memory held (green far under red and
    // blue): dropped, as VIctory-Belobug-AMD does (ambient.rs, "Filter magenta
    // garbage probes"). Seen on an RTX 5080 as a purple-blue glow on a lit
    // sheet of paper in the prison cell; not an AMD-only fault.
    if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
    // And the bluer kind of it (blue over 2.5x green and over red): left as
    // a faint violet by the line above. The sky's light keeps green above
    // 0.4x blue, sunsets keep blue low, so neither is touched.
    if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
    if (chroma_scrub != 0 && is_probe_garbage(was)) was = 0.0;
    // What the program left counts as far as it can be true: the sky's light
    // outdoors, not the blocks of other memory.
    float top = max(dot(found, LUMA) * most, 1e-6);
    float has = dot(was, LUMA);
    was *= min(1.0, top / max(has, 1e-6));
    // Never under `least` times the estimate (1 without rays; the band's with
    // them), a floor that eases in bright scenes (`knee`): outdoors by day the
    // title's own light, steady, is kept instead of an estimate that follows
    // what the screen shows (driving, 7/12); the top above stays whole, for
    // rooms by day lit by the sky the rays find through walls.
    float3 now = max(was, found * least * lit_share());
    // A floor of its own, not from the screen (`night`): a place outdoors at
    // night that nothing on the screen lights was left black (7/12, by the
    // canal behind Jason's house). Faintly cool, as moonlight; shaded in the
    // creases. By day the title's light is far above it.
    if (night > 0.0) now = max(now, float3(0.937, 1.012, 1.065) * night * open);
    light[p] = pack(now);
    {
        // At the places the next keep reads, the share of the light that is
        // the title's own (`once`) and the light left there (`self_k`).
        float2 gc = (float2(p) + 0.5) / size * float2(CX, CY);
        uint2 cell = min(uint2(gc), uint2(CX - 1, CY - 1));
        uint2 k = min(uint2((gc - float2(cell)) * 5.0), uint2(4, 4));
        uint2 q = uint2((float2(cell) + (float2(k) + 0.5) / 5.0) * size / float2(CX, CY));
        if (q.x == uint(p.x) && q.y == uint(p.y)) {
            float share = dot(was, LUMA) / max(dot(now, LUMA), 1e-6);
            cells[SHARES + (cell.y * CX + cell.x) * 25 + k.y * 5 + k.x] = float4(share, now);
        }
    }
}
#endif

#if defined(REFLECTION) || defined(REFLECTION_PACKED)
float3 filter_reflection(uint2 xy, uint w, uint h, float3 c, inout bool changed) {
    float3 seen_there = sample_seen_there((float2(xy) + 0.5) / float2(w, h));
    float3 avg = cells[CELLS].rgb;
    float4 room_in = cells[ROOM_IN];
    float indoor = 1.0 - smoothstep(0.12, 0.35, room_in.a);
    float room_luma = dot(avg, LUMA);
    float seen_luma = dot(seen_there, LUMA);
    float3 near_avg = room_in.rgb;
    float near_luma = dot(near_avg, LUMA);
    // Outdoors, keep reflections anchored to local surface luminance (with a 0.25x
    // global floor) so shaded cars/clothes under canopies do not inherit full-sun
    // parking lot luminance as bright 1px white seam outlines or glowing shirts.
    float out_ref_luma = max(seen_luma, room_luma * 0.25);
    float in_ref_luma = min(near_luma, max(seen_luma, near_luma * 0.35));
    float ref_luma = lerp(out_ref_luma, in_ref_luma, indoor);
    float3 out_room = seen_luma > room_luma * 0.25 ? seen_there : avg;
    float3 in_room = seen_luma < near_luma ? seen_there : near_avg;
    float3 room = lerp(out_room, in_room, indoor);
    float eff_refl = lerp(refl, min(refl, 0.25), indoor);
    float cap = constant > 0.0 ? constant : max(ref_luma * eff_refl, 1e-6);

    if (chroma_scrub != 0 && is_probe_garbage(c)) {
        c = 0.0;
        changed = true;
    }
    if (indoor > 0.0 && constant == 0.0) {
        float rg = max(c.r, c.g);
        float blue_excess = saturate((c.b - rg) / max(c.b, 1e-4));
        float room_rg = max(near_avg.r, near_avg.g);
        float room_blue = saturate((near_avg.b - room_rg) / max(near_avg.b, 1e-4));
        float sky_tint = saturate((blue_excess - room_blue) * 3.0) * indoor;
        if (sky_tint > 0.0) {
            float has0 = dot(c, LUMA);
            float near_has = max(near_luma, 1e-6);
            float3 tinted = near_avg * (has0 / near_has);
            c = lerp(c, tinted * 0.35, sky_tint);
            changed = true;
        }
    }
    float has = dot(c, LUMA);
    if (has > cap) {
        float t = max(saturate((has - cap) / max(has, 1e-6)), indoor * 0.85);
        float3 scaled = c * (cap / has);
        float room_has = dot(room, LUMA);
        float3 neutral = constant > 0.0 ? float3(1.0, 0.98, 0.94) * cap : (room_has > 1e-6 ? room * (cap / room_has) : 0.0);
        c = lerp(scaled, neutral, t);
        changed = true;
    }
    return c;
}
#endif

#ifdef REFLECTION
RWTexture2D<float3> reflection_tex : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void clamp_reflection(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflection_tex.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float3 orig = reflection_tex[at.xy];
    bool changed = any(isnan(orig)) || any(isinf(orig)) || orig.r < 0.0 || orig.g < 0.0 || orig.b < 0.0;
    float3 c = changed ? (any(isnan(orig)) || any(isinf(orig)) ? 0.0 : max(orig, 0.0)) : orig;
    c = filter_reflection(at.xy, w, h, c, changed);
    if (changed) reflection_tex[at.xy] = c;
}
#endif

#ifdef REFLECTION_PACKED
RWTexture2D<uint> reflection_u32 : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void clamp_reflection_u32(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflection_u32.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    uint raw = reflection_u32[at.xy];
    if (raw == 0u) return;
    bool changed = false;
    float3 c = filter_reflection(at.xy, w, h, unpack(raw), changed);
    if (changed) reflection_u32[at.xy] = pack(c);
}
#endif

#ifdef PARTICLES
RWTexture2D<uint> particle_light : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void clamp_particles(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    particle_light.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    uint raw = particle_light[at.xy];
    if (raw == 0u) return;
    float3 avg = cells[CELLS].rgb;
    float room_luma = dot(avg, LUMA);
    float cap = constant > 0.0 ? constant : max(room_luma * particles, 1e-6);
    float3 c = unpack(raw);
    float has = dot(c, LUMA);
    if (has > cap) {
        float t = saturate((has - cap) / max(has, 1e-6));
        float3 scaled = c * (cap / has);
        float3 neutral = constant > 0.0 ? float3(1.0, 0.98, 0.94) * cap : (room_luma > 1e-6 ? avg * (cap / room_luma) : 0.0);
        particle_light[at.xy] = pack(lerp(scaled, neutral, t));
    }
}
#endif
"#;

/// The passes' root constants (the `Set` cbuffer of [`SOURCE`]), and the
/// places in them of the band's top and floor (`most`, `least`).
const WORDS: usize = 21;
const MOST: usize = 9;
const LEAST: usize = 13;

/// Bytes of the cells' buffer and of the points'.
const CELLS: u64 = 64 * 36;
const CELL_BYTES: u64 = (2 * CELLS + 1 + 25 * CELLS + 1) * 16;
const POINT_BYTES: u64 = 160 * 90 * 48;

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    /// `None`: it did not compile (the others stand all the same).
    bound: Option<ID3D12PipelineState>,
    reflection: ID3D12PipelineState,
    reflection_u32: ID3D12PipelineState,
    particles: ID3D12PipelineState,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> windows::core::Result<Pass> {
    let mut root: Option<ID3D12RootSignature> = None;
    let mut pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(&format!("#define {part}\n{SOURCE}"), entry, s!("cs_5_1"))?;
        // SAFETY: the root signature is inside the shader; plain creations.
        unsafe {
            if root.is_none() {
                root = Some(device.CreateRootSignature(0, &code)?);
            }
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            device.CreateComputePipelineState(&desc)
        }
    };
    let keep = pipeline("KEEP", s!("keep"))?;
    let mean = pipeline("KEEP", s!("mean"))?;
    let place = pipeline("PLACE", s!("place"))?;
    let gather = pipeline("GATHER", s!("gather"))?;
    let raise = pipeline("RAISE", s!("raise"))?;
    let air = pipeline("AIR", s!("clear_air"))?;
    let reflect = pipeline("REFLECT", s!("reflect_light"))?;
    let bound = pipeline("BOUND", s!("bound_light"))
        .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for reflections without the scene's depth"))
        .ok();
    let reflection = pipeline("REFLECTION", s!("clamp_reflection"))?;
    let reflection_u32 = pipeline("REFLECTION_PACKED", s!("clamp_reflection_u32"))?;
    let particles = pipeline("PARTICLES", s!("clamp_particles"))?;
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root: root.ok_or_else(windows::core::Error::empty)?,
        keep,
        mean,
        place,
        gather,
        raise,
        air,
        reflect,
        bound,
        reflection,
        reflection_u32,
        particles,
        cells: made(CELL_BYTES)?,
        points: made(POINT_BYTES)?,
    })
}

static PASS: OnceLock<Option<Pass>> = OnceLock::new();

fn build() -> Option<Pass> {
    let host = host()?;
    make(&host.device, |bytes| host.uav_buffer(crate::hostmem::Pool::Bind, bytes))
        .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for the indirect light"))
        .ok()
}

/// Whether the passes are made by a thread of ours and left out until they
/// are (`LARP_AMBIENT_ASIDE=1`). Made by the list thread that first wants
/// them, the seven creations took the driver as long as the title's own
/// pipelines in a run with an empty cache, tens of seconds; the list threads
/// behind it waited too, the submission they were translating stood at the
/// head of the line, and the present behind it with the title's thread in it
/// past the title's 30 s watchdog.
fn aside() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_AMBIENT_ASIDE").is_some_and(|v| v == "1"))
}

fn pass() -> Option<&'static Pass> {
    if !aside() {
        return PASS.get_or_init(build).as_ref();
    }
    static ASKED: std::sync::Once = std::sync::Once::new();
    ASKED.call_once(|| {
        let made = std::thread::Builder::new()
            .name("victory-ambient".into())
            .spawn(|| {
                let began = std::time::Instant::now();
                PASS.get_or_init(build);
                tracing::info!(
                    ms = began.elapsed().as_millis() as u64,
                    "the passes of the stand-in for the indirect light are made"
                );
            });
        if let Err(e) = made {
            tracing::warn!(error = %e, "no thread to make the stand-in for the indirect light");
            let _ = PASS.set(None);
        }
    });
    PASS.get()?.as_ref()
}

/// For the light of a mirror's view ([`crate::mirror`]): what the resolve's
/// stand-in gives a room, to be given to the mirror's view too. The cells
/// (their last one the slow mean of the light the picture sends out) and the
/// points (each colour's light at a place of the picture, in `w`), both
/// buffers in the unordered access state; the share of the estimate and the
/// constant. `None` while the stand-in is off or has kept no frame yet.
pub(crate) fn around() -> Option<(&'static ID3D12Resource, &'static ID3D12Resource, f32, f32)> {
    let (level, constant) = match set() {
        Set::Off => return None,
        Set::Estimate(level) => (level, 0.0),
        Set::Constant(level) => (0.0, level),
    };
    if constant == 0.0 && !KEPT.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let pass = pass()?;
    Some((&pass.cells, &pass.points, level, constant))
}

fn uav_barrier(list: &ID3D12GraphicsCommandList) {
    let barrier = D3D12_RESOURCE_BARRIER { Type: D3D12_RESOURCE_BARRIER_TYPE_UAV, ..Default::default() };
    // SAFETY: an open list; the barrier names no resource.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

fn parse_neutral(value: &str) -> Option<f32> {
    value.trim().parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).map(|v| v.min(2.0))
}

fn neutral_cell() -> &'static AtomicU32 {
    static LEVEL: OnceLock<AtomicU32> = OnceLock::new();
    LEVEL.get_or_init(|| {
        let level = parse_neutral(&std::env::var("LARP_PROBE_NEUTRAL").unwrap_or_default());
        AtomicU32::new(level.unwrap_or(0.0).to_bits())
    })
}

pub(crate) fn neutral_level() -> Option<f32> {
    Some(f32::from_bits(neutral_cell().load(AtomicOrdering::Relaxed))).filter(|v| *v > 0.0)
}

/// `neutral=<level>` of `LARP_AMBIENT_LIVE` (0: off).
fn set_neutral_live(spec: &str) {
    let level = parse_neutral(spec).unwrap_or(0.0);
    neutral_cell().store(level.to_bits(), AtomicOrdering::Relaxed);
    tracing::info!(level, "probe neutral: updated live");
}

fn neutral_image(role: Role, desc: &D3D12_RESOURCE_DESC) -> bool {
    role == Role::Resolve
        && desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.Format == windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT
        && desc.SampleDesc.Count == 1
        && desc.DepthOrArraySize == 1
        && desc.Width > 0 && desc.Width <= u64::from(u32::MAX) && desc.Height > 0
}

/// A default UAV uses mip zero; explicit views must name a 2D R32_UINT
/// mip-zero colour plane so full-resource dispatch bounds are valid.
pub(crate) fn neutral_uav(words: Option<&[u32; 10]>) -> bool {
    words.is_none_or(|d| crate::resource::pc_format(d[0]) == 42 && d[1] == 4 && d[4] == 0 && d[5] == 0)
}

const NEUTRAL_SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=3, b0), DescriptorTable(UAV(u0))"
cbuffer Params : register(b0) { float level; uint width; uint height; };
RWTexture2D<uint> light : register(u0);
uint pack(float3 c) {
    float peak = max(c.r, max(c.g, c.b));
    int exponent = max(-16, int(floor(log2(max(peak, 1e-9))))) + 1;
    float scale = exp2(float(exponent - 9));
    uint3 m = uint3(floor(c / scale + 0.5));
    if (max(m.r, max(m.g, m.b)) > 511) {
        exponent++; scale *= 2; m = uint3(floor(c / scale + 0.5));
    }
    return (uint(exponent + 15) << 27) | m.r | (m.g << 9) | (m.b << 18);
}
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void neutral(uint3 at : SV_DispatchThreadID) {
    if (at.x >= width || at.y >= height) return;
    light[at.xy] = pack(float3(1.0, 0.98, 0.94) * level);
}
"#;

struct NeutralPass {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}

fn make_neutral(device: &ID3D12Device) -> windows::core::Result<NeutralPass> {
    let code = crate::host::compile(NEUTRAL_SOURCE, s!("neutral"), s!("cs_5_1"))?;
    // SAFETY: the shader contains its root signature; the code lives through creation.
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &code)?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        Ok(NeutralPass { root, pipeline: device.CreateComputePipelineState(&desc)? })
    }
}

/// Replaces only the diffuse probe UAV, before materials and the UI are composed.
/// Called after a direct nonempty dispatch, even when no matching depth exists.
pub(crate) fn neutral_after(list: &HostList, role: Role, desc: &D3D12_RESOURCE_DESC, image: D3D12_GPU_DESCRIPTOR_HANDLE) -> bool {
    let Some(level) = neutral_level().filter(|_| neutral_image(role, desc)) else { return false };
    // With rays (here only with `LARP_AMBIENT_RT`'s band, [`on`]) the
    // band's keep and raise run instead: the traced light is kept, not replaced.
    if builder_runs() {
        return false;
    }
    static PASS: OnceLock<Option<NeutralPass>> = OnceLock::new();
    let Some(pass) = PASS.get_or_init(|| {
        make_neutral(&host()?.device)
            .inspect_err(|error| tracing::warn!(%error, "neutral probe replacement unavailable"))
            .ok()
    }) else { return false };
    let words = [level.to_bits(), desc.Width as u32, desc.Height];
    let l = &list.list;
    // SAFETY: the title just wrote this UAV; its heap remains set and its
    // lifetime is held by the title's dispatch. No depth descriptor is bound.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, 3, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, image);
        l.SetPipelineState(&pass.pipeline);
        l.Dispatch((desc.Width as u32).div_ceil(8), desc.Height.div_ceil(8), 1);
        uav_barrier(l);
    }
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(level, "neutral probe replacement recorded (LARP_PROBE_NEUTRAL)"));
    true
}

/// Whether the light of a frame has been kept: the estimate has something
/// to begin with.
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the points have been gathered once (by either stand-in): what
/// [`without_depth`] may read of them.
static GATHERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `LARP_AMBIENT_SPECULAR_BOUND=1` (off by default): a dispatch of the miss
/// program whose tables hold the rays' image and no depth of the picture is
/// followed all the same, by [`without_depth`].
///
/// Why: in the title's first minutes (the office of the opening, sessions
/// 2026-11-28 00:37 and 00:45) the place of the depth held a 1x1 texture and
/// no table entry was a depth of twice the image's size, so the stand-in ran
/// in no frame for about three minutes: 241 to 570 dispatches every ten
/// seconds left with the sky's light, in a room a hundred times darker. Skin,
/// glasses and eyes mirrored the sky.
fn bound_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_AMBIENT_SPECULAR_BOUND").is_some_and(|v| v == "1"))
}

/// What the passes read and write, as views in the heap the list has set.
pub(crate) struct Views {
    /// The image the title's program just wrote.
    pub(crate) image: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The scene's depth, for [`Role::Resolve`].
    pub(crate) depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    /// The size of the image, and how many slices it has.
    pub(crate) size: [u32; 2],
    pub(crate) slices: u32,
    /// The size of the depth (the image's but for [`Role::Miss`]).
    pub(crate) depth_size: [u32; 2],
    /// Optional packed specular/caustic UAV bound alongside [`LIGHT`] in [`Role::Resolve`] (R9G9B9E5 as uint).
    pub(crate) specular_packed: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// Optional unpacked specular/caustic UAV bound alongside [`LIGHT`] in [`Role::Resolve`] (R11G11B10F).
    pub(crate) specular: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// Optional packed secondary specular / sheen / translucent UAV at (1, 160) (R9G9B9E5 as uint).
    pub(crate) specular_trans_packed: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// Optional unpacked secondary specular / sheen / translucent UAV at (1, 168) (R11G11B10F).
    pub(crate) specular_trans: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// Optional unpacked primary specular UAV at (1, 200) (R11G11B10F).
    pub(crate) specular_unpacked2: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
}

/// For the line every ten seconds: what the stand-in for reflections did.
struct Said {
    /// Dispatches of the miss program it followed, frames they were in,
    /// and those it left as they were: of water, and before a frame's
    /// light was kept (or no tables).
    ran: AtomicU64,
    frames: AtomicU64,
    water: AtomicU64,
    not_ready: AtomicU64,
    /// Those followed without a depth ([`without_depth`]).
    bound: AtomicU64,
    last_frame: AtomicU64,
    /// Bit 0 opaque surfaces, 1 alpha, 2 water, 3 others.
    layers: AtomicU64,
}

static SAID_MISS: Said = Said {
    ran: AtomicU64::new(0),
    frames: AtomicU64::new(0),
    water: AtomicU64::new(0),
    not_ready: AtomicU64::new(0),
    bound: AtomicU64::new(0),
    last_frame: AtomicU64::new(u64::MAX),
    layers: AtomicU64::new(0),
};

/// What came of a dispatch of the miss program, counted for the line.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum MissNote {
    Ran(u32),
    Water,
    NotReady,
    /// Followed without a depth ([`without_depth`]).
    Bound,
}

/// Counts what came of a dispatch of the miss program; every ten seconds an
/// info line says it, so a run shows that the stand-in ran and where.
pub(crate) fn note_miss(note: MissNote) {
    use AtomicOrdering::Relaxed;
    if specular().is_none() {
        return;
    }
    let s = &SAID_MISS;
    match note {
        MissNote::Ran(layer) => {
            s.ran.fetch_add(1, Relaxed);
            s.layers.fetch_or(1 << layer.min(3), Relaxed);
            let frame = crate::frame::current();
            if s.last_frame.swap(frame, Relaxed) != frame {
                s.frames.fetch_add(1, Relaxed);
            }
        }
        MissNote::Water => {
            s.water.fetch_add(1, Relaxed);
        }
        MissNote::NotReady => {
            s.not_ready.fetch_add(1, Relaxed);
        }
        MissNote::Bound => {
            s.bound.fetch_add(1, Relaxed);
        }
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    let Some(since) = *last else {
        *last = Some(now);
        return;
    };
    if now.duration_since(since).as_secs_f32() < 10.0 {
        return;
    }
    *last = Some(now);
    let layers = s.layers.swap(0, Relaxed);
    let named: Vec<&str> = [(1, "opaque"), (2, "alpha"), (4, "water"), (8, "other")]
        .iter()
        .filter(|(bit, _)| layers & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    let Specular { share, sky } = specular().unwrap_or(Specular { share: 0.0, sky: 0.0 });
    tracing::info!(
        "a stand-in for reflections (LARP_AMBIENT_SPECULAR={share},{sky}) in the last {:.0} s: \
         {} frames, {} dispatches of CS_RayMiss followed (surfaces: {}), each by an estimate along \
         the reflected direction put in right after it (before CS_ResolveScreenSpace); {} of water or the alpha layer \
         and {} before a frame's light was kept left as the title had them; {} without a depth among their tables \
         given the light around instead, whatever its direction (LARP_AMBIENT_SPECULAR_BOUND=1: now {})",
        now.duration_since(since).as_secs_f32(),
        s.frames.swap(0, Relaxed),
        s.ran.swap(0, Relaxed),
        if named.is_empty() { "none".to_owned() } else { named.join(", ") },
        s.water.swap(0, Relaxed),
        s.not_ready.swap(0, Relaxed),
        s.bound.swap(0, Relaxed),
        if bound_asked() { "on" } else { "off" },
    );
}

/// After a dispatch of the miss program whose tables hold the rays' image
/// (`views.image`) and no depth of the picture, in `list` with the program's
/// view heap set ([`bound_asked`]). No point and no normal can be had, so no
/// reflected direction: every texel takes the light the points gathered
/// around the surface seen there (last frame's, by its place on screen), and
/// the room's slow mean before any were gathered. The screen-space resolve
/// that comes next still writes what it found over it, as after [`after`].
/// Replaces the list's compute root signature and pipeline; false if it
/// recorded nothing (the switch is off, or no frame's light was kept yet).
pub(crate) fn without_depth(list: &HostList, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    let Some(Specular { share, sky }) = specular() else {
        return false;
    };
    if !bound_asked() || !KEPT.load(Ordering::Relaxed) {
        return false;
    }
    let Some(pass) = pass() else {
        return false;
    };
    let Some(bound) = &pass.bound else {
        return false;
    };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            size = ?views.size,
            share,
            sky,
            "a stand-in for reflections without the scene's depth (LARP_AMBIENT_SPECULAR_BOUND=1)"
        );
    });
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let gathered = if GATHERED.load(Ordering::Relaxed) { 1.0f32 } else { 0.0 };
    let mut words = [0u32; WORDS];
    for (to, v) in words.iter_mut().zip([share, sky, gathered]) {
        *to = v.to_bits();
    }
    // bound_light reads `chroma_scrub`, `hue`, and `knee` too.
    words[12] = u32::from(chroma_scrub());
    words[14] = hue().to_bits();
    words[17] = knee().to_bits();
    let l = &list.list;
    // SAFETY: an open list with the heap of the view set; the title's program
    // has just written the image through this view, so its texture is in the
    // state the view needs; the pass reads no depth (the table is given the
    // image's view, as the keep is: `draw.rs`); buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.image);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        l.SetPipelineState(bound);
        l.Dispatch(views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
        uav_barrier(l);
    }
    true
}

/// [EXP] Wave 5: `LARP_EXP_AMBIENT_CLEAN=1` skips small secondary/PIP viewports
/// so phone camera / probe passes never clobber the main camera's GI cell buffers.
fn exp_ambient_clean() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("LARP_EXP_AMBIENT_CLEAN").is_some_and(|v| v == "1");
        tracing::info!(active = on, "[EXP] LARP_EXP_AMBIENT_CLEAN={}", u8::from(on));
        on
    })
}

fn is_small_secondary_viewport(size: [u32; 2]) -> bool {
    static SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    // Only skip genuine tiny secondary/PIP/probe viewports (e.g. 80x46).
    // Never skip half-res main GI/RT passes (e.g. 640x360 at 1080p DLSS Performance).
    if size[0] == 0 || size[1] == 0 {
        return false;
    }
    if size[0] < 320 || size[1] < 180 {
        let n = SKIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n == 1 || n.is_power_of_two() {
            tracing::info!(
                width = size[0],
                height = size[1],
                skipped = n,
                "[EXP] ambient_clean: skipped tiny secondary viewport GI overwrite"
            );
        }
        return true;
    }
    false
}

/// The title's frame (its presents so far), the depth's view and size the
/// points were last gathered from, by either stand-in.
static LAST_GATHER: Mutex<Option<(u64, u64, [u32; 2])>> = Mutex::new(None);

/// Whether the points were gathered already in this frame from this depth
/// (`ask`), or (not `ask`) that they now are, whatever was asked. With `ask`,
/// a no is taken as the gather about to be recorded. Off with
/// `LARP_AMBIENT_GATHER_ONCE=0`.
fn gathered_for(views: &Views, ask: bool) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| !std::env::var_os("LARP_AMBIENT_GATHER_ONCE").is_some_and(|v| v == "0"));
    let key = (crate::frame::current(), views.depth.ptr, views.depth_size);
    let mut last = LAST_GATHER.lock().unwrap_or_else(|e| e.into_inner());
    if on && ask && *last == Some(key) {
        return true;
    }
    *last = Some(key);
    false
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    use std::sync::atomic::Ordering;
    if exp_ambient_clean() && is_small_secondary_viewport(views.size) {
        return false;
    }
    let Some(pass) = pass() else {
        return false;
    };
    // The share of the estimate, and the constant (for reflections: the
    // share of the title's sky kept); the keep runs for either stand-in.
    let (level, constant) = match (role, set(), specular()) {
        (Role::Miss, _, Some(s)) => (s.share, s.sky),
        (Role::Miss, _, None) => return false,
        (Role::Radiance, Set::Off, Some(_)) => (0.0, 0.0),
        (_, Set::Off, _) => return false,
        (_, Set::Estimate(level), _) => (level, 0.0f32),
        (_, Set::Constant(level), _) => (0.0, level),
    };
    let estimate = role == Role::Miss || constant == 0.0;
    if role != Role::Radiance && estimate && !KEPT.load(Ordering::Relaxed) {
        if role == Role::Miss {
            note_miss(MissNote::NotReady);
        }
        return false;
    }
    if matches!(role, Role::Air | Role::Alpha) && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    if matches!(role, Role::Reflection | Role::TemporalReflect(_)) && reflection_clamp() == 0.0 {
        return false;
    }
    if role == Role::Particles && particles_clamp() == 0.0 {
        return false;
    }
    static SAID_ROLES: AtomicU32 = AtomicU32::new(0);
    let bit = role.log_bit();
    if SAID_ROLES.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
        tracing::info!(
            ?role,
            size = ?views.size,
            slices = views.slices,
            spec_u32 = views.specular_packed.is_some(),
            spec_f32 = views.specular.is_some(),
            spec_t_u32 = views.specular_trans_packed.is_some(),
            spec_t_f32 = views.specular_trans.is_some(),
            spec2_f32 = views.specular_unpacked2.is_some(),
            level,
            constant,
            "a stand-in for the indirect light"
        );
    }
    list.keep(&pass.cells);
    list.keep(&pass.points);
    let [strength, radius] = shade();
    let floats = [level, constant, strength, radius, 0.1, 0.45];
    let mut words = [0u32; WORDS];
    for (to, v) in words.iter_mut().zip(floats) {
        *to = v.to_bits();
    }
    let (least, most) = bounds();
    words[6] = views.depth_size[0];
    words[7] = views.depth_size[1];
    words[8] = 0.04f32.to_bits();
    words[MOST] = most.to_bits();
    words[10] = air().to_bits();
    words[11] = if once() { 1.0f32 } else { 0.0 }.to_bits();
    words[12] = u32::from(chroma_scrub());
    words[LEAST] = least.to_bits();
    words[14] = hue().to_bits();
    words[15] = self_share().to_bits();
    words[16] = calm().to_bits();
    words[17] = knee().to_bits();
    words[18] = night().to_bits();
    words[19] = reflection_clamp().to_bits();
    words[20] = particles_clamp().to_bits();
    let l = &list.list;
    // SAFETY: an open list with the heap of the views set; the title's
    // program has just used both views, so their textures are in the states
    // these views need; buffers the list keeps.
    unsafe {
        uav_barrier(l);
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(1, views.depth);
        l.SetComputeRootDescriptorTable(2, views.image);
        l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            uav_barrier(l);
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 8, 9, 1);
                run(&pass.mean, 1, 1, 1);
                KEPT.store(true, Ordering::Relaxed);
            }
            Role::Air | Role::Alpha => {
                run(&pass.air, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2));
            }
            Role::Resolve | Role::ResolveCb => {
                if constant == 0.0 {
                    run(&pass.place, 8, 9, 1);
                    run(&pass.gather, 20, 12, 1);
                    GATHERED.store(true, Ordering::Relaxed);
                    gathered_for(views, false);
                }
                run(&pass.raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                if reflection_clamp() > 0.0 {
                    if let Some(spec_u32) = views.specular_packed {
                        l.SetComputeRootDescriptorTable(2, spec_u32);
                        run(&pass.reflection_u32, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                    }
                    if let Some(spec) = views.specular {
                        l.SetComputeRootDescriptorTable(2, spec);
                        run(&pass.reflection, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                    }
                    if let Some(spec_t_u32) = views.specular_trans_packed {
                        l.SetComputeRootDescriptorTable(2, spec_t_u32);
                        run(&pass.reflection_u32, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                    }
                    if let Some(spec_t) = views.specular_trans {
                        l.SetComputeRootDescriptorTable(2, spec_t);
                        run(&pass.reflection, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                    }
                    if let Some(spec2) = views.specular_unpacked2 {
                        l.SetComputeRootDescriptorTable(2, spec2);
                        run(&pass.reflection, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                    }
                }
            }
            Role::Miss => {
                // The points afresh, from this frame's depth: the diffuse
                // stand-in makes them later in the frame. Once a frame and
                // depth: the miss program runs for opaque, then transparent
                // surfaces, of the same picture's depth, and a second place
                // and gather made the same points (~1 ms on a GTX 1080).
                if !gathered_for(views, true) {
                    run(&pass.place, 8, 9, 1);
                    run(&pass.gather, 20, 12, 1);
                    GATHERED.store(true, Ordering::Relaxed);
                }
                run(&pass.reflect, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
            Role::Reflection => {
                run(&pass.reflection, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
            Role::TemporalReflect(_) => {
                run(&pass.reflection_u32, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
            Role::Particles => {
                run(&pass.particles, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
            }
        }
    }
    true
}

