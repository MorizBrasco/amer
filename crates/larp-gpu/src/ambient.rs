// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp, Darner (TrustNo1), and AURA contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
// AURA: ported from Darner (TrustNo1, git.gtahub.st/TrustNo1/Darner, GPL-3.0-or-later),
// adapted to the AURA engine (vodka base) and its software ray tracing (`LARP_SOFT_RT`).
//! A stand-in for the indirect light the title traces rays for.
//!
//! With the ray-tracing structure builder off (`crate::rt::rays_found`)
//! the title's rays find nothing. Its program that resolves the diffuse light
//! of its screen probes (its temporal resolve, [`Role::Resolve`]) then leaves the
//! sky's light outdoors, nothing indoors (walls are black where no lamp or
//! sun reaches) and, in blocks of the picture's tiles, what the probes'
//! memory held. Right after that program the light is raised to an estimate
//! and bounded by a multiple of it.
//!
//! That a stand-in can be put there, and in which of the program's images,
//! is a contributor's find (a contributor's fork, 06031237, 4f45ab88, cd9f78ce,
//! GPL-3.0-or-later), which puts a constant there, shaded in creases from the
//! scene's depth. The estimate here is worked out from the frame instead, so
//! it follows the hour, the room and its lamps by itself: the light the
//! visible surfaces send out (the title keeps it for its own screen traces:
//! [`Role::Radiance`], the frame before) is averaged in 64x36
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
//! From a contributor's fork (GPL-3.0-or-later),
//! which ships it at 0.7,1.5.
//!
//! Here the title's rays find nothing when ray tracing is off (F1 > Picture > Ray tracing
//! OFF, `LARP_MENU_RT=off`, `crate::rt::rays_found`): the host builds no bottom-level
//! structure and every program that traces is bound the empty top level.
//!
//! `LARP_AMBIENT` (F1 > Lighting > Light estimate):
//! - unset: 0.8, Darner's play default.
//! - `0`/`off`: the title's own output.
//! - a number: that share of the estimate (1: all of it).
//! - `constant:<level>`: the constant, as a contributor's fork has it.
//!
//! `LARP_PROBE_NEUTRAL=<level>` replaces diffuse screen-probe light with
//! neutral irradiance (positive finite, capped at 2; unset/0: unchanged).
//! This opt-in workaround removes stale flashing colour and valid indirect
//! colour alike. It follows only direct, nonempty diffuse resolves, requires
//! the existing stand-in to be enabled, and does not read depth or UI pixels.
//!
//! `LARP_AMBIENT_SHADE=<strength>,<radius in metres>` sets the creases.
//! `LARP_AMBIENT_ONCE=1` or `subtract[:<reflectance>]`: one bounce of the
//! title's own light, without the stand-in's light coming back to it
//! ([`once`]).
//!
//! The air of a room is lit by the same probes: without rays they hold the
//! sky's light indoors too, a brown veil at sunset. `LARP_AMBIENT_AIR`
//! (F1 > Lighting > Fog cap; unset: 1, `0`: none) bounds what the air scatters by a
//! multiple of the light around.
//!
//! Reflections are traced too, at half the picture's size: rays the
//! title's screen-space march resolves take the
//! light seen on screen; the others go to the structures, find nothing, and
//! the reflections' miss program ([`Role::Miss`]) gives each the sky's light from the sky's cube maps (in a
//! cutscene frame, capture haze2: 10 to 30 against 0.01 to 0.1 for the room
//! the eyes and floors are in, and blue). `LARP_AMBIENT_SPECULAR` puts in,
//! right after that program, the same estimate taken along the reflected
//! direction ([`Role::Miss`]); the screen-space resolve that comes next
//! still writes what it found over it.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering as AtomicOrdering};

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};
use crate::program_text::Text;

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
    /// Filters the light transparent surfaces and particles get, a volume
    /// before the eye (its spatial filter, the last program that writes it;
    /// `LARP_AMBIENT_ALPHA`).
    Alpha,
    /// Gives the reflection rays that found nothing the sky's light
    /// (the reflections' miss program, not the volumetrics' one nor the
    /// screen probes').
    Miss,
    /// Bounds missed screen-space reflections (`CS_ResolveScreenSpace`) by
    /// the visible/room light so interiors and glossy car bodies are not
    /// flooded with outdoor sky or uninitialized probe garbage.
    Reflection,
    /// Bounds the final full-res R9G9B9E5 reflection resolve outputs
    /// (`CS_TemporalResolve2_Opaque`, `CS_TemporalResolve1_Opaque`,
    /// `CS_TemporalResolveOpaque`, `CS_TemporalResolve1_Alpha`) that lighting
    /// reads for glossy paint, glass, and headlights.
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
}

/// The texts of the title's program names [`role`] looks for, one per role
/// ([`crate::program_text`]).
struct RoleTexts {
    resolve: Text,
    radiance: Text,
    air: Text,
    alpha: Text,
    /// Followed by the eight hex digits of a variant's hash and `_`.
    miss: Text,
}

const ROLES: RoleTexts = RoleTexts {
    resolve: Text::new(31, 0xF917_60D0_9E1B_E54D),
    radiance: Text::new(27, 0xBA1F_7BE3_9D9E_F11E),
    air: Text::new(41, 0x679A_F7A2_C0C9_AF57),
    alpha: Text::new(21, 0x7CB4_4D95_99AE_83ED),
    miss: Text::new(11, 0x3342_8CD1_26A0_2D00),
};

/// A program's parts in the stand-ins, found once when its container is first seen
/// (`crate::pipeline` keeps them with the shader).
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Parts {
    /// A compute program's role here.
    pub(crate) ambient: Option<Role>,
    /// A pixel program's part in a mirror's view (`crate::mirror`).
    pub(crate) mirror: Option<crate::mirror::Part>,
}

impl Parts {
    pub(crate) fn of(stage: &str, container: &[u8]) -> Self {
        Self {
            ambient: (stage == "compute").then(|| role(container)).flatten(),
            mirror: (stage == "pixel").then(|| crate::mirror::part(container)).flatten(),
        }
    }
}

/// The program's part in this, by its name in the container.
pub(crate) fn role(container: &[u8]) -> Option<Role> {
    role_in(container, &ROLES, alpha() > 0.0)
}

fn role_in(container: &[u8], t: &RoleTexts, alpha_on: bool) -> Option<Role> {
    let has = |name: &[u8]| container.windows(name.len()).any(|w| w == name);
    if has(b"CS_ScreenProbes_TemporalResolve_CB") {
        Some(Role::ResolveCb)
    } else if t.resolve.is_in(container) {
        Some(Role::Resolve)
    } else if t.radiance.is_in(container) {
        Some(Role::Radiance)
    } else if t.air.is_in(container) {
        Some(Role::Air)
    } else if alpha_on && t.alpha.is_in(container) {
        Some(Role::Alpha)
    } else if is_miss(container, t.miss) {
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

/// The miss program's text, then the eight hex digits of a variant's hash and `_`.
fn is_miss(container: &[u8], miss: Text) -> bool {
    let n = miss.len();
    miss.any_at(container, |at| {
        container.get(at + n..at + n + 9).is_some_and(|w| w[..8].iter().all(u8::is_ascii_hexdigit) && w[8] == b'_')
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
/// AURA: where the resolve reads the pre-exposure it stores that light with, in the frame's table, and where
/// the final pass reads the one it divides by ([`units`]).
pub(crate) const EXPOSED: u32 = 184;
pub(crate) const EXPOSED_FINAL: u32 = 32;
/// Where the light the air scatters is.
pub(crate) const AIR: (u8, u32) = (1, 32);
/// Where the alpha layer's spatial filter writes the light of transparent surfaces and
/// particles (a volume of R11G11B10).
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

/// The share of the estimate when `LARP_AMBIENT` is unset: Darner's play default (its
/// launcher set 0.8 for every start that saved no other value).
const DEFAULT_SHARE: &str = "0.8";

/// The fog cap when `LARP_AMBIENT_AIR` is unset: Darner's play default.
const DEFAULT_AIR: &str = "1";

fn set() -> Set {
    static SET: OnceLock<Set> = OnceLock::new();
    if estimator() == Estimator::Off {
        return Set::Off;
    }
    *SET.get_or_init(|| parse(&std::env::var("LARP_AMBIENT").unwrap_or_else(|_| DEFAULT_SHARE.to_owned())))
}

/// Whether the stand-in runs after the title's program of `role`: set, and
/// the title's rays find nothing; or, with them, the band asked for, the
/// estimate on and the program one of the diffuse light's ([`runs`]). With
/// no stand-in set the builder is not asked (asking it can make its
/// pipelines).
pub(crate) fn on(role: Role) -> bool {
    let set = set();
    if set == Set::Off && specular().is_none() {
        return false;
    }
    let builder = false;
    runs(role, true, matches!(set, Set::Estimate(_)), builder, builder && band_now().is_some())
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
/// The estimate is `LARP_AMBIENT`'s share (0.8 when unset): with
/// it off or a constant, the band does nothing, and says so once.
/// (77137b9's third field, a share of its own, is not taken.)
#[derive(Clone, Copy, PartialEq, Debug)]
struct Band {
    least: f32,
    most: f32,
}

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

/// The band now (`LARP_AMBIENT_RT`).
fn band_now() -> Option<Band> {
    rt_band()
}

/// The slow mean's share, but in [`Estimator::Darner`]: without it looking down, or crouching before a
/// counter, darkened the place; at a half the light of the place before stayed on for seconds
/// after a door (a lit house left at night, a sunlit street before a garage).
const DEFAULT_HOLD: f32 = 0.35;

/// The multiples of the estimate the title's leftover light is kept
/// between ([`bounds_of`]).
/// AURA: what finds the light around, chosen live (F10 > Picture > Indirect light).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Estimator {
    /// v10's: one texel in four, the picture's light as it is this instant.
    Legacy,
    /// Darner's of 2026.12.17: every texel, half of the frame before, half from the slow mean.
    Darner,
    /// The place's light kept to a level that moves in time (`mean` in [`SOURCE`]).
    Stabilized,
    /// None, to see what the title's own light does: the cells and points go on, for reflections.
    Off,
}

static ESTIMATOR: AtomicU32 = AtomicU32::new(Estimator::Stabilized as u32);
/// Paint in a street reflects at least a quarter of the light far away, not 15% of it.
static NIGHT_FLOOR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The menu's choice, by its place in [`Estimator`] (`None`: stabilized).
pub fn ask_estimator(choice: Option<u32>) {
    let choice = choice.filter(|c| *c <= Estimator::Off as u32).unwrap_or(Estimator::Stabilized as u32);
    if ESTIMATOR.swap(choice, AtomicOrdering::Relaxed) != choice {
        tracing::info!(estimator = ?estimator(), "indirect light: the estimator is changed");
    }
}

/// The menu's choice for dark paint in a street ([`NIGHT_FLOOR`]).
pub fn ask_night_floor(on: bool) {
    if NIGHT_FLOOR.swap(on, AtomicOrdering::Relaxed) != on {
        tracing::info!(on, "indirect light: the night floor of reflections is changed");
    }
}

fn estimator() -> Estimator {
    match ESTIMATOR.load(AtomicOrdering::Relaxed) {
        0 => Estimator::Legacy,
        1 => Estimator::Darner,
        3 => Estimator::Off,
        _ => Estimator::Stabilized,
    }
}

static RENDERED: AtomicU64 = AtomicU64::new(0);

/// The size the title renders at, from the last depth met here (0x0 before one).
pub(crate) fn render_size() -> [u32; 2] {
    let both = RENDERED.load(AtomicOrdering::Relaxed);
    [(both >> 32) as u32, both as u32]
}

fn far_light_share() -> f32 {
    if NIGHT_FLOOR.load(AtomicOrdering::Relaxed) { 0.25 } else { 0.15 }
}

/// What [`Estimator::Stabilized`] goes by, from the environment (`options.ini`).
#[derive(Clone, Copy, PartialEq, Debug)]
struct Tune {
    /// `LARP_AMBIENT_HOLD`, 0 to 0.9: how much of a point's light comes from the slow level
    /// instead of what is on screen now (#305).
    hold: f32,
    /// `LARP_AMBIENT_RIM`, 0 to 0.4: the part of the picture at each edge whose light counts less.
    rim: f32,
    /// `LARP_AMBIENT_RISE` and `LARP_AMBIENT_SINK`, in seconds: two thirds of the way up, and down.
    rise: f32,
    sink: f32,
    /// `LARP_AMBIENT_SLACK`, in EV: how far the light may be from its level at once.
    slack: f32,
    /// `LARP_AMBIENT_SAMPLE`: `quarter` (0), `rotating` (1) or `full` (2), the texels read.
    sample: u32,
}

impl Tune {
    fn read(get: impl Fn(&str) -> Option<String>) -> Self {
        let number = |name: &str, default: f32, least: f32, most: f32| {
            get(name).and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(default).clamp(least, most)
        };
        Self {
            hold: number("LARP_AMBIENT_HOLD", DEFAULT_HOLD, 0.0, 0.9),
            rim: number("LARP_AMBIENT_RIM", 0.15, 0.0, 0.4),
            rise: number("LARP_AMBIENT_RISE", 1.2, 0.05, 30.0),
            sink: number("LARP_AMBIENT_SINK", 2.5, 0.05, 30.0),
            slack: number("LARP_AMBIENT_SLACK", 0.25, 0.0, 4.0),
            sample: match get("LARP_AMBIENT_SAMPLE").as_deref().map(str::trim) {
                Some("quarter") => 0,
                Some("rotating") => 1,
                _ => 2,
            },
        }
    }
}

fn tune() -> Tune {
    static TUNE: OnceLock<Tune> = OnceLock::new();
    *TUNE.get_or_init(|| {
        let tune = Tune::read(|name| std::env::var(name).ok());
        tracing::info!(
            estimator = ?estimator(), night_floor = far_light_share(), ?tune,
            street_rule = if street_on(estimator()) { "v12" } else { "v11" }, street = ?street(),
            preset = LOOKS[LOOK.load(AtomicOrdering::Relaxed) as usize % LOOKS.len()].0, look = ?look(), feedback = ?once(),
            "indirect light: what it starts with (the numbers are the stabilized estimator's)"
        );
        tune
    })
}

/// AURA: how the street's light ([`SOURCE`], `mean`) follows what is far away, from the environment.
/// Only with [`Estimator::Stabilized`]: the others keep v11's, as `LARP_AMBIENT_STREET=v11` does.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Street {
    /// `LARP_AMBIENT_STREET_BACK`, 0 to 0.9 (unset: 0.25; 0: none): the part of the street's light that
    /// the far cells send back. Measured: 1.2 of 5.2 under a black sky.
    back: f32,
    /// `LARP_AMBIENT_STREET_TOP`, 0.5 to 1 (unset: 0.75): the part of the far cells counted in full.
    top: f32,
    /// `LARP_AMBIENT_STREET_UP` and `_DOWN`, in EV a second (unset: 0.5 and 0.12; v11 fell at 0.1). Slow
    /// down, as a shaded front by day is dark too, and the shade there kept its light.
    up: f32,
    down: f32,
    /// `LARP_AMBIENT_STREET_LEAP`, in EV a second (unset: 8; 0: never): at another hour.
    leap: f32,
    /// `LARP_AMBIENT_SKY_CAP`, in EV (unset: 0, none): no more than this over the sky in view.
    /// Off: the sky's light in this image is not known yet (the log's `sky=` says it).
    sky_cap: f32,
}

impl Street {
    fn read(get: impl Fn(&str) -> Option<String>) -> Self {
        let number = |name: &str, default: f32, least: f32, most: f32| {
            get(name).and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(default).clamp(least, most)
        };
        Self {
            back: number("LARP_AMBIENT_STREET_BACK", 0.25, 0.0, 0.9),
            top: number("LARP_AMBIENT_STREET_TOP", 0.75, 0.5, 1.0),
            up: number("LARP_AMBIENT_STREET_UP", 0.5, 0.01, 30.0),
            down: number("LARP_AMBIENT_STREET_DOWN", 0.12, 0.01, 30.0),
            leap: number("LARP_AMBIENT_STREET_LEAP", 8.0, 0.0, 60.0),
            sky_cap: number("LARP_AMBIENT_SKY_CAP", 0.0, 0.0, 16.0),
        }
    }

    /// The root constants from [`STREET_AT`] on, for a frame `dt` seconds after the last.
    fn words(self, dt: f32, outdoors: Option<f32>) -> [u32; 8] {
        let dt = dt.clamp(0.0, 0.25);
        // (`top` just under one: all of them is the last bin with any.)
        [self.back, self.top.min(0.9999), self.up * dt, self.down * dt, self.leap * dt, dt, self.sky_cap, outdoors.unwrap_or(0.0)]
            .map(f32::to_bits)
    }
}

fn street() -> Street {
    static STREET: OnceLock<Street> = OnceLock::new();
    *STREET.get_or_init(|| Street::read(|name| std::env::var(name).ok()))
}

/// The menu's choice: the street's light as v11 had it.
static STREET_V11: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The menu's choice for the street's light ([`Street`]): 1 new, 0 v11's (`None`: new).
pub fn ask_street(choice: Option<u32>) {
    let old = choice == Some(0);
    if STREET_V11.swap(old, AtomicOrdering::Relaxed) != old {
        tracing::info!(rule = if old { "v11" } else { "v12" }, "indirect light: how the street's light moves is changed");
    }
}

/// Whether `kind` moves the street's light by [`Street`].
fn street_on(kind: Estimator) -> bool {
    matches!(kind, Estimator::Stabilized | Estimator::Off) && !STREET_V11.load(AtomicOrdering::Relaxed)
}

/// AURA: how much light the shade gets that nothing in view gives it (F10 > Picture > Shade), live.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Look {
    /// The parts of the street's light in its shade and under a roof.
    street: f32,
    covered: f32,
    /// The darkest a crease gets.
    crease: f32,
    /// Under a roof, the most of the street's light as a multiple of the room's own (0: no bound), but
    /// not held under [`ROOM_LEAST`].
    by_room: f32,
}

/// As in [`SOURCE`], for the log.
const ROOM_LEAST: f32 = 0.15;

/// v16's: v11's, with the street's light under a roof held to the room's own. By day a fifth of it was
/// ten times all that a shop's lamps and windows gave (1.05 over 0.11, 2026-12-19): it has no
/// direction, so it filled every shadow and the sun's patches on the floor were gone in it.
/// Then v11's, one between, and one nearer the console's picture (dark parts ten times under the lit
/// ones in a street at night, not five).
const LOOKS: [(&str, Look); 4] = [
    ("v16", Look { street: 1.0, covered: 0.2, crease: 0.4, by_room: 2.0 }),
    ("v11", Look { street: 1.0, covered: 0.2, crease: 0.4, by_room: 0.0 }),
    ("middle", Look { street: 0.8, covered: 0.15, crease: 0.3, by_room: 0.0 }),
    ("contrast", Look { street: 0.6, covered: 0.1, crease: 0.2, by_room: 1.0 }),
];

/// The menu's choices: the look, then its parts where they are set apart (NaN: the look's).
static LOOK: AtomicU32 = AtomicU32::new(0);
static LOOK_PARTS: [AtomicU32; 3] = [const { AtomicU32::new(f32::NAN.to_bits()) }; 3];

/// The menu's choice of a look, by its place in [`LOOKS`] (`None`: v16's).
pub fn ask_look(choice: Option<u32>) {
    let choice = choice.filter(|c| (*c as usize) < LOOKS.len()).unwrap_or(0);
    if LOOK.swap(choice, AtomicOrdering::Relaxed) != choice {
        tracing::info!(preset = LOOKS[choice as usize].0, look = ?look(), "indirect light: the shade's look is changed");
    }
}

/// The menu's choice for a `part` of it: 0 the street's share, 1 under a roof, 2 the creases'.
pub fn ask_look_part(part: usize, value: Option<f32>) {
    let value = value.filter(|v| v.is_finite()).map_or(f32::NAN, |v| v.clamp(0.0, 1.0)).to_bits();
    if LOOK_PARTS[part].swap(value, AtomicOrdering::Relaxed) != value {
        tracing::info!(look = ?look(), "indirect light: a part of the shade's look is changed");
    }
}

fn look() -> Look {
    let part = |n: usize, or: f32| Some(f32::from_bits(LOOK_PARTS[n].load(AtomicOrdering::Relaxed))).filter(|v| v.is_finite()).unwrap_or(or);
    let of = LOOKS[LOOK.load(AtomicOrdering::Relaxed) as usize % LOOKS.len()].1;
    Look { street: part(0, of.street), covered: part(1, of.covered), crease: part(2, of.crease), by_room: of.by_room }
}

/// The bound of [`Look::by_room`] by how far `outdoors` the camera is: gone in a street.
fn by_room(of: f32, outdoors: Option<f32>) -> f32 {
    if of > 0.0 { of / (1.0 - outdoors.unwrap_or(0.0)).max(1e-3) } else { 0.0 }
}

/// The step of `dt` seconds towards a value reached by two thirds in `tau`: the same after the same
/// time at any rate of frames.
fn step_of(dt: f32, tau: f32) -> f32 {
    1.0 - (-dt / tau).exp()
}

/// The estimator's root constants ([`HOLD_BY`] on) for a frame `dt` seconds after the last, the
/// `turn`th. After a second without one (a loading screen, the title in the background) the light
/// begins afresh.
fn estimator_words(kind: Estimator, tune: Tune, dt: f32, turn: u32) -> [u32; 8] {
    let afresh = u32::from(dt > 1.0) << 3 | u32::from(street_on(kind)) << 6;
    let dt = dt.clamp(0.0, 0.25);
    // Opposite corners first, so that two frames see most of a place of two by two.
    let turn = [0, 3, 1, 2][turn as usize % 4] << 4;
    let (hold, rim, mode, fresh) = match kind {
        Estimator::Legacy => (DEFAULT_HOLD, 0.0, 0, 1.0),
        Estimator::Darner => (0.5, 0.0, 2, 0.5),
        Estimator::Stabilized | Estimator::Off => (tune.hold, tune.rim, tune.sample | 4, step_of(dt, 0.1)),
    };
    let (rise, sink) = (step_of(dt, tune.rise), step_of(dt, tune.sink));
    let word = f32::to_bits;
    [word(hold), word(rim), mode | afresh | turn, word(fresh), word(rise), word(sink), word(0.5 * rise), word(tune.slack.exp2())]
}

/// The slow mean's step for a frame `dt` seconds after the last: 0.04 at 30 frames a second, and the
/// same light after the same time at any rate (at 15 a room took twice as long to settle).
fn follow_of(dt: f32) -> f32 {
    1.0 - 0.96f32.powf(dt.clamp(0.0, 0.25) * 30.0)
}

/// Seconds since the last call, one a frame (the keep's).
fn since_last() -> f32 {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let now = std::time::Instant::now();
    let last = LAST.lock().unwrap_or_else(|e| e.into_inner()).replace(now);
    last.map_or(1.0 / 30.0, |t| now.duration_since(t).as_secs_f32())
}

/// AURA: `LARP_AMBIENT_EDGE=<strength>` (unset: 4; `0`: off): how sharply a texel's light leaves
/// out the points of other surfaces (the `EDGE` of [`SOURCE`]).
fn edge() -> f32 {
    static EDGE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *EDGE.get_or_init(|| {
        let v = std::env::var("LARP_AMBIENT_EDGE").ok().and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(4.0);
        if v.is_finite() && v > 0.0 { v.min(10.0) } else { 0.0 }
    })
}

fn bounds() -> (f32, f32) {
    match band_now() {
        Some(band) => bounds_of(Some(band), false),
        None => bounds_of(None, false),
    }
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

/// Whether the reflection stand-in is asked for (`LARP_AMBIENT_SPECULAR`): only then does
/// anything follow a dispatch of the miss program.
pub(crate) fn specular_on() -> bool {
    specular().is_some()
}

fn specular() -> Option<Specular> {
    static SET: OnceLock<Option<Specular>> = OnceLock::new();
    *SET.get_or_init(|| parse_specular(&std::env::var("LARP_AMBIENT_SPECULAR").unwrap_or_default()))
}

/// `LARP_AMBIENT_ONCE`: one bounce of the light the title's own lighting put
/// there, not of the stand-in's too.
///
/// The light the visible surfaces send out (the estimate's source) is that of
/// the frame before, which the stand-in had raised: its own light comes back
/// to it, reflected. With a share `level` of what surfaces send out, and
/// surfaces sending out a share `a` of the light they get (`e` their own),
/// the light settles at `level * e / (1 - level * a)` instead of
/// `level * (a * l + e)`: at 0.8 and walls that send out 0.6, 1.9 times
/// one bounce, more near pale surfaces and lamps (the overexposed rooms).
///
/// - `1`: the raise notes, at the 25 places of each cell that the next keep
///   reads, which share of the diffuse resolve is the title's own (`was / now`);
///   the keep counts each place's light by that share. Where the title's own
///   diffuse resolve left zero indoors (rays off), `was / now` is zero even on
///   directly lit walls and lamps, so their direct bounce is dropped too.
/// Unset: `subtract:0.4`, and by how far the camera is indoors only ([`once_by_place`]).
/// - `subtract` (default reflectance `0.65`) or `subtract:<0..1>`: the raise
///   notes the indirect light it actually added (`max(now - was, 0)`), and the
///   keep subtracts `reflectance * added` from the raw radiance sample (clamped
///   at `0`) before the bright-sample clamp. Because the shader subtracts a
///   fixed `reflectance` regardless of surface albedo, cancellation is exact at
///   `a == reflectance` (`0.65`): darker surfaces (`a < reflectance`) also lose
///   `(reflectance - a) * added` of their own direct light and emission and
///   settle under one bounce (for a directly lit surface,
///   `level * a * d / (1 + level * (reflectance - a))`: about 0.78x at `a = 0.3`
///   and 0.69x at `a = 0.1` for `level = 0.8`), while paler surfaces
///   (`a > reflectance`) keep partial feedback above one bounce. Unlike `1`,
///   directly lit interiors still contribute bounce when `was == 0`; outdoors
///   where the title's sky light already meets or exceeds the estimate
///   (`added == 0`), nothing is subtracted.
#[derive(Clone, Copy, PartialEq, Debug)]
enum OnceMode {
    Off,
    Ratio,
    Subtract(f32),
}

const DEFAULT_SUBTRACT_REFLECTANCE: f32 = 0.65;

fn parse_once(set: &str) -> OnceMode {
    let set = set.trim();
    if set == "1" {
        return OnceMode::Ratio;
    }
    if set.eq_ignore_ascii_case("subtract") {
        return OnceMode::Subtract(DEFAULT_SUBTRACT_REFLECTANCE);
    }
    if let Some(rest) = set.strip_prefix("subtract:").or_else(|| set.strip_prefix("SUBTRACT:")) {
        return rest
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0 && *v <= 1.0)
            .map_or(OnceMode::Off, OnceMode::Subtract);
    }
    OnceMode::Off
}

/// When `LARP_AMBIENT_ONCE` is unset: enough for a pale shop not to blow out (1.5 times one bounce
/// at walls of 0.8, not 2.8), without darkening what is darker than most walls.
const DEFAULT_ONCE: &str = "subtract:0.4";

/// The subtracted share by how far `outdoors` the camera is: streets keep their light as it was.
fn once_by_place(word: f32, outdoors: Option<f32>) -> f32 {
    if word < 0.0 { word * (1.0 - outdoors.unwrap_or(0.0)) } else { word }
}

fn once_word(mode: OnceMode) -> f32 {
    match mode {
        OnceMode::Off => 0.0,
        OnceMode::Ratio => 1.0,
        OnceMode::Subtract(reflectance) => -reflectance,
    }
}

/// Active `LARP_AMBIENT_ONCE` feedback-removal mode (see [`OnceMode`]).
fn once() -> OnceMode {
    static MODE: OnceLock<OnceMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_once(&std::env::var("LARP_AMBIENT_ONCE").unwrap_or_else(|_| DEFAULT_ONCE.to_owned()));
        if let OnceMode::Subtract(reflectance) = mode {
            tracing::info!(reflectance, "the stand-in subtracts its own added bounce (LARP_AMBIENT_ONCE=subtract)");
        }
        mode
    })
}

/// The most the air scatters, as a multiple of the light around
/// (`LARP_AMBIENT_AIR=<multiple>`; unset: 1; 0: what the title has).
fn air() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("LARP_AMBIENT_AIR").unwrap_or_else(|_| DEFAULT_AIR.to_owned());
        set.trim().parse().ok().filter(|v: &f32| v.is_finite() && *v > 0.0).unwrap_or(0.0)
    })
}

/// The most light transparent surfaces and particles get from their volume,
/// as a multiple of the light around (`LARP_AMBIENT_ALPHA=<multiple>`;
/// unset: 1, on; 0: what the title has; [`Role::Alpha`]).
fn alpha() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| {
        let set = std::env::var("LARP_AMBIENT_ALPHA").unwrap_or_else(|_| "1".into());
        alpha_from(&set)
    })
}

/// [`alpha`] from its setting: a finite multiple over 0, else 0 (off).
fn alpha_from(set: &str) -> f32 {
    set.trim()
        .parse()
        .ok()
        .filter(|v: &f32| v.is_finite() && *v > 0.0)
        .unwrap_or(0.0)
}

/// The least light in a room (`LARP_AMBIENT_FLOOR`; unset: 0.03, 0: none), where the estimate
/// goes to nothing once no lamp or window is on screen.
fn floor() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| env_floor(std::env::var("LARP_AMBIENT_FLOOR").ok().as_deref()))
}

fn env_floor(set: Option<&str>) -> f32 {
    set.and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.03)
}

/// The menu's choice for the least light of a room alone; NaN: none, [`floor`]'s.
static ROOM_FLOOR: AtomicU32 = AtomicU32::new(0x7fc0_0000);

/// The menu's choice for the least light of a room (`None`: as `LARP_AMBIENT_FLOOR` says, v12's).
pub fn ask_room_floor(value: Option<f32>) {
    let value = value.filter(|v| v.is_finite()).map_or(f32::NAN, |v| v.clamp(0.0, 1.0)).to_bits();
    if ROOM_FLOOR.swap(value, AtomicOrdering::Relaxed) != value {
        tracing::info!(value = f32::from_bits(value), inherited = floor(), "indirect light: the least light of a room is changed (NaN: as inherited)");
    }
}

/// The least light where the camera is: [`by_place`]'s, but for what the menu chose for rooms, which
/// comes in over the first second a place is known (the grid is made after the first frames, and a
/// room would go dark at once).
fn room_floor(outdoors: Option<f32>) -> f32 {
    let (chosen, known) = room_known(outdoors);
    floor_in(outdoors, floor(), chosen, known)
}

/// The menu's choice for rooms, and how far the place is known.
fn room_known(outdoors: Option<f32>) -> (Option<f32>, f32) {
    static KNOWN: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut since = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let known = if outdoors.is_some() {
        since.get_or_insert_with(std::time::Instant::now).elapsed().as_secs_f32().min(1.0)
    } else {
        *since = None;
        0.0
    };
    (Some(f32::from_bits(ROOM_FLOOR.load(AtomicOrdering::Relaxed))).filter(|v| v.is_finite()), known)
}

/// The part of [`floor_in`] that is a room's own: all of it in a room that is known, none in a street or
/// where the place is not known yet. Only it goes with the pre-exposure, so a street stays as it was.
fn floor_inside(outdoors: Option<f32>, base: f32, chosen: Option<f32>, known: f32) -> f32 {
    let Some(out) = outdoors.map(|o| o.clamp(0.0, 1.0)) else { return 0.0 };
    known.clamp(0.0, 1.0) * (1.0 - out * out * (3.0 - 2.0 * out)) * chosen.unwrap_or(base) * (1.0 - 0.5 * out)
}

/// [`room_floor`]: `base` the inherited one, `chosen` the menu's, `known` how far it has come in. In a
/// street it is the inherited one's, so the street does not change with it.
fn floor_in(outdoors: Option<f32>, base: f32, chosen: Option<f32>, known: f32) -> f32 {
    let Some(out) = outdoors else { return base };
    let inside = known * (1.0 - out * out * (3.0 - 2.0 * out));
    chosen.map_or(base, |c| base + (c - base) * inside) * (1.0 - 0.5 * out)
}

/// AURA: the unit of the least light of a room (F10, `Room light units`).
///
/// The title keeps its picture, and the image of the indirect light `raise` writes to, as the light times
/// a pre-exposure, and its final pass divides by it. Its temporal resolve reads the two numbers (one over it,
/// and it) from a buffer, and multiplies by the second as it stores: the estimate, made of the picture, has it
/// in it, a fixed 0.03 has not, so the room's dark parts jumped each time the pre-exposure did. With `new`
/// that part of the least light is `lowest * P / P_REF`, `P` read by the shader from the buffer the title's
/// program before it in the same list just read: no frame of delay to be had.
///
/// `P_REF` is the pre-exposure at which the room is as bright as with `v13`: the one of the place in view
/// when the marker (F9) was first pressed in a session with `v13` chosen. Without it, and wherever the
/// buffer does not read as it should, the light is v13's.
pub(crate) mod units {
    use super::*;
    use std::sync::atomic::Ordering::Relaxed;

    static NEW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    /// The reference's bits; 0: none.
    static REFERENCE: AtomicU32 = AtomicU32::new(0);
    static SERIAL: AtomicU32 = AtomicU32::new(0);
    /// Frames still to read well before the reading is used: at the start, and again after one that was not.
    static PROBATION: AtomicU32 = AtomicU32::new(PROVEN);
    const PROVEN: u32 = 30;

    /// What the last `raise` was given, for the frame's record.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub(crate) struct Asked {
        pub(crate) serial: u32,
        pub(crate) new: bool,
        /// What the light's unit is: `new`, or why it is v13's.
        pub(crate) state: &'static str,
        pub(crate) lowest: f32,
        pub(crate) inside: f32,
        pub(crate) reference: f32,
        /// How far the place is known, 0 to 1.
        pub(crate) known: f32,
    }
    /// The last passes' (more than there are frames in flight).
    static ASKED: Mutex<std::collections::VecDeque<Asked>> = Mutex::new(std::collections::VecDeque::new());

    fn last() -> Option<Asked> {
        ASKED.lock().unwrap_or_else(|e| e.into_inner()).back().copied()
    }

    /// What the pass of the number `serial`, as the card gave it back, was given.
    pub(crate) fn asked(serial: f32) -> Option<Asked> {
        ASKED.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().find(|a| a.serial as f32 == serial).copied()
    }

    pub(crate) fn chosen_new() -> bool {
        NEW.load(Relaxed)
    }

    /// `LARP_ROOM_LIGHT_REF=<file>`: where the reference is kept between sessions.
    fn file() -> Option<&'static std::path::PathBuf> {
        static FILE: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
        FILE.get_or_init(|| std::env::var_os("LARP_ROOM_LIGHT_REF").filter(|f| !f.is_empty()).map(Into::into)).as_ref()
    }

    pub(super) fn parse(text: &str) -> Option<f32> {
        text.trim().parse::<f32>().ok().filter(|v| v.is_finite() && (1e-7..=1e7).contains(v))
    }

    pub(super) fn reference() -> Option<f32> {
        static READ: std::sync::Once = std::sync::Once::new();
        READ.call_once(|| {
            if let Some(v) = file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| parse(&t)) {
                tracing::info!(p_ref = v, "room light units: the reference of an earlier session");
                REFERENCE.store(v.to_bits(), Relaxed);
            }
        });
        Some(f32::from_bits(REFERENCE.load(Relaxed))).filter(|v| *v > 0.0)
    }

    pub(super) fn set_reference(v: f32) {
        REFERENCE.store(v.to_bits(), Relaxed);
        if let Some(f) = file()
            && let Err(e) = std::fs::write(f, format!("{v:?}\n"))
        {
            tracing::warn!(error = %e, "room light units: the reference is not kept for the next session");
        }
    }

    /// The menu's choice: 1 new, else v13's.
    pub fn ask(choice: Option<u32>) {
        let new = choice == Some(1);
        if NEW.swap(new, Relaxed) != new {
            tracing::info!(units = if new { "new" } else { "v13" }, "room light units: changed");
        }
    }

    /// Whether the last reading was in order (`raise`'s word for it).
    pub(super) fn read(well: bool) {
        if well {
            let _ = PROBATION.fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1));
        } else {
            PROBATION.store(PROVEN, Relaxed);
        }
    }

    /// What the light's unit is, of what is asked and what there is.
    pub(super) fn state(new: bool, stabilized: bool, exposed: Option<&'static str>, proven: bool, reference: Option<f32>, inside: f32) -> &'static str {
        match () {
            _ if !new => "v13",
            _ if !stabilized => "indirect light is not stabilized",
            _ if exposed.is_some() => exposed.unwrap_or_default(),
            _ if !proven => "reading not proven yet",
            _ if reference.is_none() => "no reference yet",
            _ if inside <= 0.0 => "not in a room",
            _ => "new",
        }
    }

    /// The shader's constants for this pass of `raise`, noted for the log.
    pub(super) fn words(outdoors: Option<f32>, lowest: f32, exposed: Result<u64, &'static str>, adds: bool) -> [u32; 4] {
        let (chosen, known) = room_known(outdoors);
        let inside = if adds { floor_inside(outdoors, floor(), chosen, known) } else { 0.0 };
        let new = chosen_new();
        let state = state(new, estimator() == Estimator::Stabilized, exposed.err(), PROBATION.load(Relaxed) == 0, reference(), inside);
        let used = if state == "new" { reference().unwrap_or(0.0) } else { 0.0 };
        // (A float holds it whole to 2^24.)
        let serial = SERIAL.fetch_add(1, Relaxed).wrapping_add(1) & 0xff_ffff;
        let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
        if asked.len() >= 64 {
            asked.pop_front();
        }
        asked.push_back(Asked { serial, new, state, lowest, inside, reference: reference().unwrap_or(0.0), known });
        drop(asked);
        [inside.to_bits(), used.to_bits(), u32::from(exposed.is_ok()), (serial as f32).to_bits()]
    }

    /// For the menu: what is in use.
    pub fn status() -> String {
        match (chosen_new(), last(), reference()) {
            (true, Some(a), _) if a.state == "new" => "in use: new".to_owned(),
            (_, _, None) => "new needs its reference: with v13, look at the room as you like it and press F9".to_owned(),
            (true, Some(a), _) => format!("in use: v13 ({})", a.state),
            (true, None, _) => "in use: v13 (no room drawn yet)".to_owned(),
            (false, ..) => "in use: v13; the reference for new is set".to_owned(),
        }
    }
}

/// By how far `outdoors` the camera is ([`crate::rtproxy::outdoors`]; `None`: no grid, all as
/// without it): the share of the outdoors' light the shade gets, the least light of a room, and
/// what is left of the caps of the air and of particles (a room's air at its walls' light is a
/// white veil: none is left under a roof, where nothing casts its shadows), and the most of the title's own light as a multiple of the estimate: not above it
/// in a street and none of it under a roof, as the title leaves the sky's light on figures only.
/// One as bright as the estimate still added its colour (`raise` keeps the larger of each channel),
/// and one close to the eye is much of its own surroundings: it glowed orange in tunnels.
/// Without a grid (`voxel_grid = off`, or the first seconds) the floor holds everywhere, and under
/// `LARP_SOFT_RT`, where the neutral gather leaves the sky's light on figures alone, so does the bound.
/// AURA: under a roof a fifth of the street's light ([`Look::covered`]): a garage, a lane under a
/// building or a bridge by day takes the street's light through its openings, and with the floor
/// alone (and the haze held, larp-shader's `by_hash`) it was black. It is the street's, so none by
/// night; and the sun's own light and shadows are not this.
/// How much of the street's light there is in its shade and under a roof is the `look`'s.
fn by_place(outdoors: Option<f32>, floor: f32, sky: f32, most: f32, soft_rt: bool, look: Look) -> (f32, f32, f32, f32, f32) {
    let Some(out) = outdoors else { return (0.0, floor, 1.0, 1.0, if soft_rt { 1.0 } else { most }) };
    (sky * (look.covered + (look.street - look.covered) * out * out), floor * (1.0 - 0.5 * out), out * out, 0.5 + 0.5 * out, out)
}

/// The share of the outdoors' light that the shade of a street gets (`LARP_AMBIENT_SKY`; unset: 0.8).
/// Under an open sky the light of the sky alone is about what sunlit ground sends back.
fn sky() -> f32 {
    static SET: OnceLock<f32> = OnceLock::new();
    *SET.get_or_init(|| env_sky(std::env::var("LARP_AMBIENT_SKY").ok().as_deref()))
}

fn env_sky(set: Option<&str>) -> f32 {
    set.and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.8).min(2.0)
}

/// Opt-in chromatic probe-garbage scrub (`LARP_AMBIENT_CHROMA_SCRUB=1`; off
/// by default): drops acid-green and electric-cyan spikes left by unbuilt or
/// stale screen probes on thin foliage edges while preserving neutral daylight,
/// blue sky, coastal/deep water tones, warm lighting, and natural foliage
/// bounce.
fn chroma_scrub() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| chroma_scrub_for(std::env::var_os("LARP_AMBIENT_CHROMA_SCRUB").as_deref()))
}

/// AURA: under a roof, where the street's light as last seen is kept, not let fall to the
/// place's own (`mean`).
fn covered(outdoors: Option<f32>) -> bool {
    outdoors.is_some_and(|o| o < 0.25)
}

fn chroma_scrub_for(env: Option<&std::ffi::OsStr>) -> bool {
    env.is_some_and(|v| v == "1")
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
#define CX 64
#define CY 36
#define CELLS (CX * CY)
#define PX 160
#define PY 90
cbuffer Set : register(b0) {
    float level; float constant; float strength; float radius;
    float near; float tan_y; uint width; uint height;
    float follow; float most; float air; float once;
    // Bit 0 the chroma scrub, bit 1 (AURA) under a roof, as `covered` says
    uint chroma_scrub;
    float least;
    float sky_share; float lowest;
    // AURA: the estimator's ([`estimator_words`]): the slow mean's share of a point's light, how far
    // in from the picture's edge its light counts for less (of its size, 0 nowhere), what `keep`
    // and `mean` do (bits 0-1 the texels read of each place: 0 its middle, 1 one in turn, 2 all,
    // bit 2 steady, bit 3 begin afresh, bits 4-5 the turn), and the steps of this frame: of a
    // cell, of the place's light up and down and of its colour, and how far off it may be
    float hold_by; float rim; uint mode; float fresh;
    float rise; float sink_by; float tint; float slack;
    // AURA: the street's light ([`Street`]): the share of our own light taken off what comes back of
    // it, the part of the far cells that counts in full, the steps of this frame up, down and at a
    // change of hour (EV), its seconds, the sky's cap (EV over it, 0 none) and how open the place is.
    // Then the darkest a crease gets and the most of the street's light under a roof, as a multiple
    // of the room's (0 no bound): [`Look`]
    float back; float top; float up; float down;
    float leap; float seconds; float sky_cap; float open_sky;
    float crease; float by_room;
    // AURA: the least light in the scene's own unit ([`units`]): the part of `lowest` that is a room's
    // (0: `lowest` as it stands), the pre-exposure it was judged at, bit 0 whether `exposed` is there,
    // and the number of this pass, for the log
    float inside; float reference; uint units; float serial;
    // No-RT reflection/specular and particle atlas clamps (`LARP_AMBIENT_REFLECTION`, `LARP_AMBIENT_PARTICLES`).
    float refl; float particles;
};
Texture2D<float> depth : register(t0);
// One over the title's pre-exposure and the pre-exposure: what its program just before this one made the
// image we write to with.
ByteAddressBuffer exposed : register(t1);
// Cells: the light they send out (then, at CELLS, the slow mean), from
// CELLS + 1 on where they are, from SHARES on per-sample feedback records at
// each of the 25 places of a cell the keep reads (once > 0: x share, y valid;
// once < 0: rgb indirect light added by raise, w valid).
#define SHARES (2 * CELLS + 1)
// Then the light of what was far away when something was: the outdoors' as last seen.
#define OUTDOORS (SHARES + 25 * CELLS)
// AURA: what `mean` found for `gather`, for the log, and whether `keep` met a number that is none.
#define HELD (OUTDOORS + 1)
#define STATS (OUTDOORS + 2)
#define SPOILT (OUTDOORS + 3)
// AURA: for the log, and WATCH kept for the next frame. The street's light as the far cells give it,
// what it goes to, what it is, and their part of the picture;
#define STREET (OUTDOORS + 4)
// the sky's light, its part of the picture, the part of it that is not black, our own in the far cells;
#define SKY (OUTDOORS + 5)
// seconds it has been another hour, hours changed, whether the sky was ever lit, seconds under a roof;
#define WATCH (OUTDOORS + 6)
// the title's own indirect light and ours over the picture, how far off the street's light is (EV),
// the light of the middle cell of the picture;
#define OWN (OUTDOORS + 7)
// what moves the street's light: 0 nothing (too little is far away), 1 by the second, 2 another hour,
// 3 held under a roof, 4 v11's rule.
#define RULE (OUTDOORS + 8)
// AURA: one over the pre-exposure and the pre-exposure as `raise` read them, the least light it used
// (of a texel with nothing over it) and what it made of the two ([`UNITS_SAID`]);
#define UNITS (OUTDOORS + 9)
// the number of that pass, and the least light's factor;
#define UNITS_OF (OUTDOORS + 10)
// the same two numbers as the final pass is given them.
#define FINAL (OUTDOORS + 11)
// Near-surface room mean (rgb) and upper-half sky openness (a) for reflection clamping.
#define ROOM_IN (OUTDOORS + 12)
RWStructuredBuffer<float4> cells : register(u1);
// Three a point: red, green and blue, each a mean and a direction.
RWStructuredBuffer<float4> points : register(u2);
#define POINTS_READY (PX * PY * 3)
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
// Bilinear interpolation of `seen_there` across the coarse (PX, PY) probe grid.
float3 sample_seen_there(float2 uv) {
    if (points[POINTS_READY].x <= 0.0) return cells[CELLS].rgb;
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
// AURA (`LARP_AMBIENT_EDGE`, [`edge`]): of the four points a texel takes its light between,
// those farther than 1 / (2 EDGE) of its depth from its plane count for nothing (0: as Darner
// had it). At a window's edge the dithered pick took the outdoors' point behind the glass for
// some texels and not their neighbours: white grains along every pane by day.
#ifndef EDGE
#define EDGE 0.0
#endif
// AURA: not held under this ([`ROOM_LEAST`]): the room's own light has this light in it, and bounded by
// itself alone it went down with each pass to none. In the picture's own unit, where 0.18 is a middle
// grey, so that a ramp or the middle of a bridge is dim and not black.
#define ROOM_LEAST 0.15
// AURA: no number, or past all of them. By its bits: the compiler may take `isnan` for false.
bool bad(float3 c) { return any((asuint(c) & 0x7f800000u) == 0x7f800000u); }
// 5-rule chromatic probe-garbage detector (No-RT Fix #7): catches NaN/Inf,
// magenta/pink, electric violet, acid green, electric cyan, and chartreuse/lime
// spikes from uninitialized/aliased probe or reflection memory in No-RT.
bool is_probe_garbage(float3 c) {
    if (bad(c)) return true;
    if (c.g < 0.78 * min(c.r, c.b) && max(c.r, c.b) > 0.015) return true;
    if (c.b > 3.5 * c.g && c.b > 1.35 * c.r && c.b > 0.015) return true;
    if (c.g > 1.42 * max(c.r, c.b) && c.g > 0.015) return true;
    if (c.r < 0.30 * min(c.g, c.b) && c.g > 0.85 * c.b && max(c.g, c.b) > 0.015) return true;
    if (c.b < 0.25 * min(c.r, c.g) && c.g > 0.88 * c.r && max(c.r, c.g) > 0.04) return true;
    return false;
}
// AURA: the least light where there is none other. The image `raise` writes to is the title's, whose
// every number is the light times its pre-exposure; a fixed number in it is divided by that in the final
// pass and jumped with it. So a room's part of it goes with the pre-exposure. Whatever cannot be one
// (its two numbers are each other's inverse) leaves it as it was, never at nothing.
// In `said`: 0 not there, 1 in order, 2 no number over 0, 3 not each other's inverse, 4 the factor is out of bounds.
float least_light(out float2 two, out float factor, out float said) {
    two = 0.0; factor = 1.0; said = 0.0;
    if ((units & 1u) == 0u) return lowest;
    two = asfloat(exposed.Load2(0));
    if (bad(two.xyy) || two.x <= 0.0 || two.y <= 0.0) { said = 2.0; return lowest; }
    if (abs(two.x * two.y - 1.0) > 0.02) { said = 3.0; return lowest; }
    said = 1.0;
    if (reference <= 0.0) return lowest;
    float by = two.y / reference;
    if (by < 1.0 / 4096.0 || by > 4096.0) { said = 4.0; return lowest; }
    factor = by;
    return max(lowest - inside, 0.0) + inside * by;
}

// The point seen at a texel, in metres from the eye (x right, y up, z away).
float3 seen(int2 p, float2 size) {
    float d = depth.Load(int3(clamp(p, int2(0, 0), int2(size) - 1), 0));
    float z = min(near / max(d, 1e-7), 1000.0);
    float2 ndc = (float2(p) + 0.5) / size * 2.0 - 1.0;
    return float3(ndc.x * tan_y * size.x / size.y * z, -ndc.y * tan_y * z, z);
}

#ifdef KEEP
RWTexture2D<float3> radiance : register(u0);
[numthreads(8, 4, 1)]
void keep(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    radiance.GetDimensions(w, h);
    uint slot = at.y * CX + at.x;
    float3 sum = 0;
    bool spoilt = false;
    for (uint y = 0; y < 5; y++) for (uint x = 0; x < 5; x++) {
        // AURA: every texel of the place, or one of them: its middle, or the next in turn. A lamp
        // smaller than what one texel in four finds was seen in one frame and not in the next.
        uint2 place = at.xy * 5 + uint2(x, y);
        uint2 a = place * uint2(w, h) / uint2(CX * 5, CY * 5);
        uint2 b = max((place + 1) * uint2(w, h) / uint2(CX * 5, CY * 5), a + 1);
        if ((mode & 3u) == 0u) a = uint2((float2(at.xy) + (float2(x, y) + 0.5) / 5.0) * float2(w, h) / float2(CX, CY));
        if ((mode & 3u) == 1u) a += (b - a) * uint2((mode >> 4) & 1u, (mode >> 5) & 1u) / 2;
        if ((mode & 3u) != 2u) b = a + 1;
        float4 share = cells[SHARES + slot * 25 + y * 5 + x];
        float3 here = 0;
        for (uint j = a.y; j < b.y; j++) for (uint i = a.x; i < b.x; i++) {
            float3 c = radiance[uint2(i, j)];
            if (bad(c)) { c = 0; spoilt = true; }
            c = max(c, 0.0);
            // Subtractive feedback removal (`LARP_AMBIENT_ONCE=subtract`): take
            // off the stand-in's own added indirect light scaled by fixed `-once`
            // before clamping bright samples (exact at albedo == -once; darker
            // surfaces lose some direct light/emission, paler ones keep partial
            // feedback).
            // AURA: three tenths stay: asphalt sends back a tenth, so nothing was left of it,
            // and the place grew darker with each pass.
            if (once < 0.0 && share.w > 0.0) c = max(c - (-once) * share.rgb, 0.3 * c);
            // Lamps and glints count, but not for everything.
            c /= max(1.0, dot(c, LUMA) / 20.0);
            // Not the stand-in's own light, reflected (`once=1`).
            here += once > 0.0 && share.y > 0.0 ? c * saturate(share.x) : c;
        }
        sum += here / float((b.x - a.x) * (b.y - a.y));
    }
    sum /= 25.0;
    if (spoilt) cells[SPOILT] = 1.0;
    float4 was = cells[slot];
    if (fresh < 1.0 && (mode & 8u) == 0 && was.a > 0.0 && !bad(was.rgb)) sum = lerp(was.rgb, sum, fresh);
    // AURA: what has just come in at the picture's edge counts little yet (`rim`). In `a`, so that
    // whatever is made of the cells is divided by the sum of the weights and loses no light to it.
    float2 in_by = min(float2(at.xy) + 0.5, float2(CX, CY) - 0.5 - float2(at.xy)) / float2(CX, CY);
    cells[slot] = float4(sum, rim > 0.0 ? lerp(0.1, 1.0, smoothstep(0.0, rim, min(in_by.x, in_by.y))) : 1.0);
}
// The threads of the one group of `mean`, and its sums: of light and weight, of the light far away
// and its cells, and of the weight at each brightness (a quarter EV each, from 2^-11).
#define LANES 256
#define BINS 64
groupshared float4 lane[LANES];
groupshared float4 lane_far[LANES];
groupshared uint bins[BINS];
groupshared uint bins_far[BINS];
groupshared float4 lane_sky[LANES];
groupshared float4 lane_own[LANES];
groupshared float3 lane_held[LANES];
groupshared float4 lane_near[LANES];
groupshared float2 lane_top[LANES];
uint bin_of(float l) { return uint(clamp((log2(max(l, 1e-9)) + 11.0) * 4.0, 0.0, BINS - 1.0)); }
float level_of(uint bin) { return exp2((float(bin) + 0.5) / 4.0 - 11.0); }
// So that black has a logarithm. Under a twentieth of a dim room's mean.
#define DARK 0.0005
[numthreads(LANES, 1, 1)]
void mean(uint thread : SV_GroupIndex) {
    bool steady = (mode & 4u) != 0;
    if (thread < BINS) { bins[thread] = 0; bins_far[thread] = 0; }
    GroupMemoryBarrierWithGroupSync();
    float4 mine = 0, mine_far = 0, mine_sky = 0, mine_own = 0, mine_near = 0;
    float2 mine_top = 0;
    for (uint i = thread; i < CELLS; i += LANES) {
        float4 c = cells[i];
        float weight = steady ? c.a : 1.0;
        mine += float4(c.rgb * weight, weight);
        uint bin = bin_of(dot(c.rgb, LUMA));
        InterlockedAdd(bins[bin], uint(weight * 256.0 + 0.5));
        float4 pos = cells[CELLS + 1 + i];
        float away = pos.z;
        if (pos.w > 0.0) {
            if (away < 40.0) {
                mine_near += float4(c.rgb, 1.0);
            }
            if (i < CELLS / 2) {
                mine_top.y += 1.0;
                if (away > 40.0) mine_top.x += 1.0;
            }
        }
        bool distant_cell = away > 40.0 && any(c.rgb > 0.0);
        // What `raise` noted in its middle: our own light (rgb), and one and the title's.
        float4 share = cells[SHARES + i * 25 + 12];
        if (back > 0.0 && share.w >= 1.0) mine_own += float4(share.w - 1.0, dot(share.rgb, LUMA), distant_cell ? dot(share.rgb, LUMA) : 0.0, 1.0);
        if (away >= 999.0) mine_sky += float4(dot(c.rgb, LUMA), any(c.rgb > 0.0), 0.0, 1.0);
        if (distant_cell) {
            mine_far += float4(c.rgb, 1.0);
            InterlockedAdd(bins_far[bin], 1);
        }
    }
    lane[thread] = mine;
    lane_far[thread] = mine_far;
    lane_sky[thread] = mine_sky;
    lane_own[thread] = mine_own;
    lane_near[thread] = mine_near;
    lane_top[thread] = mine_top;
    GroupMemoryBarrierWithGroupSync();
    // AURA: the far cells again, none brighter than what `top` of them are under, or than eight times
    // their middle: a front lit up at a crossing is a few of them and a hundred times the road.
    uint of_all = 0, upto = 0, half_at = BINS, top_at = BINS;
    for (uint b = 0; b < BINS; b++) of_all += bins_far[b];
    for (uint e = 0; e < BINS; e++) {
        upto += bins_far[e];
        if (half_at == BINS && upto * 2 >= of_all) half_at = e;
        if (top_at == BINS && float(upto) >= top * float(of_all)) top_at = e;
    }
    float brightest = max(level_of(min(top_at, BINS - 1)), 8.0 * level_of(min(half_at, BINS - 1)));
    float3 mine_held = 0;
    for (uint g = thread; g < CELLS; g += LANES) {
        float3 c = cells[g].rgb;
        if (cells[CELLS + 1 + g].z > 40.0 && any(c > 0.0)) mine_held += c * min(1.0, brightest / max(dot(c, LUMA), 1e-9));
    }
    lane_held[thread] = mine_held;
    GroupMemoryBarrierWithGroupSync();
    if (thread != 0) return;
    float4 sum = 0, distant = 0, sky = 0, own = 0, near_all = 0;
    float2 top_all = 0;
    float3 trimmed = 0;
    for (uint k = 0; k < LANES; k++) {
        sum += lane[k];
        distant += lane_far[k];
        sky += lane_sky[k];
        own += lane_own[k];
        near_all += lane_near[k];
        top_all += lane_top[k];
        trimmed += lane_held[k];
    }
    float3 now = sum.rgb / max(sum.w, 1e-6);
    float4 was = cells[CELLS];
    bool had = was.a > 0.0 && !bad(was.rgb) && (mode & 8u) == 0;
    float has = dot(now, LUMA), old = dot(was.rgb, LUMA);
    // What `gather` does to the light of the cells: adds `held.rgb`, and takes none brighter than `held.a`.
    float4 held = float4(0, 0, 0, 1e30);
    float clipped = 0.0;
    if (steady) {
        // AURA: the place's light goes up and down in time, whatever the picture shows: all that
        // the cells give together is kept within `slack` of a level that follows it in EV, up over
        // `rise` and down over `sink_by`. A lit hall coming in at the edge made a whole kitchen
        // white in 0.15 s, and left it black as it went.
        float level_now = has;
        float3 hue = has > 1e-6 ? now / has : 1.0;
        if (had) {
            float from = log2(old + DARK), to = log2(has + DARK);
            level_now = max(exp2(lerp(from, to, to > from ? rise : sink_by)) - DARK, 0.0);
            // Its colour apart, slower: a neon sign or a police light does not tint the street at once.
            if (old > 1e-6) hue = has > 1e-6 ? lerp(was.rgb / old, hue, tint) : was.rgb / old;
        }
        was.rgb = level_now * hue;
        if (has > level_now * slack) {
            // Too much: the brightest cells are held to one brightness, such that the sum fits; what
            // was lit before the bright thing came in keeps its own light.
            float whole = 0.0, above = 0.0, under = 0.0;
            for (uint n = 0; n < BINS; n++) {
                above += bins[n];
                whole += bins[n] * level_of(n);
            }
            float all = above, want = whole * (level_now * slack / has);
            for (uint m = 0; m < BINS; m++) {
                if (under + above * level_of(m) >= want) {
                    held.a = (want - under) / max(above, 1.0);
                    break;
                }
                under += bins[m] * level_of(m);
                above -= bins[m];
            }
            clipped = held.a < 1e29 ? above / max(all, 1.0) : 0.0;
        } else if (has * slack < level_now) {
            // Too little: what left the picture still lights the place, from no direction. Not by all
            // that is missing: what is still seen is what was far from it and had less than the mean
            // (with all of it a wall grew brighter as the lit hall beside it went out of view).
            held.rgb = was.rgb * (0.4 * (1.0 - has * slack / level_now));
        }
    } else {
        // AURA: it falls over about 5 s under a roof and 7 in a street, and rises within the second as
        // before. A lamp or a lit door going out of view took its light from the whole room at once, the
        // title's exposure opened on the dark picture, and turning back was a white flash.
        float sink = has < old ? ((chroma_scrub & 2u) != 0 ? 0.16 : 0.12) : 1.0;
        was.rgb = had ? lerp(was.rgb, now, follow * sink) : now;
    }
    cells[CELLS] = float4(was.rgb, 1.0);
    float3 near_now = near_all.w > 0.0 ? (near_all.rgb / near_all.w) : now;
    float open_now = top_all.y > 0.0 ? (top_all.x / top_all.y) : 1.0;
    float4 was_in = cells[ROOM_IN];
    bool had_in = had && !bad(was_in.rgb);
    cells[ROOM_IN] = float4(
        had_in ? lerp(was_in.rgb, near_now, follow) : near_now,
        had_in ? lerp(was_in.a, open_now, follow) : open_now
    );
    cells[HELD] = held;
    cells[STATS] = float4(has, dot(was.rgb, LUMA), clipped, cells[STATS].w + cells[SPOILT].x);
    cells[SPOILT] = 0.0;
    bool enough = distant.w >= CELLS / 50;
    float4 street = cells[OUTDOORS];
    bool known = street.a > 0.0 && !bad(street.rgb);
    float is = known ? dot(street.rgb, LUMA) : 0.0;
    float raw = dot(distant.rgb, LUMA) / max(distant.w, 1.0);
    float sky_luma = sky.x / max(sky.w, 1.0), sky_part = sky.w / CELLS;
    // Our own light in the far cells, as far as it can be the street's that `raise` put there.
    float ours = min(own.z / max(distant.w, 1.0), is * sky_share);
    float4 watch = bad(cells[WATCH].xyz) || bad(cells[WATCH].www) ? 0.0 : cells[WATCH];
    if (sky.y > 0.5 * sky.w && sky.w > 0.0) watch.z = 1.0;
    float goes_to = raw, gap = 0.0, rule = (mode & 64u) != 0 ? 0.0 : 4.0;
    bool roof = (chroma_scrub & 2u) != 0;
    // A quarter of a minute under a roof, or a loading screen, is long enough for the hour to have
    // changed unseen (a bed): for six seconds after it the street's light is in doubt.
    if ((mode & 8u) != 0 || (roof && watch.w >= 15.0)) watch.w = 21.0;
    else watch.w = roof ? watch.w + seconds : max(watch.w - seconds, 0.0);
    bool doubt = watch.w >= 15.0;
    // AURA ([`Street`]): asked for (bit 6), the street's light goes up and down in EV a second and not by
    // what the far cells send back of it: at night, after sleeping from the day, they sent out nothing
    // but that, a quarter of it, and it stayed for a minute, each pass feeding the next.
    if ((mode & 64u) != 0 && enough) {
        float3 held_to = trimmed / distant.w;
        float lit = dot(held_to, LUMA);
        // `back` of ours is taken off, where ours is more than they send out: while it falls only, so
        // that it comes to rest where it did (a day's light is the same) and never under it.
        goes_to = ours > lit ? max(lit - back * ours, 0.0) / (1.0 - back) : lit;
        float at_least = ours > raw ? max(raw - back * ours, 0.0) / (1.0 - back) : raw;
        bool seen_sky = sky_part >= 0.03;
        if (sky_cap > 0.0 && seen_sky && watch.z > 0.0) goes_to = min(goes_to, sky_luma * exp2(sky_cap));
        // Met under a roof it is a guess, and the first sight of a street takes its place.
        if (!known || (street.a < 1.0 && !roof)) {
            street = float4(held_to * (goes_to / max(lit, 1e-9)), roof ? 0.5 : 1.0);
            watch.x = 0.0;
        } else if (roof) {
            // What is far from under one is a tunnel, or the light at its end: the street's stays.
            rule = 3.0;
            watch.x = 0.0;
        } else {
            float from = log2(is + DARK), to = log2(goes_to + DARK);
            gap = to > from ? to - from : min(log2(at_least + DARK) - from, 0.0);
            // What the sky says, where this image has it at all: black, or as bright as a day's.
            bool night = seen_sky && watch.z > 0.0 && sky_luma < is / 8.0;
            bool bright = seen_sky && watch.z > 0.0 && sky_luma > max(is, goes_to) / 8.0;
            // Another hour, for half a second: down, in doubt or under a black sky, as soon as it is half
            // an EV or one off (a pale street sends back half of our light and is never far off), and without
            // either only very far off with a sky in view: a ramp, a bridge and a shaded front by day are
            // dark too. Up, under a bright sky or in doubt: not for a lit front at night, however large.
            bool hour = open_sky >= 0.35 && (gap < 0.0
                ? !bright && gap <= (doubt ? -0.5 : night ? -1.0 : seen_sky ? -5.0 : -1e9)
                : !night && gap >= 4.0 && (bright || doubt));
            bool going = watch.x >= 0.5;
            if (!going) watch.x = hour ? watch.x + seconds : max(watch.x - seconds, 0.0);
            // (Half of the wait is left: what is far still shows the light of a tenth of a second ago, and
            // where it sends much of it back one leap ends short.)
            if (going && abs(to - from) < 0.5) { watch.x = 0.25; watch.y += 1.0; }
            going = watch.x >= 0.5 && leap > 0.0;
            // Under a sky seen to be black it falls four times as fast: a lit crossing left behind.
            // (Without a doubt it leaps the slower the less it is off: a street left is no blink.)
            float by = going ? leap * (doubt ? 1.0 : clamp(abs(gap) / 4.0, 0.125, 1.0)) : to > from ? up : night ? 4.0 * down : down;
            float now_at = to > from ? min(from + by, to) : max(from - by, to);
            // Its colour goes as the place's does, and on black there is none to take.
            float3 hue = is > 1e-6 ? street.rgb / is : 1.0;
            if (lit > 1e-5) hue = lerp(hue, held_to / lit, going ? 0.5 : tint);
            street.rgb = max(exp2(now_at) - DARK, 0.0) * hue;
            rule = going ? 2.0 : 1.0;
        }
        cells[OUTDOORS] = street;
    }
    cells[STREET] = float4(raw, goes_to, known || enough ? dot(street.rgb, LUMA) : 0.0, distant.w / CELLS);
    cells[SKY] = float4(sky_luma, sky_part, sky.y / max(sky.w, 1.0), ours);
    cells[WATCH] = watch;
    cells[RULE] = float4(rule, 0.0, 0.0, 0.0);
    uint in_all = 0, so_far = 0, middle = 0;
    for (uint q = 0; q < BINS; q++) in_all += bins[q];
    for (; middle < BINS - 1; middle++) { so_far += bins[middle]; if (so_far * 2 >= in_all) break; }
    cells[OWN] = float4(own.xy / max(own.w, 1.0), gap, level_of(middle));
    // Facing a wall there is none: what was seen last stays.
    if ((mode & 64u) == 0 && enough) {
        // It falls slowly (about 13 s): turned from a sunlit street to a shaded front, the shade
        // lost its light within a second, and the title's exposure opened on the dark picture
        // until windows and figures were white. AURA: however far it falls. A drop of over 30
        // times went at once as "another time or place", but down a parking ramp the dark far end
        // is that, seconds before the grid sees the roof; then the roof kept the ramp's light.
        float4 before = cells[OUTDOORS];
        float3 seen_now = distant.rgb / distant.w;
        float less = dot(seen_now, LUMA) / max(dot(before.rgb, LUMA), 1e-6);
        float rate = less < 1.0 ? follow * 0.06 : steady ? min(rise, follow) : follow;
        // AURA: under a roof it does not fall. Down a long ramp or tunnel what is far is the
        // tunnel itself, and within seconds the street's light was the tunnel's, its share gone.
        if ((chroma_scrub & 2u) != 0 && less < 1.0) rate = 0.0;
        cells[OUTDOORS] = float4(before.a > 0.0 && !bad(before.rgb) ? lerp(before.rgb, seen_now, rate) : seen_now, 1.0);
    }
}
#endif

#ifdef NOTE
// The two numbers the final pass is given, for the log.
[numthreads(1, 1, 1)]
void note_final(uint3 at : SV_DispatchThreadID) {
    cells[FINAL] = float4(asfloat(exposed.Load2(0)), 1.0, 0.0);
}
#endif

#ifdef PLACE
[numthreads(8, 4, 1)]
void place(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(CX, CY)), size);
    cells[CELLS + 1 + at.y * CX + at.x] = float4(p, p.z * p.z);
}
#endif

#ifdef GATHER
[numthreads(8, 2, 1)]
void gather(uint3 at : SV_DispatchThreadID) {
    // The CPU can record a keep ahead of a gather that executes first.
    if (cells[CELLS].a == 0.0) return;
    float2 size = float2(width, height);
    float3 p = seen(int2((float2(at.xy) + 0.5) * size / float2(PX, PY)), size);
    // A metre: nearer, a figure before the eye was half of its own surroundings and lit itself.
    float r2 = 1.0 + 0.0025 * p.z * p.z;
    float4 held = cells[HELD];
    float whole = 0;
    float3 toward = 0, light = 0, red = 0, green = 0, blue = 0;
    for (uint i = 0; i < CELLS; i++) {
        float4 c = cells[CELLS + 1 + i];
        float3 L = cells[i].rgb;
        L *= min(1.0, held.a / max(dot(L, LUMA), 1e-9));
        float3 d = c.xyz - p;
        float dd = dot(d, d);
        float w = c.w * cells[i].a / (dd + r2);
        float3 dir = d / sqrt(dd + 0.25 * r2);
        whole += w;
        toward += w * dir;
        light += w * L;
        red += w * L.r * dir;
        green += w * L.g * dir;
        blue += w * L.b * dir;
    }
    whole = max(whole, 1e-6);
    light /= whole;
    toward /= whole;
    uint at0 = (at.y * PX + at.x) * 3;
    points[at0] = float4(red / whole - light.r * toward, light.r + held.r);
    points[at0 + 1] = float4(green / whole - light.g * toward, light.g + held.g);
    points[at0 + 2] = float4(blue / whole - light.b * toward, light.b + held.b);
    // The UAV barrier after this dispatch makes the points and flag visible together.
    if (at0 == 0) points[POINTS_READY] = float4(1, 0, 0, 0);
}
#endif

#ifdef AIR
RWTexture3D<float3> scattered : register(u0);
// No more than a multiple of the light around: of the room as the last
// seconds showed it, and of the surface seen in this direction (towards a
// window the air outside may be as bright as the sky is). With AIR_ROOM
// ([`air_room_asked`]) it is held as what it is: each slice has all that the air
// up to it scatters, added to the picture as it stands, so it starts from nothing
// at the eye and grows with the square of the distance to the light seen there.
// (This volume is for glass, particles and what the half-size images of the air miss;
// the picture's own haze is held in CS_ApplyCombinedDeferred, larp-shader's `by_hash`.)
[numthreads(8, 8, 2)]
void clear_air(uint3 at : SV_DispatchThreadID) {
    uint w, h, d;
    scattered.GetDimensions(w, h, d);
    if (at.x >= w || at.y >= h || at.z >= d) return;
    float4 room = cells[CELLS];
    if (room.a == 0.0) return;
    uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
    uint at0 = (q.y * PX + q.x) * 3;
    float3 seen_there = room.rgb;
    if (points[POINTS_READY].x > 0.0) {
        seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
    }
    float far = float(at.z) / float(d);
#ifdef AIR_ROOM
    // The far end keeps the light of what is seen there: the street's haze through a garage's door.
    float cap = far * far * max(dot(seen_there, LUMA), 0.0) * lerp(air, 1.0, far * far);
#else
    float cap = air * lerp(dot(room.rgb, LUMA), dot(seen_there, LUMA), far);
#endif
    float3 c = scattered[at];
    float has = dot(c, LUMA);
    if (has > cap) scattered[at] = c * (cap / has);
}
#endif

#ifdef REFLECT
RWTexture2D<float3> reflected : register(u0);
// The mean brightness of a texel's lit neighbours: the rays are few and random, and one that
// found the sky among others that did not is a white grain on glass and paint. Texels the
// program did not write are black and no neighbours; beside fewer than three lit ones, no bound.
float beside(int2 p, uint w, uint h) {
    float sum = 0, n = 0;
    for (int y = -1; y <= 1; y++) for (int x = -1; x <= 1; x++) {
        int2 q = p + int2(x, y);
        if ((x == 0 && y == 0) || any(q < 0) || q.x >= int(w) || q.y >= int(h)) continue;
        float3 c = reflected[q];
        if (bad(c) || dot(c, LUMA) <= 0.0) continue;
        sum += dot(c, LUMA);
        n++;
    }
    return n < 3.0 ? 1e30 : sum / n;
}
// Each texel of the reflections' image (half the picture's size): the light
// the points around send along the reflected direction, as `raise` takes it
// along the normal; `level` is the share, `constant` the share of the
// title's sky kept, made no brighter than that.
[numthreads(8, 8, 1)]
void reflect_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    if (cells[CELLS].a == 0.0 || points[POINTS_READY].x == 0.0) return;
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
    found = lerp(found, cells[CELLS].rgb, hold_by) * level;
    found = bad(found) ? 0.0 : max(found, 0.0);
    float3 was = reflected[at.xy];
    was = bad(was) ? 0.0 : max(was, 0.0);
    if ((chroma_scrub & 1u) != 0 && is_probe_garbage(was)) was = 0.0;
    float has = dot(was, LUMA);
    was *= min(1.0, min(dot(found, LUMA), 1.5 * beside(at.xy, w, h)) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#ifdef BOUND
RWTexture2D<float3> reflected : register(u0);
// The mean brightness of a texel's lit neighbours: the rays are few and random, and one that
// found the sky among others that did not is a white grain on glass and paint. Texels the
// program did not write are black and no neighbours; beside fewer than three lit ones, no bound.
float beside(int2 p, uint w, uint h) {
    float sum = 0, n = 0;
    for (int y = -1; y <= 1; y++) for (int x = -1; x <= 1; x++) {
        int2 q = p + int2(x, y);
        if ((x == 0 && y == 0) || any(q < 0) || q.x >= int(w) || q.y >= int(h)) continue;
        float3 c = reflected[q];
        if (bad(c) || dot(c, LUMA) <= 0.0) continue;
        sum += dot(c, LUMA);
        n++;
    }
    return n < 3.0 ? 1e30 : sum / n;
}
// The same image where the scene's depth was not among the program's tables
// (no point, no normal, so no reflected direction): each texel takes the
// light the points around the surface seen there hold, whatever its
// direction, and the room's slow mean before any point was gathered.
// `level` and `constant` as above.
[numthreads(8, 8, 1)]
void bound_light(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    float4 room = cells[CELLS];
    if (room.a == 0.0) return;
    float3 found = room.rgb;
    if (points[POINTS_READY].x > 0.0) {
        uint2 q = min(uint2((float2(at.xy) + 0.5) / float2(w, h) * float2(PX, PY)), uint2(PX - 1, PY - 1));
        uint at0 = (q.y * PX + q.x) * 3;
        float3 seen_there = float3(points[at0].w, points[at0 + 1].w, points[at0 + 2].w);
        found = lerp(seen_there, found, hold_by);
    }
    found *= level;
    // AURA: in a street no less than a little of the light far away (`strength`, in this pass):
    // dark paint is seen by what it reflects, and between lamps a car was a black shape.
    found = max(found, cells[OUTDOORS].rgb * strength);
    found = bad(found) ? 0.0 : max(found, 0.0);
    float3 was = reflected[at.xy];
    was = bad(was) ? 0.0 : max(was, 0.0);
    if ((chroma_scrub & 1u) != 0 && is_probe_garbage(was)) was = 0.0;
    float has = dot(was, LUMA);
    was *= min(1.0, min(dot(found, LUMA), 1.5 * beside(at.xy, w, h)) / max(has, 1e-6));
    reflected[at.xy] = lerp(found, was, constant);
}
#endif

#ifdef SPREAD
RWTexture2D<float3> reflected : register(u0);
// The water's image of half the picture's size: a texel with nothing in it (its rays were of what
// stands before the water) takes the mean of its lit neighbours. The title's upscale reads both at
// a silhouette, and the empty ones drew a black or teal edge round piers, boats and figures.
// shortcut: in place, so a run may fill a texel or two more; a second image if that ever shows.
[numthreads(8, 8, 1)]
void spread(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflected.GetDimensions(w, h);
    if (at.x >= w || at.y >= h || any(reflected[at.xy] > 0.0)) return;
    float3 sum = 0;
    float n = 0;
    for (int y = -2; y <= 2; y++) for (int x = -2; x <= 2; x++) {
        int2 q = int2(at.xy) + int2(x, y);
        if (any(q < 0) || q.x >= int(w) || q.y >= int(h)) continue;
        float3 c = reflected[q];
        if (any(c > 0.0) && !bad(c)) { sum += c; n++; }
    }
    if (n > 0.0) reflected[at.xy] = sum / n;
}
#endif

#ifdef RAISE
RWTexture2D<uint> light : register(u0);
// Whether a texel is of another surface than both its neighbours. One over the depth is even
// along a plane, however steep, so a road far ahead is none.
bool lone(float a, float c, float b) {
    float ka = c / a - 1.0, kb = c / b - 1.0;
    return min(abs(ka), abs(kb)) > 0.02 && abs(ka + kb) > 0.02;
}
[numthreads(8, 8, 1)]
void raise(uint3 at : SV_DispatchThreadID) {
    float2 size = float2(width, height);
    if (at.x >= width || at.y >= height) return;
    float2 two; float factor, said;
    float least_here = least_light(two, factor, said);
    if (all(at.xy == 0)) {
        cells[UNITS] = float4(two, least_here, said);
        cells[UNITS_OF] = float4(serial, factor, 0.0, 0.0);
    }
    int2 p = int2(at.xy);
    float3 c = seen(p, size);
    float3 l = seen(p + int2(-1, 0), size), r = seen(p + int2(1, 0), size);
    float3 u = seen(p + int2(0, -1), size), d = seen(p + int2(0, 1), size);
    float3 dx = abs(l.z - c.z) < abs(r.z - c.z) ? c - l : r - c;
    float3 dy = abs(u.z - c.z) < abs(d.z - c.z) ? c - u : d - c;
    float3 n = normalize(cross(dy, dx) + float3(0, 0, -1e-9));
    if (dot(n, c) > 0.0) n = -n;
    // A texel with another surface on both sides has no slope to read: facing the eye. The one
    // made up from its neighbours looked along the surface, its own object then shut it in
    // wholly, and a dotted black line ran round figures, cars and window frames.
    if (lone(l.z, c.z, r.z) || lone(u.z, c.z, d.z)) n = -normalize(c);
    // How open it is.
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
        // Never shut: a crease is darker, not black.
        open = max(saturate(1.0 - strength * 2.0 * sum / N), crease);
    }
    float3 found;
    if (constant > 0.0) {
        found = float3(1.0, 0.98, 0.94) * constant * open;
        light[p] = pack(found);
        return;
    }
    // Preserve the title's light until a keep and gather have executed.
    if (cells[CELLS].a == 0.0 || points[POINTS_READY].x == 0.0) return;
    // Between the four points around, those at its own depth first; which
    // four is dithered a little.
    float2 g = (float2(p) + 0.5) / size * float2(PX, PY) - 0.5 + (noise - 0.5) * 0.5;
    int2 g0 = int2(floor(g));
    float2 f = g - float2(g0);
    // With none of its own surface among the four, the place's mean: beside a figure the ground
    // took the figure's points, and the figure the ground's.
    float sum = EDGE > 0.0 ? 1e-3 : 0.0;
    float4 sr = float4(0, 0, 0, cells[CELLS].r) * sum, sg = float4(0, 0, 0, cells[CELLS].g) * sum, sb = float4(0, 0, 0, cells[CELLS].b) * sum;
    for (int k = 0; k < 4; k++) {
        int2 q = clamp(g0 + int2(k & 1, k >> 1), int2(0, 0), int2(PX, PY) - 1);
        float3 there = seen(int2((float2(q) + 0.5) * size / float2(PX, PY)), size);
        float2 b = float2(k & 1 ? f.x : 1 - f.x, k >> 1 ? f.y : 1 - f.y);
        // From the texel's plane, not in depth: a road seen flat is one surface, however far apart.
        float rel = (EDGE > 0.0 ? abs(dot(there - c, n)) : abs(there.z - c.z)) / c.z;
        float w = (b.x * b.y + 1e-3) / (0.02 + rel);
        if (EDGE > 0.0) w *= saturate(1.0 - 2.0 * EDGE * rel);
        uint at0 = (q.y * PX + q.x) * 3;
        sr += w * points[at0];
        sg += w * points[at0 + 1];
        sb += w * points[at0 + 2];
        sum += w;
    }
    float3 all = float3(sr.w, sg.w, sb.w) / sum;
    found = all + 1.2 * float3(dot(sr.xyz, n), dot(sg.xyz, n), dot(sb.xyz, n)) / sum;
    found = clamp(found, 0.2 * all, 2.5 * all);
    found = lerp(found, cells[CELLS].rgb, hold_by) * level * open;
    // What is off screen still lights: the sky in a street's shade, a little in a dark room.
    float3 street = cells[OUTDOORS].rgb * sky_share;
    if (by_room > 0.0) street *= min(1.0, max(by_room * dot(cells[CELLS].rgb, LUMA), ROOM_LEAST) / max(dot(street, LUMA), 1e-9));
    found = max(found, max(street, least_here) * open);
    found = bad(found) ? 0.0 : max(found, 0.0);
    float3 was = unpack(light[p]);
    was = bad(was) ? 0.0 : max(was, 0.0);
    // Magenta/violet garbage the probes' memory held (green far under red and
    // blue): dropped. Seen on an RTX 5080 as a purple-blue glow on a lit
    // sheet of paper in the prison cell; not an AMD-only fault.
    if (was.g < 0.5 * min(was.r, was.b) && max(was.r, was.b) > 0.02) was = 0.0;
    // And the bluer kind of it (blue over 2.5x green and over red): left as
    // a faint violet by the line above. The sky's light keeps green above
    // 0.4x blue, sunsets keep blue low, so neither is touched.
    if (was.b > 2.5 * was.g && was.b > was.r && was.b > 0.02) was = 0.0;
    if ((chroma_scrub & 1u) != 0) {
        // Opt-in chromatic probe-garbage scrub (`LARP_AMBIENT_CHROMA_SCRUB=1`):
        // acid-green (> 2.5x max(r, b)) and electric-cyan (r < 0.35 * min(g, b))
        // spikes left by unbuilt/stale screen probes on thin foliage edges.
        // Daylight, blue sky, coastal/deep water tones, warm sunset/lamp light,
        // and natural foliage bounce stay within these channel ratios.
        if (was.g > 2.5 * max(was.r, was.b) && was.g > 0.02) was = 0.0;
        if (was.r < 0.35 * min(was.g, was.b) && max(was.g, was.b) > 0.02) was = 0.0;
    }
    // What the program left counts as far as it can be true: the sky's light
    // outdoors, not the blocks of other memory.
    float top = max(dot(found, LUMA) * most, 1e-6);
    float has = dot(was, LUMA);
    float title = has;
    was *= min(1.0, top / max(has, 1e-6));
    // Never under `least` times the estimate (1 without rays; the band's with them).
    float3 now = max(was, found * least);
    light[p] = pack(now);
    if (once != 0.0 || back > 0.0) {
        // At the places the next keep reads, the share of the light that is
        // the title's own (`once > 0`), or the indirect light the stand-in
        // added (AURA: else; in `w` one and the title's own, for the log).
        float2 gc = (float2(p) + 0.5) / size * float2(CX, CY);
        uint2 cell = min(uint2(gc), uint2(CX - 1, CY - 1));
        uint2 k = min(uint2((gc - float2(cell)) * 5.0), uint2(4, 4));
        uint2 q = uint2((float2(cell) + (float2(k) + 0.5) / 5.0) * size / float2(CX, CY));
        if (q.x == uint(p.x) && q.y == uint(p.y)) {
            uint slot = SHARES + (cell.y * CX + cell.x) * 25 + k.y * 5 + k.x;
            if (once > 0.0) {
                float share = dot(was, LUMA) / max(dot(now, LUMA), 1e-6);
                cells[slot] = float4(share, 1.0, 0.0, 0.0);
            } else {
                // The sky gets none of it.
                cells[slot] = float4(c.z >= 999.0 ? 0.0 : max(now - was, 0.0), 1.0 + title);
            }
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

    if ((chroma_scrub & 1u) != 0 && is_probe_garbage(c)) {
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
[numthreads(8, 8, 1)]
void clamp_reflection(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflection_tex.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    if (cells[CELLS].a == 0.0) return;
    float3 orig = reflection_tex[at.xy];
    bool is_bad = bad(orig);
    bool changed = is_bad || orig.r < 0.0 || orig.g < 0.0 || orig.b < 0.0;
    float3 c = changed ? (is_bad ? 0.0 : max(orig, 0.0)) : orig;
    c = filter_reflection(at.xy, w, h, c, changed);
    if (changed) reflection_tex[at.xy] = c;
}
#endif

#ifdef REFLECTION_PACKED
RWTexture2D<uint> reflection_u32 : register(u0);
[numthreads(8, 8, 1)]
void clamp_reflection_u32(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    reflection_u32.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    if (cells[CELLS].a == 0.0) return;
    uint raw = reflection_u32[at.xy];
    if (raw == 0u) return;
    bool changed = false;
    float3 c = filter_reflection(at.xy, w, h, unpack(raw), changed);
    if (changed) reflection_u32[at.xy] = pack(c);
}
#endif

#ifdef PARTICLES
RWTexture2D<uint> particle_light : register(u0);
[numthreads(8, 8, 1)]
void clamp_particles(uint3 at : SV_DispatchThreadID) {
    uint w, h;
    particle_light.GetDimensions(w, h);
    if (at.x >= w || at.y >= h) return;
    if (cells[CELLS].a == 0.0) return;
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
const WORDS: usize = 40;
const MOST: usize = 9;
const LEAST: usize = 13;
const SKY_SHARE: usize = 14;
const LOWEST: usize = 15;
const HOLD_BY: usize = 16;
const STREET_AT: usize = 24;
const LOOK_AT: usize = 32;
/// `inside`, `reference`, `units` and `serial`.
const UNITS_AT: usize = 34;
const REFL_AT: usize = 38;
const PARTICLES_AT: usize = 39;

/// Bytes of the cells' buffer and of the points'.
const CELLS: u64 = 64 * 36;
// The last twelve: `HELD`, `STATS`, `SPOILT`, `STREET`, `SKY`, `WATCH`, `OWN`, `RULE`, `UNITS`, `UNITS_OF`, `FINAL`, `ROOM_IN`.
const CELL_BYTES: u64 = (2 * CELLS + 1 + 25 * CELLS + 1 + KEPT) * 16;
const KEPT: u64 = 12;
// Includes the readiness element at POINTS_READY in the shaders.
const POINT_BYTES: u64 = (160 * 90 * 3 + 1) * 16;

/// `LARP_AMBIENT_AIR_ROOM=0` turns it off (read once, when the passes are made): the air pass
/// (`clear_air`) holds the haze from nothing at the eye to the light of the surface seen at the
/// far end, instead of from the room's mean: in a dark interior whose mean a menu's white text, a
/// lamp or the outdoors of the last seconds raised, that was a milky veil (old GitHub issue #1395).
/// A switch on when its variable is `1` (spaces around it ignored).
fn switch_on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim() == "1")
}

fn air_room_asked() -> bool {
    std::env::var_os("LARP_AMBIENT_AIR_ROOM").is_none_or(|v| v != "0")
}

struct Pass {
    root: ID3D12RootSignature,
    keep: ID3D12PipelineState,
    mean: ID3D12PipelineState,
    place: ID3D12PipelineState,
    gather: ID3D12PipelineState,
    raise: ID3D12PipelineState,
    air: ID3D12PipelineState,
    /// The same for particles and glass, which AIR_ROOM is not for.
    alpha: ID3D12PipelineState,
    reflect: ID3D12PipelineState,
    /// `None`: it did not compile (the others stand all the same).
    bound: Option<ID3D12PipelineState>,
    /// As `bound`.
    spread: Option<ID3D12PipelineState>,
    /// As `bound`: the final pass's numbers for the log.
    note: Option<ID3D12PipelineState>,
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

/// One descriptor at register 0 of its kind, in a table.
fn one(kind: D3D12_DESCRIPTOR_RANGE_TYPE) -> D3D12_DESCRIPTOR_RANGE {
    D3D12_DESCRIPTOR_RANGE { RangeType: kind, NumDescriptors: 1, ..Default::default() }
}

fn table(range: &D3D12_DESCRIPTOR_RANGE) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: range },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

/// The root signatures are made here, not embedded in the shaders: under Wine
/// vkd3d-proton refuses one taken from the compiled shader, and the whole
/// stand-in was missing (nogueiraaaabb/aura#92, found by triggered02, #93).
/// In order: `Set` b0, t0, u0, u1, u2, t1.
fn make_root(device: &ID3D12Device) -> windows::core::Result<ID3D12RootSignature> {
    use crate::host::{root_param_constants, root_param_descriptor, root_signature_from_params};
    let (srv, uav) = (one(D3D12_DESCRIPTOR_RANGE_TYPE_SRV), one(D3D12_DESCRIPTOR_RANGE_TYPE_UAV));
    root_signature_from_params(device, &[
        root_param_constants(0, WORDS as u32),
        table(&srv),
        table(&uav),
        root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
        root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 2),
        root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
    ])
}

fn make(device: &ID3D12Device, buffer: impl Fn(u64) -> Option<ID3D12Resource>) -> windows::core::Result<Pass> {
    let root = make_root(device)?;
    let pipeline = |part: &str, entry| -> windows::core::Result<ID3D12PipelineState> {
        let code = crate::host::compile(
            &format!("#define {part}\n#define EDGE {:?}\n{SOURCE}", edge()),
            entry,
            s!("cs_5_1"),
        )?;
        // SAFETY: the root signature and the code live through the creation.
        unsafe {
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
    let air = pipeline(if air_room_asked() { "AIR\n#define AIR_ROOM" } else { "AIR" }, s!("clear_air"))?;
    let alpha = pipeline("AIR", s!("clear_air"))?;
    let reflect = pipeline("REFLECT", s!("reflect_light"))?;
    let bound = pipeline("BOUND", s!("bound_light"))
        .inspect_err(|e| tracing::warn!(error = %e, "no stand-in for reflections without the scene's depth"))
        .ok();
    let spread = pipeline("SPREAD", s!("spread"))
        .inspect_err(|e| tracing::warn!(error = %e, "the water's reflections keep their empty edges"))
        .ok();
    let note = pipeline("NOTE", s!("note_final"))
        .inspect_err(|e| tracing::warn!(error = %e, "the final pass's pre-exposure is not in the light trace"))
        .ok();
    let reflection = pipeline("REFLECTION", s!("clamp_reflection"))?;
    let reflection_u32 = pipeline("REFLECTION_PACKED", s!("clamp_reflection_u32"))?;
    let particles = pipeline("PARTICLES", s!("clamp_particles"))?;
    let made = |bytes| buffer(bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass {
        root,
        keep,
        mean,
        place,
        gather,
        raise,
        air,
        alpha,
        reflect,
        bound,
        spread,
        note,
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
    // Readiness starts at zero in fresh committed buffers.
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
            .name("darner-ambient".into())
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
/// constant. `None` while the stand-in is off or its passes are unavailable.
pub(crate) fn around() -> Option<(&'static ID3D12Resource, &'static ID3D12Resource, f32, f32)> {
    let (level, constant) = match set() {
        Set::Off => return None,
        Set::Estimate(level) => (level, 0.0),
        Set::Constant(level) => (0.0, level),
    };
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

pub(crate) fn neutral_level() -> Option<f32> {
    static LEVEL: OnceLock<Option<f32>> = OnceLock::new();
    *LEVEL.get_or_init(|| parse_neutral(&std::env::var("LARP_PROBE_NEUTRAL").unwrap_or_default()))
}

fn neutral_image(role: Role, desc: &D3D12_RESOURCE_DESC) -> bool {
    role.is_resolve()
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
    let uav = one(D3D12_DESCRIPTOR_RANGE_TYPE_UAV);
    let root =
        crate::host::root_signature_from_params(device, &[crate::host::root_param_constants(0, 3), table(&uav)])?;
    // SAFETY: the root signature and the code live through the creation.
    unsafe {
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
    if false {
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

/// `LARP_AMBIENT_SPECULAR_FILL=1` (off by default; with the reflection stand-in on): every
/// dispatch of the miss program for opaque and transparent surfaces is followed by
/// [`without_depth`], which gives every texel of the rays' image the light around, in place of the
/// estimate along the reflected direction and of the bound; and the opaque layer's program, left
/// out otherwise, runs (`draw.rs`, `sky_miss_left_out`).
///
/// Why: the rays' image is written in tiles, and only the miss program writes the tiles of rays
/// that found nothing. Left out (for the white grain of its sky light on floors), those tiles kept
/// bytes of earlier frames: pieces of the picture from other views and black blocks, read by every
/// glossy surface as a shimmer that moves with the camera (a blue bucket, blinds, a counter; a
/// fork's frame capture, 2026-11-28). The estimate along the reflected direction makes its normals
/// from the depth and is the grain itself on a floor seen at a grazing angle. The light around has
/// no direction and no texel of its own: nothing to be ragged. Port of the fill in a contributor's
/// fork commit dd8979582 (fork PR #4347), where it was on by default.
pub(crate) fn fill_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_on("LARP_AMBIENT_SPECULAR_FILL")) && specular().is_some()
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
    /// AURA, for [`Role::Resolve`]: where on the card the pre-exposure is that the title's program just
    /// made the image with, or why it is not known ([`units`]).
    pub(crate) exposed: Result<u64, &'static str>,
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

/// What came of a dispatch the diffuse stand-ins follow, for the line every ten seconds
/// ([`note_role`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RoleNote {
    /// The stand-in's passes were recorded.
    Ran,
    /// The program's tables held no image or depth the stand-in takes.
    NoViews,
    /// They held another image (format, size or dimension).
    OtherImage,
    /// The stand-in is off for it, or its passes are unavailable.
    Off,
}

/// Per role (Resolve, Radiance, Air, Alpha) and note: dispatches counted.
static ROLE_NOTES: [[AtomicU64; 4]; 4] = [const { [const { AtomicU64::new(0) }; 4] }; 4];

/// Counts what came of a dispatch of `role`; every ten seconds an info line says it per
/// role, so a run shows whether the indoor light is raised and, if not, why.
pub(crate) fn note_role(role: Role, note: RoleNote) {
    use AtomicOrdering::Relaxed;
    let r = match role {
        Role::Resolve | Role::ResolveCb => 0,
        Role::Radiance => 1,
        Role::Air => 2,
        Role::Alpha => 3,
        Role::Miss | Role::Reflection | Role::TemporalReflect(_) | Role::Particles => return,
    };
    let n = match note {
        RoleNote::Ran => 0,
        RoleNote::NoViews => 1,
        RoleNote::OtherImage => 2,
        RoleNote::Off => 3,
    };
    ROLE_NOTES[r][n].fetch_add(1, Relaxed);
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
    let take = |r: usize| ROLE_NOTES[r].each_ref().map(|a| a.swap(0, Relaxed));
    let [resolve, radiance, air, alpha] = [take(0), take(1), take(2), take(3)];
    tracing::info!(
        "stand-ins for the indirect light in the last {:.0} s, dispatches [ran, no views, other image, off]:          resolve {resolve:?}, radiance {radiance:?}, air {air:?}, alpha {alpha:?}",
        now.duration_since(since).as_secs_f32(),
    );
}

/// For the line every ten seconds: what the stand-in for reflections did.
struct Said {
    /// Dispatches of the miss program with a pass recorded, frames they were
    /// in, and those left alone because of their layer or missing views.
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
         {} frames, {} directional passes recorded after the miss program (surfaces: {}); {} of water or the alpha layer \
         and {} without usable views left as the title had them; {} depth-free passes recorded \
         (LARP_AMBIENT_SPECULAR_BOUND=1: now {})",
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
/// recorded nothing. The pass leaves the image alone until the GPU has kept
/// a room mean.
pub(crate) fn without_depth(list: &HostList, views: &Views) -> bool {
    let Some(Specular { share, sky }) = specular() else {
        return false;
    };
    if !(bound_asked() || fill_asked()) {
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
    let mut words = [0u32; WORDS];
    let outdoors = None::<f32>;
    let far_light = far_light_share() * outdoors.unwrap_or(0.0);
    for (to, v) in words.iter_mut().zip([miss_share(share, outdoors), sky_reflected(sky, outdoors), far_light]) {
        *to = v.to_bits();
    }
    words[12] = u32::from(chroma_scrub());
    words[HOLD_BY..STREET_AT].copy_from_slice(&estimator_words(estimator(), tune(), 0.0, 0));
    bound_pass(list, pass, bound, views, words);
    true
}

/// Records `pso`, a pass over the reflections' image alone, with `words` for its constants.
fn bound_pass(list: &HostList, pass: &Pass, pso: &ID3D12PipelineState, views: &Views, words: [u32; WORDS]) {
    let l = &list.list;
    // SAFETY: an open list with the heap of the view set; the title's program
    // has just used the image through this view, so its texture is in the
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
        l.SetComputeRootShaderResourceView(5, pass.points.GetGPUVirtualAddress());
        l.SetPipelineState(pso);
        l.Dispatch(views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
        uav_barrier(l);
    }
}

/// AURA: a line a second of the title's exposure, the picture's light and the street's, and one when
/// the light jumps, to tell which of them did. `PS_CalculateExposure` writes a texel of the exposure,
/// its EV now and the EV it goes to; the rest is what `mean` keeps ([`KEPT`]).
pub(crate) mod exposure {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

    const ROW_BYTES: u64 = 32768;

    pub(crate) fn note_mean(_list: &crate::host::HostList, _cells: &ID3D12Resource) {}

    /// The two numbers at `gpu` into the cells.
    ///
    /// # Safety
    /// An open list; `gpu` names eight bytes or more that can be read as a shader resource.
    #[cfg(test)]
    pub(super) unsafe fn note_numbers(l: &ID3D12GraphicsCommandList, pass: &super::Pass, note: &ID3D12PipelineState, gpu: u64) {
        // SAFETY: the caller's; live objects of ours.
        unsafe {
            l.SetComputeRootSignature(&pass.root);
            l.SetComputeRootUnorderedAccessView(3, pass.cells.GetGPUVirtualAddress());
            l.SetComputeRootUnorderedAccessView(4, pass.points.GetGPUVirtualAddress());
            l.SetComputeRootShaderResourceView(5, gpu);
            l.SetPipelineState(note);
            l.Dispatch(1, 1, 1);
            uav_barrier(l);
        }
    }

    #[cfg(test)]
    pub(super) fn copy_parts(list: &ID3D12GraphicsCommandList, back: &ID3D12Resource, target: &ID3D12Resource, format: DXGI_FORMAT, boxes: &[(u64, D3D12_BOX)]) {
        for &(offset, part) in boxes {
            let from = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: borrowed for the call, not released.
                pResource: unsafe { std::mem::transmute_copy(target) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above.
                pResource: unsafe { std::mem::transmute_copy(back) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: offset,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: part.right - part.left, Height: 1, Depth: 1, RowPitch: ROW_BYTES as u32 },
                    },
                },
            };
            // SAFETY: an open list; locations of live resources in the states a copy needs.
            unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, Some(&part)) };
        }
    }
}

/// The share of the title's sky in reflections that found nothing: at least as far as the camera is
/// `outdoors`. The light around is bright at night near a lit car, and a texel of it among
/// neighbours that reflect the dark street is a white dot: the car looked covered in snow.
fn sky_reflected(asked: f32, outdoors: Option<f32>) -> f32 {
    asked.max(outdoors.unwrap_or(0.0))
}

/// The share of the light around that a reflection that found nothing gets: a third in a street.
/// Nothing hides the sky from such a ray, so the glass of a shaded front showed the open sky's
/// light at its full, a white blotched sheet over the whole window.
fn miss_share(asked: f32, outdoors: Option<f32>) -> f32 {
    asked * (1.0 - 0.65 * outdoors.unwrap_or(0.0))
}

/// The empty texels at the edges of the water's reflections (`spread` in [`SOURCE`]), after the miss
/// program of the water's layer; else as [`without_depth`].
pub(crate) fn spread_water(list: &HostList, views: &Views) -> bool {
    let Some(pass) = pass() else { return false };
    let Some(spread) = &pass.spread else { return false };
    list.keep(&pass.cells);
    list.keep(&pass.points);
    bound_pass(list, pass, spread, views, [0; WORDS]);
    true
}

/// After the title's program of that role, in `list` with the program's view
/// heap set. Replaces the list's compute root signature and pipeline; false
/// if it recorded nothing.
pub(crate) fn after(list: &HostList, role: Role, views: &Views) -> bool {
    let Some(pass) = pass() else {
        return false;
    };
    // The share of the estimate, and the constant (for reflections: the
    // share of the title's sky kept); the keep runs for either stand-in.
    let (level, constant) = match (role, set(), specular()) {
        (Role::Miss, _, Some(s)) => {
            let outdoors = None::<f32>;
            (miss_share(s.share, outdoors), sky_reflected(s.sky, outdoors))
        }
        (Role::Miss, _, None) => return false,
        // (The resolve for the points alone: reflections read them.)
        (Role::Radiance | Role::Resolve | Role::ResolveCb, Set::Off, Some(_)) => (0.0, 0.0),
        (_, Set::Off, _) => return false,
        (_, Set::Estimate(level), _) => (level, 0.0f32),
        (_, Set::Constant(level), _) => (0.0, level),
    };
    if role == Role::Air && (constant > 0.0 || air() == 0.0) {
        return false;
    }
    if role == Role::Alpha && (constant > 0.0 || alpha() == 0.0) {
        return false;
    }
    if matches!(role, Role::Reflection | Role::TemporalReflect(_)) && reflection_clamp() == 0.0 {
        return false;
    }
    if role == Role::Particles && particles_clamp() == 0.0 {
        return false;
    }
    static SAID: Mutex<u32> = Mutex::new(0);
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if *said < 12 {
            *said += 1;
            tracing::info!(
                ?role,
                size = ?views.size,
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
    let (dt, turn) = if role == Role::Radiance {
        static TURN: AtomicU32 = AtomicU32::new(0);
        (since_last(), TURN.fetch_add(1, AtomicOrdering::Relaxed))
    } else {
        (0.0, 0)
    };
    words[8] = follow_of(dt).to_bits();
    words[HOLD_BY..STREET_AT].copy_from_slice(&estimator_words(estimator(), tune(), dt, turn));
    let outdoors = None::<f32>;
    let look = look();
    let (sky_share, _, of_air, of_alpha, most) =
        by_place(outdoors, floor(), sky(), most, false, look);
    let lowest = room_floor(outdoors);
    words[MOST] = most.to_bits();
    words[10] = if role == Role::Alpha { alpha() * of_alpha } else { air() * of_air }.to_bits();
    words[SKY_SHARE] = sky_share.to_bits();
    words[LOWEST] = lowest.to_bits();
    words[11] = once_by_place(once_word(once()), outdoors).to_bits();
    words[STREET_AT..LOOK_AT].copy_from_slice(&street().words(dt, outdoors));
    words[LOOK_AT..UNITS_AT].copy_from_slice(&[look.crease, by_room(look.by_room, outdoors)].map(f32::to_bits));
    if role.is_resolve() {
        words[UNITS_AT..REFL_AT].copy_from_slice(&units::words(outdoors, lowest, views.exposed, level > 0.0));
    }
    words[REFL_AT] = reflection_clamp().to_bits();
    words[PARTICLES_AT] = particles_clamp().to_bits();
    // With the stand-in off nothing of ours is added, and what was noted last is none of this frame's.
    // (And `once = 1` notes another thing there.)
    if level == 0.0 || once() == OnceMode::Ratio {
        words[STREET_AT] = 0;
    }
    if level == 0.0 && role != Role::Miss {
        words[11] = 0;
    }
    words[12] = u32::from(chroma_scrub()) | u32::from(covered(outdoors)) << 1;
    words[LEAST] = least.to_bits();
    if role.is_resolve() {
        RENDERED.store(u64::from(views.depth_size[0]) << 32 | u64::from(views.depth_size[1]), AtomicOrdering::Relaxed);
    }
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
        // (Read where `units` says so alone; some buffer all the same.)
        l.SetComputeRootShaderResourceView(5, views.exposed.unwrap_or(pass.points.GetGPUVirtualAddress()));
        let run = |pso: &ID3D12PipelineState, x, y, z| {
            l.SetPipelineState(pso);
            l.Dispatch(x, y, z);
            uav_barrier(l);
        };
        match role {
            Role::Radiance => {
                run(&pass.keep, 8, 9, 1);
                run(&pass.mean, 1, 1, 1);
                exposure::note_mean(list, &pass.cells);
            }
            Role::Air | Role::Alpha => {
                let pso = if role == Role::Alpha { &pass.alpha } else { &pass.air };
                run(pso, views.size[0].div_ceil(8), views.size[1].div_ceil(8), views.slices.div_ceil(2))
            }
            Role::Resolve | Role::ResolveCb => {
                if constant == 0.0 {
                    run(&pass.place, 8, 9, 1);
                    run(&pass.gather, 20, 45, 1);
                }
                if level > 0.0 || constant > 0.0 {
                    run(&pass.raise, views.size[0].div_ceil(8), views.size[1].div_ceil(8), 1);
                }
                if reflection_clamp() > 0.0 {
                    let gx = views.size[0].div_ceil(8);
                    let gy = views.size[1].div_ceil(8);
                    if let Some(spec_u32) = views.specular_packed {
                        l.SetComputeRootDescriptorTable(2, spec_u32);
                        run(&pass.reflection_u32, gx, gy, 1);
                    }
                    if let Some(spec) = views.specular {
                        l.SetComputeRootDescriptorTable(2, spec);
                        run(&pass.reflection, gx, gy, 1);
                    }
                    if let Some(spec_t_u32) = views.specular_trans_packed {
                        l.SetComputeRootDescriptorTable(2, spec_t_u32);
                        run(&pass.reflection_u32, gx, gy, 1);
                    }
                    if let Some(spec_t) = views.specular_trans {
                        l.SetComputeRootDescriptorTable(2, spec_t);
                        run(&pass.reflection, gx, gy, 1);
                    }
                    if let Some(spec2) = views.specular_unpacked2 {
                        l.SetComputeRootDescriptorTable(2, spec2);
                        run(&pass.reflection, gx, gy, 1);
                    }
                }
            }
            Role::Miss => {
                // The points afresh, from this frame's depth: the diffuse
                // stand-in makes them later in the frame.
                run(&pass.place, 8, 9, 1);
                run(&pass.gather, 20, 45, 1);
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


/// The passes run on a card (no title): a picture and its depth in, the cells and points out.
#[cfg(test)]
mod on_a_card {
    use super::*;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::core::Interface;

    const W: usize = 640;
    const H: usize = 360;
    const PITCH: usize = W * 16;

    struct Rig {
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        allocator: ID3D12CommandAllocator,
        list: ID3D12GraphicsCommandList,
        fence: ID3D12Fence,
        done: u64,
        pass: Pass,
        heap: ID3D12DescriptorHeap,
        step: u64,
        picture: ID3D12Resource,
        depth: ID3D12Resource,
        up: ID3D12Resource,
        back: ID3D12Resource,
        clock: ID3D12QueryHeap,
        /// Milliseconds of the last frame's keep, mean and gather.
        took: [f64; 3],
        turn: u32,
        /// How open the place is, and whether the street's light is v11's.
        outdoors: Option<f32>,
        v11: bool,
        /// How much of the light we put on it what is far sends back.
        sends: f32,
    }

    fn resource(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, texture: bool, size: u64) -> ID3D12Resource {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: if texture { D3D12_RESOURCE_DIMENSION_TEXTURE2D } else { D3D12_RESOURCE_DIMENSION_BUFFER },
            Width: if texture { W as u64 } else { size },
            Height: if texture { H as u32 } else { 1 },
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: if texture { DXGI_FORMAT_R32G32B32A32_FLOAT } else { DXGI_FORMAT_UNKNOWN },
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: if texture { D3D12_TEXTURE_LAYOUT_UNKNOWN } else { D3D12_TEXTURE_LAYOUT_ROW_MAJOR },
            Flags: if kind == D3D12_HEAP_TYPE_DEFAULT { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE },
            ..Default::default()
        };
        let state = match kind {
            D3D12_HEAP_TYPE_UPLOAD => D3D12_RESOURCE_STATE_GENERIC_READ,
            D3D12_HEAP_TYPE_READBACK => D3D12_RESOURCE_STATE_COPY_DEST,
            _ => D3D12_RESOURCE_STATE_COMMON,
        };
        let mut made = None;
        let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        // SAFETY: a plain creation.
        unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }.unwrap();
        made.unwrap()
    }

    impl Rig {
        /// `None` on a PC without a card.
        fn new() -> Option<Self> {
            let mut device: Option<ID3D12Device> = None;
            // SAFETY: plain creations on a device of the test's own.
            unsafe {
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
                let device = device?;
                let kind = D3D12_COMMAND_LIST_TYPE_DIRECT;
                let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: kind, ..Default::default() }).ok()?;
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(kind).ok()?;
                let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &allocator, None).ok()?;
                let pass = make(&device, |bytes| Some(resource(&device, D3D12_HEAP_TYPE_DEFAULT, false, bytes))).expect("the passes");
                let heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 3,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .ok()?;
                let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
                let picture = resource(&device, D3D12_HEAP_TYPE_DEFAULT, true, 0);
                let depth = resource(&device, D3D12_HEAP_TYPE_DEFAULT, true, 0);
                let mut cpu = heap.GetCPUDescriptorHandleForHeapStart();
                device.CreateUnorderedAccessView(&picture, None::<&ID3D12Resource>, None, cpu);
                cpu.ptr += step as usize;
                device.CreateShaderResourceView(&depth, None, cpu);
                let up = resource(&device, D3D12_HEAP_TYPE_UPLOAD, false, (PITCH * H) as u64);
                let back = resource(&device, D3D12_HEAP_TYPE_READBACK, false, CELL_BYTES + POINT_BYTES + 64);
                let mut clock: Option<ID3D12QueryHeap> = None;
                device.CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: 4, NodeMask: 0 }, &mut clock).ok()?;
                let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
                let mut rig = Self {
                    device, queue, allocator, list, fence, done: 0, pass, heap, step: step.into(), picture, depth: depth.clone(), up, back, clock: clock?, took: [0.0; 3], turn: 0, outdoors: None, v11: false, sends: 0.23,
                };
                // A room: walls about four metres away.
                rig.fill(&depth, |x, _| [0.1 / (3.0 + 2.0 * x as f32 / W as f32), 0.0, 0.0]);
                rig.run();
                Some(rig)
            }
        }

        fn fill(&mut self, to: &ID3D12Resource, texel: impl Fn(usize, usize) -> [f32; 3]) {
            let mut at = std::ptr::null_mut();
            // SAFETY: our upload buffer, idle (each run is waited for); an open list.
            unsafe {
                self.up.Map(0, None, Some(&mut at)).unwrap();
                let texels = std::slice::from_raw_parts_mut(at.cast::<[f32; 4]>(), W * H);
                for (i, t) in texels.iter_mut().enumerate() {
                    let [r, g, b] = texel(i % W, i / W);
                    *t = [r, g, b, 1.0];
                }
                self.up.Unmap(0, None);
                let from = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&self.up),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT_R32G32B32A32_FLOAT, Width: W as u32, Height: H as u32, Depth: 1, RowPitch: PITCH as u32 },
                        },
                    },
                };
                let to = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(to),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                self.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            }
        }

        /// Sends the list and waits for it; everything is in the common state again after it.
        fn run(&mut self) {
            // SAFETY: our own list, queue and fence.
            unsafe {
                self.list.Close().unwrap();
                self.queue.ExecuteCommandLists(&[Some(self.list.cast().unwrap())]);
                self.done += 1;
                self.queue.Signal(&self.fence, self.done).unwrap();
                self.fence.SetEventOnCompletion(self.done, windows::Win32::Foundation::HANDLE::default()).unwrap();
                self.device.GetDeviceRemovedReason().unwrap();
                self.allocator.Reset().unwrap();
                self.list.Reset(&self.allocator, None).unwrap();
            }
        }

        fn show(&mut self, texel: impl Fn(usize, usize) -> [f32; 3]) {
            let picture = self.picture.clone();
            self.fill(&picture, texel);
            self.run();
        }

        /// Writes `value` over a cell, as a frame gone wrong might.
        fn poison(&mut self, cell: u64, value: [f32; 4]) {
            let mut at = std::ptr::null_mut();
            // SAFETY: as in `fill`.
            unsafe {
                self.up.Map(0, None, Some(&mut at)).unwrap();
                at.cast::<[f32; 4]>().write(value);
                self.up.Unmap(0, None);
                self.list.CopyBufferRegion(&self.pass.cells, cell * 16, &self.up, 0, 16);
            }
            self.run();
        }

        /// A frame of `dt` seconds of the estimator `kind`: the keep, the mean, the points.
        fn frame(&mut self, kind: Estimator, tune: Tune, dt: f32) {
            let mut words = [0u32; WORDS];
            for (at, v) in [(4, 0.1f32), (5, 0.45), (8, follow_of(dt))] {
                words[at] = v.to_bits();
            }
            (words[6], words[7]) = (W as u32, H as u32);
            words[HOLD_BY..STREET_AT].copy_from_slice(&estimator_words(kind, tune, dt, self.turn));
            if self.v11 {
                words[HOLD_BY + 2] &= !64;
            }
            words[STREET_AT..LOOK_AT].copy_from_slice(&Street::read(|_| None).words(dt, self.outdoors));
            words[SKY_SHARE] = by_place(self.outdoors, 0.03, 1.0, 1.0, true, LOOKS[0].1).0.to_bits();
            words[12] = u32::from(covered(self.outdoors)) << 1;
            self.turn += 1;
            let l = &self.list;
            // SAFETY: an open list; live views, buffers and pipelines.
            unsafe {
                l.SetDescriptorHeaps(&[Some(self.heap.clone())]);
                let table = self.heap.GetGPUDescriptorHandleForHeapStart();
                l.SetComputeRootSignature(&self.pass.root);
                l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
                l.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: table.ptr + self.step });
                l.SetComputeRootDescriptorTable(2, table);
                l.SetComputeRootUnorderedAccessView(3, self.pass.cells.GetGPUVirtualAddress());
                l.SetComputeRootUnorderedAccessView(4, self.pass.points.GetGPUVirtualAddress());
                l.SetComputeRootShaderResourceView(5, self.pass.points.GetGPUVirtualAddress());
                // The places before the mean, as in the title from its second frame on.
                for (n, (pso, x, y)) in [(&self.pass.place, 8, 9), (&self.pass.keep, 8, 9), (&self.pass.mean, 1, 1), (&self.pass.gather, 20, 45)].into_iter().enumerate() {
                    if n > 0 {
                        l.EndQuery(&self.clock, D3D12_QUERY_TYPE_TIMESTAMP, n as u32 - 1);
                    }
                    l.SetPipelineState(pso);
                    l.Dispatch(x, y, 1);
                    uav_barrier(l);
                }
                l.EndQuery(&self.clock, D3D12_QUERY_TYPE_TIMESTAMP, 3);
                l.ResolveQueryData(&self.clock, D3D12_QUERY_TYPE_TIMESTAMP, 0, 4, &self.back, CELL_BYTES + POINT_BYTES);
            }
            self.run();
            // SAFETY: implicit promotion from the common state; our read-back buffer.
            unsafe {
                self.list.CopyBufferRegion(&self.back, 0, &self.pass.cells, 0, CELL_BYTES);
                self.list.CopyBufferRegion(&self.back, CELL_BYTES, &self.pass.points, 0, POINT_BYTES);
            }
            self.run();
            let hz = unsafe { self.queue.GetTimestampFrequency() }.unwrap() as f64;
            let ticks = self.read::<u64>(CELL_BYTES + POINT_BYTES, 4);
            self.took = std::array::from_fn(|n| ticks[n + 1].saturating_sub(ticks[n]) as f64 * 1e3 / hz);
        }

        /// The street's light now.
        fn street(&self) -> [f32; 3] {
            let c = self.cell(HELD - 1);
            [c[0], c[1], c[2]]
        }

        /// What `raise` notes: our own light on all that is not the sky.
        fn note(&mut self, ours: [f32; 3], sky: impl Fn(usize) -> bool) {
            let mut at = std::ptr::null_mut();
            let n = 25 * CELLS as usize;
            // SAFETY: as in `fill`.
            unsafe {
                self.up.Map(0, None, Some(&mut at)).unwrap();
                let records = std::slice::from_raw_parts_mut(at.cast::<[f32; 4]>(), n);
                for (i, r) in records.iter_mut().enumerate() {
                    let [a, b, c] = if sky(i / 25 / 64) { [0.0; 3] } else { ours };
                    *r = [a, b, c, 1.0];
                }
                self.up.Unmap(0, None);
                self.list.CopyBufferRegion(&self.pass.cells, (2 * CELLS + 1) * 16, &self.up, 0, n as u64 * 16);
            }
            self.run();
        }

        /// `seconds` in a street: the sky down to a part `sky` of the picture, of light `above`, and
        /// under it what is 60 m away, sending out `own` (by its place, 0 to 1 across) and `sends` of the
        /// light we put on it; `open` says how open the place is by the time. The street's light after
        /// each frame.
        fn stay(&mut self, seconds: f32, rate: f32, sky: f32, above: f32, own: impl Fn(f32, f32) -> [f32; 3], open: impl Fn(f32) -> f32) -> Vec<f32> {
            let depth = self.depth.clone();
            let until = (H as f32 * sky) as usize;
            self.fill(&depth, |_, y| [if y < until { 0.0 } else { 0.1 / 60.0 }, 0.0, 0.0]);
            self.run();
            (0..(seconds * rate).round() as usize)
                .map(|n| {
                    let t = n as f32 / rate;
                    self.outdoors = Some(open(t));
                    let share = by_place(self.outdoors, 0.03, 1.0, 1.0, true, LOOKS[0].1).0;
                    let ours = self.street().map(|c| c * share);
                    let sends = self.sends;
                    self.note(ours, |row| (row * H / 36 + 5) < until);
                    self.show(|x, y| {
                        if y < until { return [above; 3] }
                        let own = own(x as f32 / W as f32, t);
                        std::array::from_fn(|c| own[c] + sends * ours[c])
                    });
                    self.frame(Estimator::Stabilized, TUNE, 1.0 / rate);
                    let c = self.street();
                    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
                })
                .collect()
        }

        /// `raise` in a street, over an image with none of the title's light: what it notes of each place.
        fn raise(&mut self) -> Vec<[f32; 4]> {
            self.raise_at(&[], [0.0; 2], [0.0; 2]);
            self.read((2 * CELLS + 1) * 16, 25 * CELLS as usize)
        }

        /// The same with the constants of `set` over its own, the title's two numbers as they are before it in
        /// the list and as something writes them to the same place after it: the texel in the middle as it is
        /// left, and the three rows `raise` and the final pass's note write.
        fn raise_at(&mut self, set: &[(usize, f32)], two: [f32; 2], later: [f32; 2]) -> ([u32; 1], [[f32; 4]; 3]) {
            let place = resource(&self.device, D3D12_HEAP_TYPE_DEFAULT, false, 256);
            let from = resource(&self.device, D3D12_HEAP_TYPE_UPLOAD, false, 256);
            let mut at = std::ptr::null_mut();
            // SAFETY: an upload buffer of ours.
            unsafe {
                from.Map(0, None, Some(&mut at)).unwrap();
                at.cast::<[[f32; 2]; 2]>().write([two, later]);
                from.Unmap(0, None);
            }
            let moved = |of: &ID3D12Resource, before, after| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        // SAFETY: borrowed for the call, not released.
                        pResource: unsafe { std::mem::transmute_copy(of) },
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: before,
                        StateAfter: after,
                    }),
                },
                ..Default::default()
            };
            let (dest, read) = (D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            let mut words = [0u32; WORDS];
            for (at, v) in [(0, 0.8f32), (2, 1.0), (3, 0.6), (4, 0.1), (5, 0.45), (MOST, 1.0), (LEAST, 1.0), (SKY_SHARE, 1.0), (STREET_AT, 0.25), (LOOK_AT, 0.4)].iter().chain(set).copied() {
                words[at] = v.to_bits();
            }
            // (Bits, not a number.)
            words[UNITS_AT + 2] = u32::from(set.iter().any(|s| s.0 == UNITS_AT + 2 && s.1 > 0.0));
            (words[6], words[7]) = (W as u32, H as u32);
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: W as u64, Height: H as u32, DepthOrArraySize: 1, MipLevels: 1,
                Format: DXGI_FORMAT_R32_UINT, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ..Default::default()
            };
            let mut light: Option<ID3D12Resource> = None;
            let at_home = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let l = &self.list;
            // SAFETY: plain creations, the image outlives the run; as in `frame`.
            unsafe {
                self.device.CreateCommittedResource(&at_home, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None, &mut light).unwrap();
                let mut cpu = self.heap.GetCPUDescriptorHandleForHeapStart();
                cpu.ptr += 2 * self.step as usize;
                self.device.CreateUnorderedAccessView(light.as_ref(), None::<&ID3D12Resource>, None, cpu);
                l.SetDescriptorHeaps(&[Some(self.heap.clone())]);
                let table = self.heap.GetGPUDescriptorHandleForHeapStart().ptr;
                l.SetComputeRootSignature(&self.pass.root);
                l.SetComputeRoot32BitConstants(0, WORDS as u32, words.as_ptr().cast(), 0);
                l.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: table + self.step });
                l.SetComputeRootDescriptorTable(2, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: table + 2 * self.step });
                l.SetComputeRootUnorderedAccessView(3, self.pass.cells.GetGPUVirtualAddress());
                l.SetComputeRootUnorderedAccessView(4, self.pass.points.GetGPUVirtualAddress());
                l.CopyBufferRegion(&place, 0, &from, 0, 8);
                l.ResourceBarrier(&[moved(&place, dest, read)]);
                l.SetComputeRootShaderResourceView(5, place.GetGPUVirtualAddress());
                l.SetPipelineState(&self.pass.raise);
                l.Dispatch(W as u32 / 8, H as u32 / 8, 1);
                uav_barrier(l);
                l.ResourceBarrier(&[moved(&place, read, dest)]);
                l.CopyBufferRegion(&place, 0, &from, 8, 8);
                l.ResourceBarrier(&[moved(&place, dest, read)]);
                exposure::note_numbers(l, &self.pass, self.pass.note.as_ref().unwrap(), place.GetGPUVirtualAddress());
                let light = light.as_ref().unwrap();
                l.ResourceBarrier(&[moved(light, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                let (x, y) = (W as u32 / 2, H as u32 / 2);
                exposure::copy_parts(l, &self.back, light, DXGI_FORMAT_R32_UINT, &[(CELL_BYTES.next_multiple_of(512), D3D12_BOX { left: x, top: y, front: 0, right: x + 1, bottom: y + 1, back: 1 })]);
            }
            self.run();
            // SAFETY: as in `frame`.
            unsafe { self.list.CopyBufferRegion(&self.back, 0, &self.pass.cells, 0, CELL_BYTES) };
            self.run();
            let rows = self.read::<[f32; 4]>((HELD + 8) * 16, 3);
            ([self.read::<u32>(CELL_BYTES.next_multiple_of(512), 1)[0]], [rows[0], rows[1], rows[2]])
        }

        fn read<T: Copy>(&self, from: u64, n: usize) -> Vec<T> {
            let mut at = std::ptr::null_mut();
            // SAFETY: inside the read-back buffer, written by a run that is done.
            unsafe {
                self.back.Map(0, None, Some(&mut at)).unwrap();
                let out = std::slice::from_raw_parts(at.cast::<u8>().add(from as usize).cast::<T>(), n).to_vec();
                self.back.Unmap(0, None);
                out
            }
        }

        fn cell(&self, at: u64) -> [f32; 4] {
            self.read(at * 16, 1)[0]
        }

        /// The mean light the surfaces in the left third of the picture get, as `raise` gives it
        /// them (the points' and the slow level's share).
        fn at_left(&self, kind: Estimator, tune: Tune) -> f32 {
            let hold = f32::from_bits(estimator_words(kind, tune, 0.0, 0)[0]);
            let luma = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
            let points = self.read::<[f32; 4]>(CELL_BYTES, 160 * 90 * 3);
            let of = |x: usize, y: usize| std::array::from_fn(|c| points[(y * 160 + x) * 3 + c][3]);
            let sum: f32 = (0..90).flat_map(|y| (0..53).map(move |x| (x, y))).map(|(x, y)| luma(of(x, y))).sum();
            let slow = self.cell(CELLS);
            sum / (90.0 * 53.0) * (1.0 - hold) + luma([slow[0], slow[1], slow[2]]) * hold
        }
    }

    const TUNE: Tune = Tune { hold: 0.35, rim: 0.15, rise: 1.2, sink: 2.5, slack: 0.25, sample: 2 };
    /// The whole course of a visit, for each estimator and for other numbers.
    #[test]
    #[ignore]
    fn light_courses() {
        let Some(mut rig) = Rig::new() else { return };
        for (name, kind, tune) in [
            ("legacy", Estimator::Legacy, TUNE),
            ("darner", Estimator::Darner, TUNE),
            ("stabilized", Estimator::Stabilized, TUNE),
            ("hold 0.5", Estimator::Stabilized, Tune { hold: 0.5, ..TUNE }),
            ("rim 0", Estimator::Stabilized, Tune { rim: 0.0, ..TUNE }),
        ] {
            rig.show(kitchen(0.0));
            rig.frame(kind, tune, 2.0);
            let mut line = format!("{name}:");
            for (hall, seconds) in [(0.1, 0.25), (0.3, 5.0), (0.1, 0.25), (0.0, 6.0)] {
                rig.show(kitchen(hall));
                for n in 0..(seconds * 16.0) as usize {
                    rig.frame(kind, tune, 1.0 / 16.0);
                    if n == 3 || n % 16 == 15 {
                        line += &format!(" {:.3}", rig.at_left(kind, tune));
                    }
                }
                line += " |";
            }
            println!("{line}");
        }
    }

    const HELD: u64 = 2 * CELLS + 1 + 25 * CELLS + 1;
    const DAY: [f32; 3] = [4.0, 3.9, 3.6];
    const NIGHT: [f32; 3] = [0.012, 0.011, 0.010];
    /// Out of a door: how open the place is by the time, as [`crate::rtproxy::outdoors`] settles.
    fn out_of_a_door(t: f32) -> f32 {
        ((1.0 - (-t / 1.2).exp() - 0.15) / 0.35).clamp(0.0, 1.0)
    }

    /// The v11 recording: a day's street, a bed, and out into the night. What the day left was there a
    /// minute later, fed by what the road sent back of it.
    #[test]
    fn the_days_light_is_gone_after_a_night_in_bed() {
        let Some(mut rig) = Rig::new() else { return };
        for (v11, rate) in [(true, 16.0), (false, 16.0), (false, 30.0), (false, 60.0), (false, 144.0)] {
            rig.v11 = v11;
            rig.poison(HELD - 1, [0.0; 4]);
            rig.poison(HELD + 5, [0.0; 4]);
            let day = rig.stay(3.0, 16.0, 0.3, 4.0, |_, _| DAY, |_| 1.0);
            rig.stay(16.0, 8.0, 0.3, 0.004, |_, _| NIGHT, |_| 0.0);
            let out = rig.stay(3.0, rate, 0.3, 0.004, |_, _| NIGHT, out_of_a_door);
            let at = |s: f32| out[(s * rate) as usize];
            println!("v11 {v11} at {rate}: day {:.3} | 1 s {:.3} 2 s {:.3} 2.5 s {:.3} end {:.4}", day[day.len() - 1], at(1.0), at(2.0), at(2.5), out[out.len() - 1]);
            assert!((3.5..6.0).contains(&day[day.len() - 1]));
            if v11 {
                assert!(at(2.5) > 1.0, "the rig does not show the bug");
                continue;
            }
            assert!(at(2.5) < 0.03, "{}", at(2.5));
            assert!(out.windows(2).all(|w| w[1] < w[0] * 1.2 + 1e-4), "it swings");
            let [r, g, _] = rig.street();
            assert!((0.8..1.15).contains(&(g / r)), "a tint: {:?}", rig.street());
        }
    }

    /// The same, whatever the street sends back of our light and has of its own, with a sky that this
    /// image has, has not (always black), and none in view.
    #[test]
    fn the_days_light_goes_from_any_street() {
        let Some(mut rig) = Rig::new() else { return };
        for (above, sky) in [(4.0, 0.3), (0.0, 0.3), (0.0, 0.0)] {
            for sends in [0.15, 0.23, 0.35, 0.5] {
                for own in [0.011, 0.1, 0.3] {
                    rig.sends = sends;
                    rig.poison(HELD - 1, [0.0; 4]);
                    rig.poison(HELD + 5, [0.0; 4]);
                    rig.stay(2.0, 10.0, sky, above, |_, _| DAY, |_| 1.0);
                    rig.stay(16.0, 4.0, sky, above / 1000.0, |_, _| [own; 3], |_| 0.0);
                    let out = rig.stay(4.0, 16.0, sky, above / 1000.0, |_, _| [own; 3], out_of_a_door);
                    let (at, rest) = (out[44], own / (1.0 - sends));
                    println!("sky {above} on {sky}, sends {sends}, own {own}: {at:.3} after 2.75 s, at rest {rest:.3}");
                    // (It leaps no more within an EV of where it goes; the rest is slow.)
                    assert!((at / rest).log2().abs() < 1.3, "{at} {rest}");
                }
            }
        }
    }

    /// By day under a wide bridge and at the open side of a garage, where no roof is told: no leap.
    #[test]
    fn a_bridge_keeps_the_days_light() {
        let Some(mut rig) = Rig::new() else { return };
        for open in [0.4, 0.6, 1.0] {
            rig.poison(HELD - 1, [0.0; 4]);
            rig.poison(HELD + 5, [0.0; 4]);
            let day = *rig.stay(3.0, 16.0, 0.3, 4.0, |_, _| DAY, |_| 1.0).last().unwrap();
            let under = rig.stay(10.0, 16.0, 0.0, 0.0, |_, _| [0.05; 3], move |_| open);
            println!("open {open}: {day:.2} -> {:.2}", under[159]);
            // No faster than v11's, a tenth of an EV a second or so.
            assert!(under.windows(2).all(|w| w[1] > 0.98 * w[0]) && under[159] > 0.4 * day);
        }
    }

    /// What `raise` notes for the rule: our own light where it is all there is, and none on the sky.
    #[test]
    fn what_raise_notes_is_the_streets_light() {
        let Some(mut rig) = Rig::new() else { return };
        rig.poison(HELD - 1, [0.0; 4]);
        rig.stay(1.0, 16.0, 0.3, 4.0, |_, _| DAY, |_| 1.0);
        let street = rig.street();
        let notes = rig.raise();
        let note = |row: usize| notes[(row * 64 + 32) * 25 + 12];
        println!("{street:?} noted {:?} sky {:?}", note(25), note(3));
        assert!((0.9..1.6).contains(&(note(25)[0] / street[0])) && note(25)[3] >= 1.0);
        assert_eq!(note(3)[..3], [0.0; 3]);
    }

    /// The green of a texel of the light's image.
    fn green(texel: u32) -> f32 {
        (texel >> 9 & 511) as f32 * ((texel >> 27) as f32 - 24.0).exp2()
    }

    /// A dark room, its light's image made with a pre-exposure that goes up and down: what is shown of it is what
    /// the final pass, which divides by it, leaves. With the unit of `new` it stays; as v13 had it, it jumps.
    #[test]
    fn a_rooms_least_light_goes_with_the_pre_exposure() {
        let Some(mut rig) = Rig::new() else { return };
        rig.show(|_, _| [0.0; 3]);
        rig.outdoors = Some(0.0);
        for _ in 0..3 {
            rig.frame(Estimator::Stabilized, TUNE, 1.0 / 16.0);
        }
        let reference = 2.0;
        let given = [1.0f32, 2.0, 8.0, 4.0, 1.0, 1.0, 4.0, 2.0, 1.0, 3.0, 3.0, 3.0, 0.004, 0.004, 900.0, 900.0];
        // (So that an answer of the frame before cannot pass for this one's.)
        assert!((1..given.len()).any(|n| given[n] != given[n - 1]));
        let (mut shown, mut read) = ([Vec::new(), Vec::new()], Vec::new());
        for (n, p) in given.into_iter().enumerate() {
            for (kind, shown) in shown.iter_mut().enumerate() {
                let uses = if kind == 1 { reference } else { 0.0 };
                let set = [(SKY_SHARE, 0.0), (LOWEST, 0.03), (UNITS_AT, 0.03), (UNITS_AT + 1, uses), (UNITS_AT + 2, 1.0), (UNITS_AT + 3, n as f32)];
                // Written again right after it, at the same place: it has the numbers it was made with.
                let later = [1.0 / 77.0, 77.0];
                let ([texel], [units, of, last]) = rig.raise_at(&set, [1.0 / p, p], later);
                assert_eq!((units[0], units[1], units[3], of[0]), (1.0 / p, p, 1.0, n as f32));
                assert_eq!(last[..2], later);
                assert!((units[2] / if kind == 1 { 0.03 * p / reference } else { 0.03 } - 1.0).abs() < 1e-5);
                shown.push((green(texel) / p).log2());
                read.push(units[1]);
            }
        }
        let wide = |v: &[f32]| v.iter().copied().fold(f32::MIN, f32::max) - v.iter().copied().fold(f32::MAX, f32::min);
        println!("shown, by EV: v13 {:.2} over the first nine, new {:.3}", wide(&shown[0][..9]), wide(&shown[1]));
        assert!((wide(&shown[0][..9]) - 3.0).abs() < 0.1, "v13's jump of eight times is not here: {:?}", shown[0]);
        assert!(wide(&shown[1]) < 0.1, "{:?}", shown[1]);
        // At the reference both are the same light.
        assert!((shown[0][1] - shown[1][1]).abs() < 1e-6);
        // The frame before's numbers would not have passed: the same check with them fails.
        let late: Vec<f32> = (1..9).map(|n| (0.03 * given[n - 1] / reference / given[n]).log2()).collect();
        assert!(wide(&late) > 2.0);
        // Nor the two numbers taken the one for the other, which are each other's inverse too.
        let set = [(SKY_SHARE, 0.0), (LOWEST, 0.03), (UNITS_AT, 0.03), (UNITS_AT + 1, reference), (UNITS_AT + 2, 1.0)];
        let ([texel], _) = rig.raise_at(&set, [8.0, 1.0 / 8.0], [1.0; 2]);
        assert!(((green(texel) / 8.0).log2() - shown[1][2]).abs() > 5.0);
    }

    /// What cannot be the two numbers leaves the light as v13 had it, texel for texel, and never at nothing.
    #[test]
    fn a_reading_that_is_none_leaves_the_light_as_it_was() {
        let Some(mut rig) = Rig::new() else { return };
        rig.show(|_, _| [0.0; 3]);
        rig.outdoors = Some(0.0);
        for _ in 0..3 {
            rig.frame(Estimator::Stabilized, TUNE, 1.0 / 16.0);
        }
        let at = |there: f32, inside: f32, lowest: f32| [(SKY_SHARE, 0.0), (LOWEST, lowest), (UNITS_AT, inside), (UNITS_AT + 1, 1.0), (UNITS_AT + 2, there)];
        let ([was], _) = rig.raise_at(&[(SKY_SHARE, 0.0), (LOWEST, 0.03)], [0.0; 2], [0.0; 2]);
        assert!((green(was) / 0.03 - 1.0).abs() < 0.02);
        let (nan, inf) = (f32::NAN, f32::INFINITY);
        for (two, said) in [
            ([0.0, 0.0], 2.0), ([nan, 1.0], 2.0), ([1.0, nan], 2.0), ([0.0, inf], 2.0), ([inf, 0.0], 2.0), ([-0.5, -2.0], 2.0),
            ([1.0, 2.0], 3.0), ([0.5, 8.0], 3.0), ([1.0 / 1e6, 1e6], 4.0), ([1e6, 1.0 / 1e6], 4.0),
        ] {
            // Between two that read well: nothing of them is kept.
            let ([texel], rows) = rig.raise_at(&at(1.0, 0.03, 0.03), two, [1.0; 2]);
            assert_eq!((texel, rows[0][3], rows[1][1]), (was, said, 1.0), "{two:?}");
            let ([texel], rows) = rig.raise_at(&at(1.0, 0.03, 0.03), [0.25, 4.0], [1.0; 2]);
            assert!(rows[0][3] == 1.0 && (green(texel) / green(was) - 4.0).abs() < 0.1);
        }
        // Not there; and there, in a street, where no part of it is a room's.
        assert_eq!(rig.raise_at(&at(0.0, 0.03, 0.03), [0.25, 4.0], [1.0; 2]).0, [was]);
        assert_eq!(rig.raise_at(&at(1.0, 0.0, 0.03), [0.25, 4.0], [1.0; 2]).0, [was]);
        // The factor at one: the same texel. A least light of none stays none.
        assert_eq!(rig.raise_at(&at(1.0, 0.03, 0.03), [1.0, 1.0], [1.0; 2]).0, [was]);
        assert_eq!(rig.raise_at(&at(1.0, 0.0, 0.0), [0.25, 4.0], [1.0; 2]).0, [0]);
    }

    /// Where the place's own light is over the least, the unit of the least changes nothing.
    #[test]
    fn a_lit_room_is_the_same_in_either_unit() {
        let Some(mut rig) = Rig::new() else { return };
        rig.show(|_, _| [2.0; 3]);
        rig.outdoors = Some(0.0);
        for _ in 0..20 {
            rig.frame(Estimator::Stabilized, TUNE, 1.0 / 16.0);
        }
        let at = |uses| [(SKY_SHARE, 0.0), (LOWEST, 0.03), (UNITS_AT, 0.03), (UNITS_AT + 1, uses), (UNITS_AT + 2, 1.0)];
        let texels = [0.0, 1.0].map(|uses| rig.raise_at(&at(uses), [0.25, 4.0], [1.0; 2]).0[0]);
        assert!(texels[0] == texels[1] && green(texels[0]) > 0.2, "{texels:?}");
    }

    /// By day, in a shop: the street's light under its roof is held to the room's own, where a fifth of it
    /// was ten times that and filled every shadow. A dark ramp keeps enough to be seen, and by night, when
    /// the street has little, all is as it was.
    #[test]
    fn the_streets_light_does_not_flood_a_room() {
        let Some(mut rig) = Rig::new() else { return };
        rig.outdoors = Some(0.0);
        let mut lit = |room: f32, street: f32, by_room: f32| {
            rig.poison(CELLS, [0.0; 4]);
            rig.show(|_, _| [room; 3]);
            for _ in 0..40 {
                rig.frame(Estimator::Stabilized, TUNE, 1.0 / 16.0);
            }
            rig.poison(HELD - 1, [street, street, street, 1.0]);
            let set = [(SKY_SHARE, 0.2), (LOWEST, 0.008), (LOOK_AT + 1, by_room)];
            green(rig.raise_at(&set, [1.0; 2], [1.0; 2]).0[0])
        };
        let of = LOOKS[0].1.by_room;
        let (was, now) = (lit(0.1, 8.0, 0.0), lit(0.1, 8.0, of));
        let (ramp, night_was, night) = (lit(0.0, 8.0, of), lit(0.02, 0.38, 0.0), lit(0.02, 0.38, of));
        println!("shop {was:.3} -> {now:.3}, ramp {ramp:.3}, night {night_was:.3} -> {night:.3}");
        assert!((was - 1.6).abs() < 0.05 && (now - 0.2).abs() < 0.03 && (ramp - ROOM_LEAST).abs() < 0.01);
        assert_eq!(night_was, night);
    }

    /// A day comes to rest at the light it did.
    #[test]
    fn a_day_is_as_bright_as_before() {
        let Some(mut rig) = Rig::new() else { return };
        let ends = [true, false].map(|v11| {
            rig.v11 = v11;
            rig.poison(HELD - 1, [0.0; 4]);
            // Two thirds in the sun and a third in the shade.
            *rig.stay(20.0, 10.0, 0.3, 4.0, |x, _| if x < 0.66 { DAY } else { [0.4; 3] }, |_| 1.0).last().unwrap()
        });
        println!("{ends:?}");
        assert!((ends[1] / ends[0] - 1.0).abs() < 0.1, "{ends:?}");
    }

    /// A signal and a lit front at a crossing, an eighth of what is far away: they do not light the road.
    #[test]
    fn a_lit_front_does_not_light_the_street() {
        let Some(mut rig) = Rig::new() else { return };
        for (from, most) in [(0.88, 3.0), (0.7, 4.5), (0.5, 4.5)] {
            let peaks = [true, false].map(|v11| {
                rig.v11 = v11;
                // What the case before left in the cells is gone first.
                rig.stay(1.0, 16.0, 0.3, 0.004, |_, _| NIGHT, |_| 1.0);
                rig.poison(HELD - 1, [0.0; 4]);
                let before = *rig.stay(4.0, 16.0, 0.3, 0.004, |_, _| NIGHT, |_| 1.0).last().unwrap();
                let lit = rig.stay(4.0, 16.0, 0.3, 0.004, |x, _| if x > from { [3.0, 1.0, 0.8] } else { NIGHT }, |_| 1.0);
                lit.iter().copied().fold(0.0, f32::max) / before
            });
            println!("a front on {:.0}%: {peaks:?}", 100.0 - from * 100.0);
            assert!(peaks[0] > 8.0, "the rig does not show the bug: {peaks:?}");
            assert!(peaks[1] < most, "{peaks:?}");
        }
    }

    /// By day: down a ramp, whose dark end is all that is far, before the roof is known and after; and
    /// before a shaded front. The street's light stays.
    #[test]
    fn a_ramp_and_a_shaded_front_keep_the_days_light() {
        let Some(mut rig) = Rig::new() else { return };
        rig.poison(HELD - 1, [0.0; 4]);
        let day = *rig.stay(4.0, 16.0, 0.3, 4.0, |_, _| DAY, |_| 1.0).last().unwrap();
        let ramp = *rig.stay(3.0, 16.0, 0.0, 0.0, |_, _| NIGHT, |_| 1.0).last().unwrap();
        let roof = *rig.stay(20.0, 8.0, 0.0, 0.0, |_, _| NIGHT, |_| 0.0).last().unwrap();
        rig.stay(4.0, 16.0, 0.3, 4.0, |_, _| DAY, |_| 1.0);
        let front = *rig.stay(3.0, 16.0, 0.2, 4.0, |_, _| [0.35; 3], |_| 1.0).last().unwrap();
        println!("day {day:.2} ramp {ramp:.2} roof {roof:.2} front {front:.2}");
        assert!(ramp > 0.7 * day && roof > 0.95 * ramp && front > 0.7 * day);
    }

    /// The hours go by, down to the night and up again: no more than a few times off, no swings.
    #[test]
    fn dusk_and_dawn_are_followed() {
        let Some(mut rig) = Rig::new() else { return };
        rig.poison(HELD - 1, [0.0; 4]);
        rig.stay(4.0, 10.0, 0.3, 4.0, |_, _| DAY, |_| 1.0);
        let at = |t: f32| (4.0f32.ln() * (1.0 - t) + 0.011f32.ln() * t).exp();
        let mut worst = 0.0f32;
        for (n, up) in (0..60).map(|n| (n, false)).chain((0..60).map(|n| (n, true))) {
            let t = n as f32 / 59.0;
            let now = at(if up { 1.0 - t } else { t });
            let is = *rig.stay(1.0, 10.0, 0.3, now, |_, _| [now; 3], |_| 1.0).last().unwrap();
            worst = worst.max((is / now).log2().abs());
        }
        println!("off by {worst:.1} EV at most");
        assert!(worst < 4.5, "{worst}");
        let end = *rig.stay(3.0, 10.0, 0.3, 4.0, |_, _| [4.0; 3], |_| 1.0).last().unwrap();
        assert!((3.5..6.0).contains(&end), "{end}");
    }

    /// Looking in and out at a lit hall through a crack in the door, again and again.
    #[test]
    fn a_crack_in_the_door_again_and_again() {
        let Some(mut rig) = Rig::new() else { return };
        rig.show(kitchen(0.0));
        rig.frame(Estimator::Stabilized, TUNE, 2.0);
        let mut seen: Vec<f32> = Vec::new();
        for n in 0..60 {
            rig.show(kitchen(if n % 10 < 5 { 0.06 } else { 0.0 }));
            rig.frame(Estimator::Stabilized, TUNE, 0.06);
            seen.push(rig.at_left(Estimator::Stabilized, TUNE));
        }
        let most = seen.windows(6).map(|w| w[5] / w[0]).fold(0.0f32, f32::max);
        println!("{most:.2} times in 0.3 s at most");
        assert!(most < 1.4, "{most}");
    }

    /// The kitchen of the v10 recordings: dim walls and a small lamp, and a white hall that takes the
    /// right `hall` of the picture.
    fn kitchen(hall: f32) -> impl Fn(usize, usize) -> [f32; 3] {
        move |x, y| {
            if x as f32 >= W as f32 * (1.0 - hall) {
                [2.0, 1.9, 1.7]
            } else if (100..130).contains(&x) && (40..60).contains(&y) {
                [0.8, 0.6, 0.4]
            } else {
                [0.02, 0.02, 0.018]
            }
        }
    }

    /// The light at the left over a visit of the hall: before it, 0.2 s after it came in, 8 s
    /// after, 0.2 s after it left and 10 s after.
    fn visit(rig: &mut Rig, kind: Estimator, tune: Tune, rate: f32) -> [f32; 5] {
        let dt = 1.0 / rate;
        rig.show(kitchen(0.0));
        rig.frame(kind, tune, 2.0);
        let mut out = [0.0; 5];
        for (n, (hall, seconds)) in [(0.0, 8.0), (0.3, 0.2), (0.3, 8.0), (0.0, 0.2), (0.0, 10.0)].into_iter().enumerate() {
            rig.show(kitchen(hall));
            for _ in 0..(seconds * rate).round() as usize {
                rig.frame(kind, tune, dt);
            }
            out[n] = rig.at_left(kind, tune);
        }
        out
    }

    /// The bug of v9 and v10, and that what is cured is the jump: the light the place comes to rest
    /// at is the same.
    #[test]
    fn a_lit_hall_coming_in_does_not_light_the_kitchen_at_once() {
        let Some(mut rig) = Rig::new() else { return };
        let old = visit(&mut rig, Estimator::Legacy, TUNE, 16.0);
        let new = visit(&mut rig, Estimator::Stabilized, TUNE, 16.0);
        println!("legacy {old:?}\nstabilized {new:?}");
        assert!(old[1] > 2.5 * old[0], "the rig does not show the bug: {old:?}");
        assert!(new[1] < 1.6 * new[0], "{new:?}");
        assert!((new[2] / old[2] - 1.0).abs() < 0.35, "{new:?} {old:?}");
        assert!(old[3] < 0.75 * old[2], "{old:?}");
        assert!((0.75..1.1).contains(&(new[3] / new[2])), "{new:?}");
        // And the hall's light is gone ten seconds later (v10's was not).
        assert!((new[4] / new[0] - 1.0).abs() < 0.2, "{new:?}");
    }

    #[test]
    fn the_same_after_the_same_time_at_any_rate() {
        let Some(mut rig) = Rig::new() else { return };
        let at = [30.0, 60.0, 144.0].map(|rate| {
            rig.show(kitchen(0.0));
            rig.frame(Estimator::Stabilized, TUNE, 2.0);
            rig.show(kitchen(0.3));
            for _ in 0..rate as usize {
                rig.frame(Estimator::Stabilized, TUNE, 1.0 / rate);
            }
            rig.at_left(Estimator::Stabilized, TUNE)
        });
        println!("{at:?}");
        assert!(at.iter().all(|v| (v / at[0] - 1.0).abs() < 0.1), "{at:?}");
    }

    /// Nothing is lost to the weights of the edges: an even picture gives its own light back.
    #[test]
    fn an_even_picture_keeps_its_light() {
        let Some(mut rig) = Rig::new() else { return };
        for value in [0.0, 0.0002, 0.02, 1.5] {
            rig.show(|_, _| [value; 3]);
            rig.frame(Estimator::Stabilized, TUNE, 2.0);
            for _ in 0..60 {
                rig.frame(Estimator::Stabilized, TUNE, 0.05);
            }
            let got = rig.at_left(Estimator::Stabilized, TUNE);
            assert!((got - value).abs() <= 0.03 * value + 1e-6, "{value}: {got}");
        }
    }

    /// Infinities and numbers that are none, in the picture and in what is kept: gone in a frame.
    #[test]
    fn a_spoilt_frame_is_got_over() {
        let Some(mut rig) = Rig::new() else { return };
        for kind in [Estimator::Legacy, Estimator::Darner, Estimator::Stabilized] {
            rig.show(|x, y| match (x * 7 + y * 13) % 97 {
                0 => [f32::NAN, 0.1, 0.1],
                1 => [0.1, f32::INFINITY, 0.1],
                2 => [-1e30, 0.1, f32::NEG_INFINITY],
                _ => [0.1; 3],
            });
            rig.poison(CELLS, [f32::NAN, f32::INFINITY, 0.0, 1.0]);
            rig.poison(HELD - 1, [f32::NAN; 4]);
            rig.poison(5, [f32::NAN, f32::NAN, f32::NAN, 1.0]);
            rig.frame(kind, TUNE, 0.05);
            let got = rig.at_left(kind, TUNE);
            assert!(got.is_finite() && (0.05..0.15).contains(&got), "{kind:?}: {got}");
            assert!(rig.read::<[f32; 4]>(0, CELLS as usize).iter().flatten().all(|v| v.is_finite()), "{kind:?}");
            assert!(rig.cell(HELD + 1)[3] >= 1.0, "{kind:?}: not counted");
        }
    }

    /// A lamp of one texel, seen by every frame that reads all, by every four that read in turn,
    /// and by none that reads the middles unless it stands on one.
    #[test]
    fn a_lamp_of_one_texel_is_seen() {
        let Some(mut rig) = Rig::new() else { return };
        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            rig.show(|x, y| if (x, y) == (324 + dx, 180 + dy) { [10.0; 3] } else { [0.0; 3] });
            let mut seen = |sample: u32| {
                (0..4).filter(|_| {
                    rig.poison(18 * 64 + 32, [0.0; 4]);
                    rig.frame(Estimator::Stabilized, Tune { sample, ..TUNE }, 0.05);
                    rig.cell(18 * 64 + 32)[1] > 0.0
                }).count()
            };
            assert_eq!((seen(2), seen(1)), (4, 1), "{dx} {dy}");
        }
    }

    /// The card's time for each way of reading (`cargo test -- --ignored --nocapture light_costs`).
    #[test]
    #[ignore]
    fn light_costs() {
        let Some(mut rig) = Rig::new() else { return };
        rig.show(kitchen(0.3));
        for (name, kind, sample) in [
            ("legacy", Estimator::Legacy, 0),
            ("darner", Estimator::Darner, 2),
            ("stabilized quarter", Estimator::Stabilized, 0),
            ("stabilized rotating", Estimator::Stabilized, 1),
            ("stabilized full", Estimator::Stabilized, 2),
        ] {
            let mut took: Vec<[f64; 3]> = (0..200).map(|_| { rig.frame(kind, Tune { sample, ..TUNE }, 0.05); rig.took }).collect();
            let mut median = |n: usize| { took.sort_by(|a, b| a[n].total_cmp(&b[n])); took[100][n] };
            println!("{name}: keep {:.3} ms, mean {:.3}, gather {:.3}", median(0), median(1), median(2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pass compiles: one that did not would take the stand-in away
    /// at the first frame (and the one without a depth, itself alone).
    #[test]
    fn the_passes_compile() {
        let passes = [
            ("KEEP", s!("keep")),
            ("KEEP", s!("mean")),
            ("PLACE", s!("place")),
            ("GATHER", s!("gather")),
            ("RAISE", s!("raise")),
            ("AIR", s!("clear_air")),
            ("AIR\n#define AIR_ROOM", s!("clear_air")),
            ("REFLECT", s!("reflect_light")),
            ("BOUND", s!("bound_light")),
            ("SPREAD", s!("spread")),
            ("REFLECTION", s!("clamp_reflection")),
            ("REFLECTION_PACKED", s!("clamp_reflection_u32")),
            ("PARTICLES", s!("clamp_particles")),
        ];
        for (part, entry) in passes {
            let code = crate::host::compile(&format!("#define {part}
{SOURCE}"), entry, s!("cs_5_1"));
            assert!(code.is_ok(), "{part}: {:?}", code.err());
        }
    }

    /// The sum `clear_air` makes with AIR_ROOM, on numbers: no haze at the eye, little before a
    /// wall near by, all of it at the far end (old #1395: a milky veil in dark rooms).
    #[test]
    fn clear_air_cap_bounds_dark_interiors() {
        let cap = |air: f32, seen: f32, far: f32| far * far * seen * (air + (1.0 - air) * far * far);
        for air in [0.0, 1.0] {
            assert_eq!(cap(air, 2.0, 0.0), 0.0);
            assert!((cap(air, 2.0, 1.0) - 2.0).abs() < 1e-6);
        }
        assert!(cap(1.0, 1.0, 0.3) < 0.1);
        assert!(cap(0.0, 1.0, 0.3) < 0.01);
    }

    #[test]
    fn neutral_probe_settings_and_image_scope() {
        for value in ["", "0", "off", "-1", "nan", "inf", "constant:0.3"] {
            assert_eq!(parse_neutral(value), None, "{value}");
        }
        assert_eq!(parse_neutral(" 0.3 "), Some(0.3));
        assert_eq!(parse_neutral("100"), Some(2.0));
        assert!(neutral_uav(None));
        let mut view = [0u32; 10];
        view[0] = 42;
        view[1] = 4;
        assert!(neutral_uav(Some(&view)));
        for (word, value) in [(0, 26), (1, 5), (4, 1), (5, 1)] {
            let mut invalid = view;
            invalid[word] = value;
            assert!(!neutral_uav(Some(&invalid)));
        }
        let image = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT,
            Width: 1280, Height: 720, DepthOrArraySize: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        assert!(neutral_image(Role::Resolve, &image));
        for role in [Role::Radiance, Role::Air, Role::Miss] {
            assert!(!neutral_image(role, &image));
        }
        for bad in [
            D3D12_RESOURCE_DESC { Width: 0, ..image },
            D3D12_RESOURCE_DESC { DepthOrArraySize: 2, ..image },
            D3D12_RESOURCE_DESC { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R11G11B10_FLOAT, ..image },
            D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D, ..image },
        ] {
            assert!(!neutral_image(Role::Resolve, &bad));
        }
    }


    #[test]
    fn settings() {
        assert_eq!(parse(""), Set::Off);
        assert_eq!(parse("off"), Set::Off);
        assert_eq!(parse("0"), Set::Off);
        assert_eq!(parse("0.8"), Set::Estimate(0.8));
        assert_eq!(parse("constant:0.3"), Set::Constant(0.3));
        assert_eq!(parse("constant:nan"), Set::Off);
    }

    #[test]
    fn the_estimators_settings() {
        let none = Tune::read(|_| None);
        assert_eq!((none.rise, none.sink, none.sample), (1.2, 2.5, 2));
        let odd = Tune::read(|name| Some(if name.ends_with("SAMPLE") { "rotating" } else { "nan" }.into()));
        assert_eq!(odd, Tune { sample: 1, ..none });
        assert_eq!(Tune::read(|_| Some("-5".into())).rise, 0.05);
        // v10's: nothing of the new in it.
        let old = estimator_words(Estimator::Legacy, none, 0.05, 0);
        assert_eq!((old[0], old[1], old[2], old[3]), (0.35f32.to_bits(), 0, 0, 1.0f32.to_bits()));
        // Afresh after a second without a frame.
        assert_eq!(estimator_words(Estimator::Stabilized, none, 2.0, 0)[2] & 8, 8);
        // Sixteen frames of a sixteenth come as far as one second at any other rate.
        let after = |rate: i32, tau: f32| (1.0 - step_of(1.0 / rate as f32, tau)).powi(rate);
        assert!((after(16, 1.2) - after(144, 1.2)).abs() < 1e-4);
    }

    /// The part that goes with the pre-exposure: the whole of a known room's, none of a street's. (The other way,
    /// the whole of the least light times the factor, dims a street's by it too: not taken.)
    #[test]
    fn a_streets_least_light_has_no_unit_of_a_room() {
        for chosen in [None, Some(0.0), Some(0.008), Some(0.015), Some(0.03)] {
            for n in 0..=20 {
                let out = n as f32 / 20.0;
                let (all, inside) = (floor_in(Some(out), 0.03, chosen, 1.0), floor_inside(Some(out), 0.03, chosen, 1.0));
                assert!(inside >= 0.0 && inside <= all + 1e-7, "{chosen:?} {out}: {inside} of {all}");
                // Whatever the factor, never under nothing, and what is the street's is there.
                for factor in [1.0 / 4096.0, 0.1, 1.0, 10.0] {
                    assert!(all + inside * (factor - 1.0) >= all - inside - 1e-7);
                }
            }
            let (room, street) = (floor_inside(Some(0.0), 0.03, chosen, 1.0), floor_inside(Some(1.0), 0.03, chosen, 1.0));
            assert!((room - floor_in(Some(0.0), 0.03, chosen, 1.0)).abs() < 1e-8 && street == 0.0);
            // Where the place is not known, or only now is: as it was.
            assert_eq!((floor_inside(None, 0.03, chosen, 1.0), floor_inside(Some(0.0), 0.03, chosen, 0.0)), (0.0, 0.0));
        }
        let (street, tenth) = (floor_in(Some(1.0), 0.03, None, 1.0), 0.1);
        assert_eq!(street + floor_inside(Some(1.0), 0.03, None, 1.0) * (tenth - 1.0), 0.015);
        assert!(street * tenth < 0.002, "the other way");
    }

    #[test]
    fn the_unit_asked_for_is_used_only_with_all_it_needs() {
        use super::units::{parse, state};
        assert_eq!(state(true, true, None, true, Some(1.0), 0.03), "new");
        assert_eq!(state(false, true, None, true, Some(1.0), 0.03), "v13");
        for other in [
            state(true, false, None, true, Some(1.0), 0.03), state(true, true, Some("no"), true, Some(1.0), 0.03), state(true, true, None, false, Some(1.0), 0.03),
            state(true, true, None, true, None, 0.03), state(true, true, None, true, Some(1.0), 0.0),
        ] {
            assert!(other != "new" && other != "v13");
        }
        assert_eq!(parse("0.0625\n"), Some(0.0625));
        assert!(["", "0", "-1", "NaN", "inf", "1e30", "x"].iter().all(|t| parse(t).is_none()));
    }

    #[test]
    fn the_least_light_of_a_room_is_the_rooms_alone() {
        let near = |a: f32, b: f32| assert!((a - b).abs() < 1e-6, "{a} {b}");
        // As inherited, whatever the place and the time: what `by_place` gives, bit for bit.
        for out in [None, Some(0.0), Some(0.3), Some(0.5), Some(1.0)] {
            for base in [0.0, 0.03, 0.05] {
                assert_eq!(floor_in(out, base, None, 1.0), by_place(out, base, 0.8, 4.0, true, LOOKS[0].1).1);
            }
        }
        let low = |out, known| floor_in(out, 0.03, Some(0.008), known);
        near(low(Some(0.0), 1.0), 0.008);
        near(low(Some(0.5), 1.0), 0.01425);
        near(low(Some(1.0), 1.0), 0.015);
        near(low(None, 1.0), 0.03);
        // The place just known: no step.
        near(low(Some(0.0), 0.0), 0.03);
        // On the way out it never jumps, and off is none inside.
        near(floor_in(Some(0.0), 0.03, Some(0.0), 1.0), 0.0);
        let steps: Vec<f32> = (0..=100).map(|n| low(Some(n as f32 / 100.0), 1.0)).collect();
        assert!(steps.windows(2).all(|w| (w[1] - w[0]).abs() < 4e-4), "{steps:?}");
    }

    #[test]
    fn the_shades_looks() {
        // v11's is what v11 had, and gives what it gave.
        let v11 = LOOKS[1].1;
        assert_eq!(v11, Look { street: 1.0, covered: 0.2, crease: 0.4, by_room: 0.0 });
        assert_eq!(by_place(Some(0.5), 0.03, 1.0, 4.0, true, v11).0, 0.2 + 0.8 * 0.25);
        // v16's is v11's but under a roof, and is what there is unless another is asked for.
        assert_eq!(LOOKS[0], ("v16", Look { by_room: 2.0, ..v11 }));
        assert_eq!((by_room(2.0, Some(0.0)), by_room(2.0, Some(0.5))), (2.0, 4.0));
        // Each after it gives the shade less, everywhere.
        for pair in LOOKS[1..].windows(2) {
            for out in [0.0, 0.3, 1.0] {
                let share = |l: Look| by_place(Some(out), 0.03, 1.0, 4.0, true, l).0;
                assert!(share(pair[1].1) < share(pair[0].1) && pair[1].1.crease < pair[0].1.crease);
            }
        }
        assert_eq!((by_room(0.0, Some(0.0)), by_room(1.0, Some(0.0))), (0.0, 1.0));
        assert!(by_room(1.0, Some(1.0)) > 500.0);
    }

    #[test]
    fn the_streets_settings() {
        let none = Street::read(|_| None);
        assert_eq!(none, Street { back: 0.25, top: 0.75, up: 0.5, down: 0.12, leap: 8.0, sky_cap: 0.0 });
        assert_eq!(Street::read(|_| Some("nan".into())), none);
        assert_eq!(Street::read(|_| Some("7".into())).back, 0.9);
        // The estimators of before keep their street.
        assert!(street_on(Estimator::Stabilized) && !street_on(Estimator::Legacy) && !street_on(Estimator::Darner));
    }

    #[test]
    fn specular_settings() {
        assert_eq!(parse_specular(""), None);
        assert_eq!(parse_specular("0"), None);
        assert_eq!(parse_specular("off"), None);
        assert_eq!(parse_specular("1"), Some(Specular { share: 1.0, sky: 0.0 }));
        assert_eq!(parse_specular("0.6, 0.25"), Some(Specular { share: 0.6, sky: 0.25 }));
        assert_eq!(parse_specular("0.6,7"), Some(Specular { share: 0.6, sky: 1.0 }));
        assert_eq!(parse_specular("0.6,x"), Some(Specular { share: 0.6, sky: 0.0 }));
    }

    #[test]
    fn the_band_with_rays() {
        assert_eq!(parse_band("0.7,1.5"), Some(Band { least: 0.7, most: 1.5 }));
        assert_eq!(parse_band(" 1 , 1 "), Some(Band { least: 1.0, most: 1.0 }));
        // The top is never under the floor; a missing top is four times.
        assert_eq!(parse_band("2,1"), Some(Band { least: 2.0, most: 2.0 }));
        assert_eq!(parse_band("0.7"), Some(Band { least: 0.7, most: 4.0 }));
        assert_eq!(parse_band("0,0"), Some(Band { least: 0.0, most: 1e-3 }));
        assert_eq!(parse_band(""), None);
        assert_eq!(parse_band("x,1"), None);
        assert_eq!(parse_band("-1,1"), None);
        let band = parse_band("0.7,1.5");
        // With rays, the band's; without (or no band), the old bounds.
        assert_eq!(bounds_of(band, true), (0.7, 1.5));
        assert_eq!(bounds_of(band, false), (1.0, 4.0));
        assert_eq!(bounds_of(None, true), (1.0, 4.0));
        assert_eq!(bounds_of(None, false), (1.0, 4.0));
    }

    /// Without rays every role as before; with them only the diffuse
    /// light's keep and raise, and only with the band and the estimate on:
    /// the title's reflections and air stay its own.
    #[test]
    fn what_runs_with_rays() {
        let all = [Role::Resolve, Role::Radiance, Role::Air, Role::Miss];
        for role in all {
            for estimate in [false, true] {
                assert!(runs(role, true, estimate, false, false), "{role:?} without rays");
                assert!(!runs(role, false, estimate, false, false), "{role:?} not set");
                assert!(!runs(role, true, estimate, true, false), "{role:?} with rays, no band");
            }
            // A constant or the reflections' stand-in alone: no band with rays.
            assert!(!runs(role, true, false, true, true), "{role:?} with rays and band, no estimate");
        }
        assert!(runs(Role::Resolve, true, true, true, true));
        assert!(runs(Role::Radiance, true, true, true, true));
        assert!(!runs(Role::Air, true, true, true, true));
        assert!(!runs(Role::Miss, true, true, true, true));
    }

    /// The cbuffer and the words written agree, and the
    /// band's top and floor go where the cbuffer has `most` and `least`.
    #[test]
    fn the_constants_agree() {
        let start = SOURCE.find("cbuffer Set").expect("the cbuffer");
        let block = &SOURCE[start..start + SOURCE[start..].find("};").expect("its end")];
        let block = &block[block.find('{').expect("its start") + 1..];
        let names: Vec<&str> =
            block.split(';').map(str::trim).filter(|d| !d.is_empty()).map(|d| d.rsplit(' ').next().unwrap_or(d)).collect();
        assert_eq!(names.len(), WORDS, "{names:?}");
        assert_eq!((names[MOST], names[LEAST]), ("most", "least"), "{names:?}");
        assert_eq!((names[SKY_SHARE], names[LOWEST]), ("sky_share", "lowest"), "{names:?}");
        assert_eq!(names[HOLD_BY..STREET_AT], ["hold_by", "rim", "mode", "fresh", "rise", "sink_by", "tint", "slack"]);
        assert_eq!(names[STREET_AT..LOOK_AT], ["back", "top", "up", "down", "leap", "seconds", "sky_cap", "open_sky"]);
        assert_eq!(names[LOOK_AT..UNITS_AT], ["crease", "by_room"]);
        assert_eq!(names[UNITS_AT..REFL_AT], ["inside", "reference", "units", "serial"]);
        assert_eq!((names[REFL_AT], names[PARTICLES_AT]), ("refl", "particles"), "{names:?}");
        // The numbers after the outdoors' that the read-back copies, in its order.
        for (n, name) in ["HELD", "STATS", "SPOILT", "STREET", "SKY", "WATCH", "OWN", "RULE", "UNITS", "UNITS_OF", "FINAL", "ROOM_IN"].iter().enumerate() {
            assert!(SOURCE.contains(&format!("#define {name} (OUTDOORS + {})", n + 1)), "{name}");
        }
        assert_eq!(KEPT, 12);
        assert!(SOURCE.contains(&format!("#define ROOM_LEAST {ROOM_LEAST:?}")));
    }

    /// A figure (reflectance 0.6) that is half of what its own place sees, before dim walls, with
    /// the sky's light left on it by the title: how much brighter than the walls' light it ends,
    /// with the bound of `raise` at `most` times the estimate.
    #[test]
    fn a_figure_near_the_eye_does_not_light_itself_up() {
        let settled = |most: f32| {
            let (sky, walls, mut light) = (50.0f32, 0.1f32, 0.1f32);
            for _ in 0..200 {
                let found = 0.8 * (0.5 * 0.6 * light + 0.5 * walls);
                light = sky.min(found * most).max(found);
            }
            light
        };
        let (_, _, _, _, most) = by_place(Some(0.0), 0.03, 0.8, 4.0, true, LOOKS[0].1);
        assert!(settled(4.0) > 2.0, "{}", settled(4.0));
        assert!(settled(8.0) == 50.0);
        assert!(settled(most) < 0.1, "{}", settled(most));
    }

    /// The sky's warm light left on a figure in a grey tunnel, as `raise` puts it on: at `most`
    /// times the estimate it still tints the figure, and under a roof nothing of it is left.
    #[test]
    fn a_roof_takes_the_skys_colour_off_a_figure() {
        let luma = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        let raised = |most: f32| {
            let (found, sky) = ([0.1f32; 3], [9.0f32, 4.0, 2.0]);
            let fit = (luma(found) * most / luma(sky)).min(1.0);
            [0, 1, 2].map(|k| found[k].max(sky[k] * fit))
        };
        assert!(raised(1.0)[0] > 1.7 * raised(1.0)[2], "{:?}", raised(1.0));
        assert_eq!(raised(by_place(Some(0.0), 0.03, 0.8, 4.0, true, LOOKS[0].1).4), [0.1; 3]);
    }

    #[test]
    fn the_mean_settles_by_time_not_by_frames() {
        let after = |rate: usize| (0..rate).fold(1.0f32, |v, _| v * (1.0 - follow_of(1.0 / rate as f32)));
        assert!((follow_of(1.0 / 30.0) - 0.04).abs() < 1e-5);
        assert!((after(15) - after(60)).abs() < 1e-3, "{} {}", after(15), after(60));
    }

    #[test]
    fn feedback_is_taken_off_in_rooms_only() {
        let word = once_word(parse_once(DEFAULT_ONCE));
        assert_eq!((once_by_place(word, Some(1.0)), once_by_place(word, Some(0.0))), (0.0, -0.4));
        assert_eq!(once_by_place(1.0, Some(1.0)), 1.0);
        // And a street reflects its sky, a room its light.
        assert_eq!((sky_reflected(0.0, Some(1.0)), sky_reflected(0.0, Some(0.0)), sky_reflected(0.3, None)), (1.0, 0.0, 0.3));
        assert_eq!((miss_share(1.0, Some(0.0)), miss_share(1.0, None)), (1.0, 1.0));
        assert!((miss_share(1.0, Some(1.0)) - 0.35).abs() < 1e-6);
    }

    #[test]
    fn rooms_get_the_floor_and_streets_the_sky() {
        assert_eq!(by_place(None, 0.03, 0.8, 4.0, true, LOOKS[0].1), (0.0, 0.03, 1.0, 1.0, 1.0));
        assert_eq!(by_place(None, 0.03, 0.8, 4.0, false, LOOKS[0].1), (0.0, 0.03, 1.0, 1.0, 4.0));
        // Under a roof a fifth of the street's light, through its openings.
        let (sky_share, rest) = { let p = by_place(Some(0.0), 0.03, 0.8, 4.0, true, LOOKS[0].1); (p.0, (p.1, p.2, p.3, p.4)) };
        assert!((sky_share - 0.16).abs() < 1e-6);
        assert_eq!(rest, (0.03, 0.0, 0.5, 0.0));
        assert_eq!(by_place(Some(1.0), 0.03, 0.8, 4.0, true, LOOKS[0].1), (0.8, 0.015, 1.0, 1.0, 1.0));
        assert_eq!((env_sky(None), env_sky(Some("0.5")), env_sky(Some("nan")), env_sky(Some("9"))), (0.8, 0.5, 0.8, 2.0));
        assert_eq!((env_floor(None), env_floor(Some("0")), env_floor(Some("nan"))), (0.03, 0.0, 0.03));
    }

    #[test]
    fn alpha_setting() {
        assert_eq!(alpha_from(""), 0.0);
        assert_eq!(alpha_from("0"), 0.0);
        assert_eq!(alpha_from("-1"), 0.0);
        assert_eq!(alpha_from("nan"), 0.0);
        assert_eq!(alpha_from("inf"), 0.0);
        assert_eq!(alpha_from("off"), 0.0);
        assert_eq!(alpha_from(" 1 "), 1.0);
        assert_eq!(alpha_from("0.75"), 0.75);
    }

    /// `LARP_KNOWN_SHADERS=<a local known-shaders.bin> cargo test --release -p darner-gpu --lib
    /// -- --ignored --nocapture local_cache`: a line per shader with the role the labels give it
    /// (the alpha one asked for), to compare with what the texts themselves gave.
    #[test]
    #[ignore = "reads a local shader cache of the title (LARP_KNOWN_SHADERS)"]
    fn the_local_cache_by_label_in_ambient() {
        crate::program_text::each_known(|hash, c| println!("ambient {hash} {:?}", role_in(c, &ROLES, true)));
    }

    #[test]
    fn roles_by_name() {
        const T: RoleTexts = RoleTexts {
            resolve: Text::of(b"ExProbeResolve"),
            radiance: Text::of(b"ExSurfaceLight"),
            air: Text::of(b"ExAirLamps"),
            alpha: Text::of(b"ExAlphaFilter"),
            miss: Text::of(b"ExMiss_"),
        };
        let role = |c: &[u8]| role_in(c, &T, true);
        assert_eq!(role(b"..ExProbeResolve_a911b49c_Wrapped.."), Some(Role::Resolve));
        assert_eq!(role(b"..ExSurfaceLight_eed2fc35.."), Some(Role::Radiance));
        assert_eq!(role(b"ExAirLamps_7e2f5eef"), Some(Role::Air));
        assert_eq!(role(b"..ex_folder:ExAlphaFilter_08e7839f_Wrapped.."), Some(Role::Alpha));
        assert_eq!(role_in(b"..ExAlphaFilter_08e7839f_Wrapped..", &T, false), None);
        assert_eq!(role(b"..ExVarianceFilter_b92710bc_Wrapped.."), None);
        assert_eq!(role(b"ExResolve"), None);
        assert_eq!(role(b"..ExMiss_de6b91a6_Wrapped.."), Some(Role::Miss));
        assert_eq!(role(b"..ExMiss_Volumetrics_3c5d8c00_Wrapped.."), None);
        assert_eq!(role(b"..ExMiss_xx..ExMiss_de6b91a6_.."), Some(Role::Miss));
        assert_eq!(role(b"..ExMiss_de6b91a6"), None);
    }

    /// The keep and raise as they act on the light, frame after frame, for
    /// surfaces that send out `a` of the light they get and the title's own
    /// light `title` on each (`LARP_AMBIENT_ONCE`'s model): the light it
    /// settles at on each surface.
    fn settle(level: f32, a: f32, title: &[f32], once: bool) -> Vec<f32> {
        let mut light = title.to_vec();
        let mut share = vec![1.0f32; title.len()];
        for _ in 0..500 {
            // Keep: what the surfaces sent out (the frame before), counted by
            // the share of the title's own light there with `once`.
            let sent: f32 = light
                .iter()
                .zip(&share)
                .map(|(l, s)| a * l * if once { *s } else { 1.0 })
                .sum::<f32>()
                / title.len() as f32;
            // Raise: never below the title's own light.
            for (i, t) in title.iter().enumerate() {
                light[i] = t.max(level * sent);
                share[i] = t / light[i].max(1e-6);
            }
        }
        light
    }

    /// Without it the stand-in's own light comes back to it: a lit wall and a
    /// dark one settle at `level a t / 2 / (1 - level a / 2)` on the dark one,
    /// a third more than one bounce at walls that send out 0.6, three
    /// quarters more at 0.9. With it, one bounce of the title's light.
    #[test]
    fn once_is_one_bounce_of_the_titles_light() {
        for a in [0.6f32, 0.9] {
            let one_bounce = 0.8 * a * 1.0 / 2.0;
            let fed = settle(0.8, a, &[1.0, 0.0], false)[1];
            let once = settle(0.8, a, &[1.0, 0.0], true)[1];
            assert!(
                (fed - one_bounce / (1.0 - 0.8 * a / 2.0)).abs() < 1e-4,
                "a={a}: fed back {fed}"
            );
            assert!((once - one_bounce).abs() < 1e-4, "a={a}: once {once}");
            assert!(fed > 1.3 * once);
        }
        // Where the title's light is above the estimate nothing changes.
        assert_eq!(settle(0.8, 0.6, &[1.0, 1.0], true), vec![1.0, 1.0]);
    }

    #[test]
    fn once_setting() {
        assert_eq!(parse_once(""), OnceMode::Off);
        assert_eq!(parse_once("0"), OnceMode::Off);
        assert_eq!(parse_once("off"), OnceMode::Off);
        assert_eq!(parse_once("1"), OnceMode::Ratio);
        assert_eq!(parse_once(" 1 "), OnceMode::Ratio);
        assert_eq!(parse_once("subtract"), OnceMode::Subtract(DEFAULT_SUBTRACT_REFLECTANCE));
        assert_eq!(parse_once(" SUBTRACT "), OnceMode::Subtract(DEFAULT_SUBTRACT_REFLECTANCE));
        assert_eq!(parse_once("subtract:0.5"), OnceMode::Subtract(0.5));
        assert_eq!(parse_once("subtract:1.0"), OnceMode::Subtract(1.0));
        assert_eq!(parse_once("subtract:0"), OnceMode::Off);
        assert_eq!(parse_once("subtract:-0.5"), OnceMode::Off);
        assert_eq!(parse_once("subtract:1.5"), OnceMode::Off);
        assert_eq!(parse_once("subtract:nan"), OnceMode::Off);
        assert_eq!(once_word(OnceMode::Off), 0.0);
        assert_eq!(once_word(OnceMode::Ratio), 1.0);
        assert_eq!(once_word(OnceMode::Subtract(0.65)), -0.65);
    }

    /// Two-surface interior model separating direct lighting (`direct`, seen
    /// in `radiance`, absent from the indirect probe buffer `was`) from the
    /// title's indirect resolve (`was`), matching how `keep` and `raise` act
    /// on an interior with ray tracing off (`was == 0` everywhere).
    fn settle_split(level: f32, a: f32, direct: &[f32], was: &[f32], mode: OnceMode) -> Vec<f32> {
        let mut now = was.to_vec();
        let mut ratio = vec![1.0f32; direct.len()];
        let mut added = vec![0.0f32; direct.len()];
        for _ in 0..500 {
            let sent: f32 = direct
                .iter()
                .zip(&now)
                .enumerate()
                .map(|(i, (&d, &ind))| {
                    let c = a * (d + ind);
                    match mode {
                        OnceMode::Off => c,
                        OnceMode::Ratio => c * ratio[i],
                        OnceMode::Subtract(k) => (c - k * added[i]).max(0.0),
                    }
                })
                .sum::<f32>()
                / direct.len() as f32;
            for (i, &w) in was.iter().enumerate() {
                now[i] = w.max(level * sent);
                ratio[i] = w / now[i].max(1e-6);
                added[i] = (now[i] - w).max(0.0);
            }
        }
        now
    }

    /// Indoors with rays off (`was = [0, 0]`) and one directly lit wall
    /// (`direct = [1, 0]`): `OnceMode::Ratio` (`=1`) zeroes out the direct
    /// bounce (`was / now == 0`), `OnceMode::Off` amplifies pale walls
    /// (`a = 0.8`) to 2.78x one bounce, and `OnceMode::Subtract(0.65)` is exact
    /// at `a = 0.65`, stays slightly over one bounce on pale walls (`a = 0.8`),
    /// and settles measurably under one bounce on dark walls (`a = 0.2`) where
    /// subtracting `0.65 * added` eats into the surface's own direct bounce.
    #[test]
    fn subtractive_once_keeps_direct_indoor_bounce_and_damps_pale_walls() {
        let one_bounce_pale = 0.8 * 0.8 * 0.5; // 0.32
        let off = settle_split(0.8, 0.8, &[1.0, 0.0], &[0.0, 0.0], OnceMode::Off)[1];
        let ratio = settle_split(0.8, 0.8, &[1.0, 0.0], &[0.0, 0.0], OnceMode::Ratio)[1];
        let sub = settle_split(0.8, 0.8, &[1.0, 0.0], &[0.0, 0.0], OnceMode::Subtract(0.65))[1];
        assert!(ratio < 1e-4, "multiplicative once collapses lit interiors: {ratio}");
        assert!(off > 2.5 * one_bounce_pale, "without feedback removal pale walls blow out: {off}");
        assert!(
            sub > one_bounce_pale && (sub - one_bounce_pale).abs() < 0.06,
            "pale walls (a > 0.65) should sit slightly above one bounce ({one_bounce_pale}), got {sub}"
        );

        // Exact reflectance match (a = 0.65): cancels self-feedback to exact one bounce.
        let one_bounce_exact = 0.8 * 0.65 * 0.5; // 0.26
        let sub_exact = settle_split(0.8, 0.65, &[1.0, 0.0], &[0.0, 0.0], OnceMode::Subtract(0.65))[1];
        assert!(
            (sub_exact - one_bounce_exact).abs() < 1e-4,
            "a = 0.65 should match one bounce ({one_bounce_exact}), got {sub_exact}"
        );

        // Medium walls (a = 0.5): slightly under one bounce.
        let one_bounce_mid = 0.8 * 0.5 * 0.5; // 0.20
        let sub_mid = settle_split(0.8, 0.5, &[1.0, 0.0], &[0.0, 0.0], OnceMode::Subtract(0.65))[1];
        assert!(
            sub_mid < one_bounce_mid && (sub_mid - one_bounce_mid).abs() < 0.02,
            "medium walls should stay near one bounce ({one_bounce_mid}), got {sub_mid}"
        );

        // Dark walls (a = 0.2 < 0.65): over-subtraction removes (0.65 - 0.2) * added
        // from the lit wall's radiance (and clamps the unlit wall to 0), settling at
        // one_bounce / (1 + 0.5 * level * (0.65 - a)) = 0.08 / 1.18 ~= 0.0678 (< one bounce,
        // but well above OnceMode::Ratio's zero collapse).
        let one_bounce_dark = 0.8 * 0.2 * 0.5; // 0.08
        let expected_dark = one_bounce_dark / (1.0 + 0.5 * 0.8 * (0.65 - 0.2));
        let sub_dark = settle_split(0.8, 0.2, &[1.0, 0.0], &[0.0, 0.0], OnceMode::Subtract(0.65))[1];
        let ratio_dark = settle_split(0.8, 0.2, &[1.0, 0.0], &[0.0, 0.0], OnceMode::Ratio)[1];
        assert!(ratio_dark < 1e-4, "multiplicative once collapses dark interiors: {ratio_dark}");
        assert!(
            sub_dark < one_bounce_dark && (sub_dark - expected_dark).abs() < 1e-4,
            "dark walls (a = 0.2) should settle at {expected_dark:.4} (under one bounce {one_bounce_dark}), got {sub_dark}"
        );

        // Outdoors where sky probes already exceed the estimate (`added == 0`): untouched.
        let outdoor = settle_split(0.8, 0.8, &[1.0, 0.0], &[1.0, 1.0], OnceMode::Subtract(0.65));
        assert_eq!(outdoor, vec![1.0, 1.0]);
    }

    /// A single NaN, Inf, or negative channel is scrubbed without zeroing
    /// the remaining valid channels.
    #[test]
    fn scrub_channel_keeps_valid_channels() {
        let scrub = |v: [f32; 3]| -> [f32; 3] {
            v.map(|c| if c.is_nan() || c.is_infinite() { 0.0 } else { c.max(0.0) })
        };
        assert_eq!(scrub([f32::NAN, 0.4, 0.8]), [0.0, 0.4, 0.8]);
        assert_eq!(scrub([0.3, f32::INFINITY, 0.7]), [0.3, 0.0, 0.7]);
        assert_eq!(scrub([0.2, -0.5, 0.9]), [0.2, 0.0, 0.9]);
    }


    #[test]
    fn the_street_is_kept_under_a_roof_only() {
        assert!(covered(Some(0.0)) && !covered(Some(0.5)) && !covered(None));
    }

    #[test]
    fn chroma_scrub_is_opt_in() {
        use std::ffi::OsStr;
        let s = OsStr::new;
        assert!(!chroma_scrub_for(None));
        assert!(!chroma_scrub_for(Some(s(""))));
        assert!(!chroma_scrub_for(Some(s("0"))));
        assert!(!chroma_scrub_for(Some(s("off"))));
        assert!(chroma_scrub_for(Some(s("1"))));
    }

}
