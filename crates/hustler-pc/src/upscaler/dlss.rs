// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! NVIDIA's DLSS on what the engine hands over: super resolution, and DLAA where the engine draws the whole output. And Ray Reconstruction, which makes
//! the picture large too, and takes the noise out of what rays lit in it with what it gets to know of the surfaces besides.
//!
//! A feature (NVIDIA's name for one that is made) is for one size of the drawn picture and of the output. Making one takes a second or two. The engine
//! makes its upscaler anew far more often than those change (with every loading screen and cutscene), so ours stay until another size is wanted, or the
//! engine does it itself again. They go when the card is through with every list they were used in. One of each kind stays: a picture of whose surfaces
//! nothing is known is DLSS's, and nobody waits a second or two for that.
//!
//! What it is told is what larp's tells it (`crates/larp-gpu/src/dlss.rs` on `prior-base`, with what gamingwithhomie and ZerefDragnee1l found for it;
//! GPL-3.0-or-later).
use std::ffi::{CStr, c_void};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Resource};
use windows::core::Interface;

use super::described::{BRIGHT, FINDS_EXPOSURE, MOTION_OF_OUTPUT, MOTION_WITH_JITTER, NEAR_IS_ONE, Picture, Wanted};
use super::ngx::{Ngx, RAY_RECONSTRUCTION, SUPER_RESOLUTION, Words};
use crate::render::rr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Dlss,
    RayReconstruction,
}

impl Kind {
    fn other(self) -> Kind {
        match self {
            Kind::Dlss => Kind::RayReconstruction,
            Kind::RayReconstruction => Kind::Dlss,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Dlss => "DLSS",
            Kind::RayReconstruction => "Ray Reconstruction",
        }
    }
}

/// What a feature is made for: another is wanted when one of these is another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct For {
    kind: Kind,
    /// The largest picture it gets. (Ray Reconstruction wants every picture to be as large as that.)
    drawn: [u32; 2],
    output: [u32; 2],
    /// How the pictures are ([`flags`]).
    flags: i32,
}

impl For {
    /// `exposure`: the engine hands one over. (Else it has to find one itself.)
    pub(super) fn of(kind: Kind, wanted: &Wanted, picture: &Picture, exposure: bool) -> For {
        let drawn = match kind {
            Kind::Dlss => [0, 1].map(|n| wanted.drawn[n].max(picture.drawn[n])),
            Kind::RayReconstruction => picture.drawn,
        };
        let flags = match kind {
            Kind::Dlss => flags(wanted.how, exposure) & !left_out(kind, searches()),
            // (It takes no exposure, and never finds one itself: DLSS-RR guide, 3.7.)
            Kind::RayReconstruction => flags(wanted.how & !FINDS_EXPOSURE, true),
        };
        For { kind, drawn, output: picture.upscaled, flags }
    }
}

/// `NVSDK_NGX_DLSS_Feature_Flags`, of what the engine says of its pictures.
fn flags(how: u32, exposure: bool) -> i32 {
    let is = |what: u32| how & what != 0;
    [(is(BRIGHT), 0), (!is(MOTION_OF_OUTPUT), 1), (is(MOTION_WITH_JITTER), 2), (is(NEAR_IS_ONE), 3), (is(FINDS_EXPOSURE) || !exposure, 6)]
        .into_iter()
        .map(|(yes, bit)| i32::from(yes) << bit)
        .sum()
}

/// The bit of [`flags`] with which DLSS looks for the exposure itself.
const SEARCHES: i32 = 1 << 6;

/// What is not said to it though the engine says so. When DLSS looks for the exposure itself, the sun's shadows have dark squares near the player at the
/// whole size, and lit ones far away at a smaller one (seen on an RTX 4090, 12-24; gone without it). Why is not known.
/// Ray Reconstruction never does it.
fn left_out(kind: Kind, searches: bool) -> i32 {
    if kind == Kind::Dlss && !searches { SEARCHES } else { 0 }
}

/// `LARP_DLSS_AUTO_EXPOSURE=1`: DLSS looks for it all the same.
fn searches() -> bool {
    static SEARCHES: OnceLock<bool> = OnceLock::new();
    *SEARCHES.get_or_init(|| std::env::var("LARP_DLSS_AUTO_EXPOSURE").is_ok_and(|v| v.trim() == "1"))
}

/// `NVSDK_NGX_PerfQuality_Value` for how much of the output's width is drawn. (The drawn picture is whole squares of 16 pixels: a little off its mode's
/// part. "Ultra quality" some versions refuse: it is "quality" for them.)
fn quality(drawn: u32, output: u32) -> i32 {
    match drawn as f32 / output.max(1) as f32 {
        part if part >= 0.98 => 5,
        part if part >= 0.65 => 2,
        part if part >= 0.57 => 1,
        part if part >= 0.49 => 0,
        _ => 3,
    }
}

/// Which of NVIDIA's models: its letter's number (nought: the driver's choice). The usual ones are those larp uses for every mode: M of DLSS's, and F of
/// Ray Reconstruction's, the newest it has (there are D, E and F).
fn model(asked: Option<&str>, usual: u8) -> u32 {
    let number = |letter: u8| u32::from(letter - b'A') + 1;
    let Some(asked) = asked.map(str::trim).filter(|v| !v.is_empty()) else { return number(usual) };
    match (asked.parse(), asked.to_ascii_uppercase().as_bytes()) {
        (Ok(n), _) => n,
        (_, [letter @ b'A'..=b'O']) => number(*letter),
        (_, b"DEFAULT") => 0,
        _ => number(usual),
    }
}

/// Whether what it remembers of the pictures before is of the picture right before this one.
#[derive(Default)]
struct Memory {
    /// Of which of the engine's upscalers the last one was that it got, and the how manieth; none: that went wrong.
    last: Option<(u64, u64)>,
}

impl Memory {
    fn is_of_another(&self, now: (u64, u64)) -> bool {
        self.last != Some((now.0, now.1.wrapping_sub(1)))
    }

    fn got(&mut self, now: (u64, u64), well: bool) {
        self.last = well.then_some(now);
    }
}

struct Feature {
    made: usize,
    words: Words,
    made_for: For,
    memory: Memory,
    /// The camera of the picture it gets: it looks here for it when it is run.
    camera: Box<[[[f32; 4]; 4]; 2]>,
    /// When it was used last.
    used: Instant,
    /// Another was made after it.
    over: bool,
}

pub(super) struct Dlss {
    ngx: Ngx,
    /// Of each kind.
    models: [u32; 2],
    /// DLSS's where the engine draws the whole output (DLAA).
    whole: u32,
    features: Vec<Feature>,
    /// What could not be made, of each kind: not tried again with every picture.
    refused: [Option<For>; 2],
}

// SAFETY: the core's functions may be called on any thread, one at a time; whoever has this has it alone.
unsafe impl Send for Dlss {}

/// The API's objects of the pictures, in the card's memory (the exposure's may be missing).
#[derive(Clone, Copy)]
pub(super) struct Objects {
    pub(super) colour: *mut c_void,
    pub(super) depth: *mut c_void,
    pub(super) motion: *mut c_void,
    pub(super) exposure: *mut c_void,
    pub(super) reactive: *mut c_void,
    pub(super) transparency: *mut c_void,
    pub(super) output: *mut c_void,
}

/// All that Ray Reconstruction is told of the surfaces, by NVIDIA's names; those there are none of too, for it keeps what it was told last.
fn told(g: &rr::Guides) -> [(&'static CStr, *mut c_void); 11] {
    let raw = |r: Option<&ID3D12Resource>| r.map_or(std::ptr::null_mut(), Interface::as_raw);
    [
        (c"DLSS.Input.DiffuseAlbedo", raw(Some(&g.colours))),
        (c"DLSS.Input.SpecularAlbedo", raw(Some(&g.reflected))),
        // (With the roughness beside them.)
        (c"GBuffer.Normals", raw(Some(&g.normals))),
        (c"GBuffer.Roughness", raw(None)),
        // (Only if it has to work out the reflections' motion itself: DLSS-RR guide, 3.4.8 and 3.4.9.)
        (c"DLSSD.SpecularHitDistance", raw(g.hit.as_ref().filter(|_| g.specular_motion.is_none()))),
        (c"GBuffer.SpecularMvec", raw(g.specular_motion.as_ref())),
        (c"DLSSD.ResponsivityMask", raw(g.responsivity.as_ref())),
        (c"DLSSD.ScreenSpaceSubsurfaceScatteringGuide", raw(g.skin.as_ref())),
        (c"DLSS.DisocclusionMask", raw(None)),
        (c"GBuffer.Emissive", raw(None)),
        (c"DLSS.TransparencyLayer", raw(None)),
    ]
}

/// `LARP_PC_DLSS_RESET_RETIRE=0` disables immediate retirement of completed old NGX handles before creating a replacement.
fn reset_retire_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("LARP_PC_DLSS_RESET_RETIRE")
                .ok()
                .as_deref()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("0" | "off" | "false" | "no")
        )
    })
}

impl Dlss {
    pub(super) fn begin(device: &ID3D12Device, models: &Path) -> Result<Dlss, String> {
        let ngx = Ngx::begin(device, models)?;
        let asked = |name: &str, usual| model(std::env::var(name).ok().as_deref(), usual);
        // (M is made for smaller pictures; K is NVIDIA's for the whole size.)
        let whole = asked("LARP_DLSS_PRESET", b'K');
        Ok(Dlss { ngx, models: [asked("LARP_DLSS_PRESET", b'M'), asked("LARP_DLSS_RR_PRESET", b'F')], whole, features: Vec::new(), refused: [None; 2] })
    }

    /// Whether there is Ray Reconstruction besides DLSS, or why not.
    pub(super) fn reconstructs(&self) -> Result<(), String> {
        self.ngx.reconstructs.clone()
    }

    pub(super) fn line(&self) -> String {
        let [of_dlss, of_the_other] = self.models.map(|model| match model {
            0 => "the driver's choice".to_owned(),
            n @ 1..=26 => char::from(b'A' + (n - 1) as u8).to_string(),
            n => n.to_string(),
        });
        let besides = match &self.ngx.reconstructs {
            Ok(()) => format!("Ray Reconstruction too (model {of_the_other})"),
            Err(why) => why.clone(),
        };
        format!("DLSS is there ({}; model {of_dlss}). {besides}", self.ngx.line)
    }

    /// Makes the picture large in `list`, by Ray Reconstruction if there are `guides` to it. `number`: the engine's upscaler, and the how manieth picture
    /// of it. `Ok(true)`: with what was before in mind.
    ///
    /// # Safety
    /// `list` is open; the objects are pictures of at least the sizes that `picture` says, readable by shaders (the output: writable) at this place of
    /// the list, and stay until the card has run it.
    pub(super) unsafe fn run(&mut self, list: *mut c_void, wanted: &Wanted, picture: &Picture, objects: Objects, guides: Option<&rr::Guides>, number: (u64, u64)) -> Result<bool, String> {
        let kind = if guides.is_some() { Kind::RayReconstruction } else { Kind::Dlss };
        let made_for = For::of(kind, wanted, picture, !objects.exposure.is_null());
        let n = match self.features.iter().position(|f| f.made_for == made_for) {
            Some(n) => n,
            None if self.refused[kind as usize] == Some(made_for) => return Err(format!("{} cannot be made for these sizes", kind.name())),
            None => {
                // Retire already-finished stale NGX features before allocating a new resolution/mode
                // handle to avoid transient ~300 MiB VRAM spikes during live mode/res switches.
                if reset_retire_enabled() && crate::render::device().is_some_and(|d| unsafe { d.GetDeviceRemovedReason() }.is_ok()) {
                    self.tidy(|k| k == kind, crate::render::through);
                }
                // SAFETY: by contract.
                let made = unsafe { self.make(list, made_for) };
                self.refused[kind as usize] = made.is_err().then_some(made_for);
                self.features.push(made?);
                self.features.len() - 1
            }
        };
        let other = For::of(kind.other(), wanted, picture, !objects.exposure.is_null());
        for (i, f) in self.features.iter_mut().enumerate() {
            f.over = i != n && f.made_for != other;
        }
        let f = &mut self.features[n];
        let anew = picture.anew || f.memory.is_of_another(number);
        let picture = picture.sound();
        let w = f.words;
        w.resource(c"Color", objects.colour);
        w.resource(c"Output", objects.output);
        w.resource(c"Depth", objects.depth);
        w.resource(c"MotionVectors", objects.motion);
        w.resource(c"ExposureTexture", if guides.is_some() { std::ptr::null_mut() } else { objects.exposure });
        w.resource(c"DLSS.Input.Bias.Current.Color.Mask", objects.reactive);
        w.resource(c"TransparencyMask", objects.transparency);
        w.real(c"Jitter.Offset.X", picture.jitter[0]);
        w.real(c"Jitter.Offset.Y", picture.jitter[1]);
        w.real(c"MV.Scale.X", picture.motion_scale[0]);
        w.real(c"MV.Scale.Y", picture.motion_scale[1]);
        w.whole(c"Reset", anew.into());
        w.real(c"Sharpness", 0.0);
        w.number(c"DLSS.Render.Subrect.Dimensions.Width", picture.drawn[0]);
        w.number(c"DLSS.Render.Subrect.Dimensions.Height", picture.drawn[1]);
        w.real(c"DLSS.Pre.Exposure", picture.exposed);
        w.real(c"DLSS.Exposure.Scale", 1.0);
        w.real(c"FrameTimeDeltaInMsec", picture.milliseconds);
        if let Some(g) = guides {
            told(g).into_iter().for_each(|(name, of)| w.resource(name, of));
            let there = g.camera.map(|c| *f.camera = [c.world_to_view, c.view_to_clip]).is_some();
            for (name, matrix) in [(c"WorldToViewMatrix", &raw const f.camera[0]), (c"ViewToClipMatrix", &raw const f.camera[1])] {
                w.place(name, if there { matrix } else { std::ptr::null() });
            }
        }
        // SAFETY: by contract; a feature that is there, with its words.
        let result = unsafe { self.ngx.run(list, f.made, w) };
        f.memory.got(number, result.is_ok());
        // (After it was written into the list: that one was begun before.)
        f.used = Instant::now();
        result.map(|()| !anew).map_err(|e| format!("{} refused a picture ({e:#x})", kind.name()))
    }

    /// # Safety
    /// `list` is open.
    unsafe fn make(&self, list: *mut c_void, made_for: For) -> Result<Feature, String> {
        let For { kind, drawn, output, flags } = made_for;
        let words = self.ngx.words()?;
        let model = self.models[kind as usize];
        for (name, value) in [
            (c"CreationNodeMask", 1),
            (c"VisibilityNodeMask", 1),
            (c"Width", drawn[0]),
            (c"Height", drawn[1]),
            (c"OutWidth", output[0]),
            (c"OutHeight", output[1]),
        ] {
            words.number(name, value);
        }
        let what = match kind {
            Kind::Dlss => {
                words.number(c"DLSS.Hint.Render.Preset.DLAA", self.whole);
                for mode in [
                    c"DLSS.Hint.Render.Preset.UltraQuality",
                    c"DLSS.Hint.Render.Preset.Quality",
                    c"DLSS.Hint.Render.Preset.Balanced",
                    c"DLSS.Hint.Render.Preset.Performance",
                    c"DLSS.Hint.Render.Preset.UltraPerformance",
                ] {
                    words.number(mode, model);
                }
                SUPER_RESOLUTION
            }
            Kind::RayReconstruction => {
                for mode in [
                    c"RayReconstruction.Hint.Render.Preset.DLAA",
                    c"RayReconstruction.Hint.Render.Preset.UltraQuality",
                    c"RayReconstruction.Hint.Render.Preset.Quality",
                    c"RayReconstruction.Hint.Render.Preset.Balanced",
                    c"RayReconstruction.Hint.Render.Preset.Performance",
                    c"RayReconstruction.Hint.Render.Preset.UltraPerformance",
                ] {
                    words.number(mode, model);
                }
                // The noise is to go; the roughness is in the direction's alpha; depth is as the card wrote it.
                words.whole(c"DLSS.Denoise.Mode", 1);
                words.number(c"DLSS.Roughness.Mode", 1);
                words.number(c"DLSS.Use.HW.Depth", 1);
                RAY_RECONSTRUCTION
            }
        };
        let quality = quality(drawn[0], output[0]);
        words.whole(c"PerfQualityValue", quality);
        words.whole(c"DLSS.Feature.Create.Flags", flags);
        words.whole(c"DLSS.Enable.Output.Subrects", 0);
        words.whole(c"FreeMemOnReleaseFeature", 1);
        let began = Instant::now();
        // SAFETY: by contract.
        match unsafe { self.ngx.make(list, what, words) } {
            Ok(made) => {
                let [[w, h], [out_w, out_h]] = [drawn, output];
                tracing::info!("the upscaler: {} made in {} ms: {w}x{h} to {out_w}x{out_h} (mode {quality}, flags {flags:#x})", kind.name(), began.elapsed().as_millis());
                Ok(Feature { made, words, made_for, memory: Memory::default(), camera: Box::default(), used: Instant::now(), over: false })
            }
            Err(e) => {
                self.ngx.end(words);
                Err(format!("{} cannot be made for {drawn:?} to {output:?} ({e:#x})", kind.name()))
            }
        }
    }

    /// Lets go of those that are not used any more: `none` is of a kind for which that says so. `through`: whether the card is through with every list
    /// begun before a moment.
    pub(super) fn tidy(&mut self, none: impl Fn(Kind) -> bool, through: impl Fn(Instant) -> bool) {
        for n in (0..self.features.len()).rev() {
            if (self.features[n].over || none(self.features[n].made_for.kind)) && through(self.features[n].used) {
                let f = self.features.swap_remove(n);
                // SAFETY: the card is through with the lists it was in, and it is in no other: it is gone from here.
                unsafe { self.ngx.release(f.made) };
                self.ngx.end(f.words);
                tracing::debug!("the upscaler: {} for {:?} to {:?} given back", f.made_for.kind.name(), f.made_for.drawn, f.made_for.output);
            }
        }
        // (Wanted again, it is tried again.)
        for kind in [Kind::Dlss, Kind::RayReconstruction] {
            if none(kind) {
                self.refused[kind as usize] = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::described::tests::Written;
    use super::super::described::{Description, PICTURE};
    use super::*;

    #[test]
    fn dlss_is_told_what_the_engine_says_of_its_pictures() {
        // As the engine makes its own: bright colours, depth with the near at one, motion of the drawn picture without the jitter.
        assert_eq!(flags(BRIGHT | NEAR_IS_ONE, true), 1 | 1 << 1 | 1 << 3);
        assert_eq!(flags(MOTION_OF_OUTPUT | MOTION_WITH_JITTER, true), 1 << 2);
        // No exposure, or the engine wants it found.
        assert_eq!([flags(MOTION_OF_OUTPUT, false), flags(MOTION_OF_OUTPUT | FINDS_EXPOSURE, true)], [1 << 6; 2]);
    }

    #[test]
    fn a_part_of_the_output_is_its_mode() {
        let modes = [3840, 2960, 2560, 2224, 1920, 1280].map(|drawn| quality(drawn, 3840));
        assert_eq!(modes, [5, 2, 2, 1, 0, 3]);
    }

    #[test]
    fn dlss_does_not_look_for_the_exposure_itself() {
        let of = |kind, searches| flags(FINDS_EXPOSURE | NEAR_IS_ONE | BRIGHT, false) & !left_out(kind, searches);
        assert_eq!([of(Kind::Dlss, false), of(Kind::Dlss, true)], [0xb, 0x4b]);
    }

    #[test]
    fn a_model_is_a_letter_or_a_number() {
        assert_eq!([None, Some(""), Some("k"), Some(" 11 "), Some("default"), Some("Z!")].map(|asked| model(asked, b'M')), [13, 13, 11, 11, 0, 13]);
        assert_eq!([None, Some("d"), Some("0")].map(|asked| model(asked, b'F')), [6, 4, 0]);
    }

    #[test]
    fn a_feature_is_for_the_largest_picture_and_one_output() {
        let wanted = Wanted { how: BRIGHT, drawn: [1920, 1088], output: [3840, 2160] };
        let w = Written::new(PICTURE).with(0x178, [1280u32, 720, 3840, 2160]);
        // SAFETY: there for the test.
        let picture = Picture::of(unsafe { Description::at(w.at()) }.unwrap());
        let of = |kind, drawn, exposure| For::of(kind, &wanted, &Picture { drawn, ..picture }, exposure);
        let one = of(Kind::Dlss, [1280, 720], true);
        assert_eq!((one.drawn, one.output), ([1920, 1088], [3840, 2160]));
        // A smaller picture than before is no reason for another; a larger one than was said is. An exposure that is missing
        // is none either: DLSS does not look for one itself.
        assert_eq!(of(Kind::Dlss, [1920, 1088], true), one);
        assert_ne!(of(Kind::Dlss, [1920, 1104], true), one);
        assert_eq!(of(Kind::Dlss, [1280, 720], false), one);
        // Ray Reconstruction is for the one size.
        let other = of(Kind::RayReconstruction, [1280, 720], true);
        assert_eq!((other.drawn, other.output), ([1280, 720], [3840, 2160]));
        assert!(other != one && other != of(Kind::RayReconstruction, [1920, 1088], true));
        // It has no use for an exposure.
        assert_eq!(of(Kind::RayReconstruction, [1280, 720], false), other);
    }

    #[test]
    fn what_is_remembered_is_of_the_picture_before() {
        let mut m = Memory::default();
        // The first one, and then one after the other.
        assert!(m.is_of_another((1, 1)));
        m.got((1, 1), true);
        assert!(!m.is_of_another((1, 2)));
        m.got((1, 2), true);
        // One was missing in between.
        assert!(m.is_of_another((1, 4)));
        m.got((1, 4), true);
        // One went wrong.
        m.got((1, 5), false);
        assert!(m.is_of_another((1, 6)));
        m.got((1, 6), true);
        // The engine made its upscaler anew, and it counts from the start.
        assert!(m.is_of_another((2, 1)));
        m.got((2, 1), true);
        assert!(!m.is_of_another((2, 2)));
    }
}
