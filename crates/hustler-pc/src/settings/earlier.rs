// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! `settings.ini` of the program before this one (Scarlett's branch `prior-base`), as one of ours (job RB.MIGRATE; own work).
//!
//! The keys are the same, so the file stays as it is but for lines whose value has no meaning here: they get the nearest there is, with the old one
//! behind it. What has another name here gets that name. What nothing here does yet stays, for the day something does.
//! (`docs/dev/settings-from-prior-base.md`, "Values")

use larp_game::settings::{SETTINGS, Setting, size_of, title_lists};

use super::{before, choice, file, listed};

/// Words of its, and what says the same here, or comes nearest.
const WORDS: &[(&str, &str, &str)] = &[
    ("first_person_fov", "game", "default"),
    ("upscaler", "dlss-rr", "dlss"),
    ("frame_generation", "5x", "4x"),
    ("frame_generation", "6x", "4x"),
    ("frame_generator", "skodar", "dlss"),
    ("frame_generator", "mvfg", "default"),
    ("bvh_quality", "ultra+", "ultra"),
    // (Neither waits for the screen.)
    ("live_vsync", "latent sync", "off"),
];

/// Options that stood in the launcher's `options.ini`, on without a line, and stand in `settings.ini` here.
const FROM_OPTIONS: &[&str] = &["depth_of_field", "aim_vignette"];

/// What becomes of the two files.
#[derive(Default)]
pub(crate) struct Carried {
    /// The new `settings.ini`, if there is anything for one.
    pub(crate) text: Option<String>,
    /// What the player should know of it.
    pub(crate) said: Vec<String>,
    /// `vehicle_camera`, which `bindings.ini` has here.
    pub(crate) camera: Option<String>,
    /// `prompts`, the same.
    pub(crate) prompts: Option<String>,
}

pub(crate) fn carry_over(settings: Option<&str>, options: Option<&str>) -> Carried {
    let mut out = Carried::default();
    let mut file = file::File::parse(&settings.map_or_else(file::default_text, str::to_owned));
    let mut also: Vec<(&str, &str)> = Vec::new();
    let entries: Vec<_> = file.entries().map(|e| (e.line, e.key.to_owned(), e.value.to_owned())).collect();
    // (Of a key that stands there twice the last line counts.)
    let of = |key: &str| entries.iter().rfind(|(_, k, _)| k == key).map(|(.., value)| value.as_str()).filter(|v| !v.eq_ignore_ascii_case("default"));
    for (line, key, value) in &entries {
        if let Some(def) = SETTINGS.iter().find(|s| s.key == key) {
            if let Some(pick) = choice(def, value) {
                // (The line stays: one day it may have it.)
                if let Some((w, h)) = pick.filter(|_| def.at_launch()).map(|i| size_of(def.choices[i].value)).filter(|&(w, h)| !title_lists(w, h)) {
                    let (lw, lh) = listed(w, h);
                    out.said.push(format!("{key} = {value}: this version has no such picture. It makes one of {lw}x{lh}."));
                }
                continue;
            }
            let Some(new) = instead(def, value) else {
                out.said.push(format!("{key} = {value}: nothing here is called so. The line stays, and the usual value counts."));
                continue;
            };
            file.replace(*line, format!("{key} = {new} ; it was {value}"));
            if value.eq_ignore_ascii_case("dlss-rr") {
                also.push(("ray_reconstruction", "on"));
                out.said.push(format!("{key} = {value} is now {new} with ray_reconstruction = on, which is the same."));
            } else {
                out.said.push(format!("{key} = {value} is now {new}, the nearest there is."));
            }
        } else if let Some((_, name)) = before::RENAMED.iter().find(|(old, _)| old == key) {
            file.replace(*line, format!("; {key} = {value} ({name} here)"));
        }
    }
    match of("borderless").filter(|_| of("display_mode").is_none()) {
        Some(on) if on.eq_ignore_ascii_case("on") => also.push(("display_mode", "borderless")),
        Some(off) if off.eq_ignore_ascii_case("off") => also.push(("display_mode", "windowed")),
        _ => {}
    }
    out.camera = of("vehicle_camera").map(str::to_owned);
    let options = file::File::parse(options.unwrap_or_default());
    let option = |key: &str| options.entries().filter(|e| e.key.eq_ignore_ascii_case(key)).last().map(|e| e.value.to_owned());
    out.prompts = option("prompts");
    for key in FROM_OPTIONS {
        if of(key).is_none() && option(key).is_some_and(|v| v.eq_ignore_ascii_case("off")) {
            also.push((key, "off"));
        }
    }
    if settings.is_none() && also.is_empty() {
        return out;
    }
    for (key, value) in also {
        let def = SETTINGS.iter().find(|s| s.key == key).expect("an option of ours");
        file.set(key, value, def.page);
    }
    out.text = Some(file.text());
    out
}

/// What comes nearest to a value that is none here.
fn instead(def: &Setting, value: &str) -> Option<&'static str> {
    let word = WORDS.iter().find(|(key, word, _)| *key == def.key && word.eq_ignore_ascii_case(value)).map(|w| w.2);
    word.or_else(|| {
        let wanted = number(value)?;
        let all = def.choices.iter().filter_map(|c| Some((number(c.text)?, c.text)));
        // (Of two equally near the first: that is the smaller one.)
        all.min_by(|a, b| (a.0 - wanted).abs().total_cmp(&(b.0 - wanted).abs())).map(|(_, text)| text)
    })
}

fn number(text: &str) -> Option<f64> {
    let (text, whole) = text.strip_suffix('%').map_or((text, 1.0), |part| (part, 100.0));
    text.parse::<f64>().ok().filter(|n| n.is_finite()).map(|n| n / whole)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the file says of a key, as the game reads it.
    fn says(text: &str, key: &str) -> Option<String> {
        file::File::parse(text).entries().filter(|e| e.key == key).last().map(|e| e.value.to_owned())
    }

    #[test]
    fn a_value_that_is_none_here_becomes_the_nearest() {
        let old = "\u{feff}; mine\r\n[picture]\r\nlod_scale = 1.37\r\nfirst_person_fov = game\r\nupscaler = DLSS-RR\r\nframe_generation = 6x\r\nframe_generator = mvfg\r\n\
                   panel_scale = 1.4\r\nmotion_blur = nonsense\r\ngrass_lod = default\r\nhdr_exposure = 1.3\r\nmy_own = 1\r\n[untested]\r\nbvh_quality = ultra+\r\n\
                   live_vsync = latent sync\r\nframe_rate = auto\r\n";
        let new = carry_over(Some(old), None);
        let text = new.text.unwrap();
        for (key, value) in [
            ("lod_scale", "1.5"),
            ("first_person_fov", "default"),
            ("upscaler", "dlss"),
            ("ray_reconstruction", "on"),
            ("frame_generation", "6x"),
            ("frame_generator", "mvfg"),
            ("panel_scale", "150%"),
            ("bvh_quality", "ultra"),
            ("live_vsync", "off"),
            ("frame_rate", "auto"),
            // What is no option here stays as it is, and so does what is no value.
            ("hdr_exposure", "1.3"),
            ("my_own", "1"),
            ("grass_lod", "default"),
            ("motion_blur", "nonsense"),
        ] {
            assert_eq!(says(&text, key).as_deref(), Some(value), "{key}");
        }
        assert!(text.starts_with("\u{feff}; mine\r\n[picture]\r\nlod_scale = 1.5 ; it was 1.37\r\n"), "{text}");
        assert!(new.said.iter().any(|s| s == "upscaler = DLSS-RR is now dlss with ray_reconstruction = on, which is the same."), "{:?}", new.said);
        // Every option is understood now, but for the one that made no sense before either.
        let file = file::File::parse(&text);
        let wrong: Vec<_> = file.entries().filter(|e| SETTINGS.iter().any(|s| s.key == e.key && choice(s, e.value).is_none())).map(|e| e.key).collect();
        assert_eq!(wrong, ["motion_blur"]);
        // Once is enough: what is new does not change again.
        let again = carry_over(Some(&text), None);
        assert_eq!(again.text.as_deref(), Some(&*text));
    }

    #[test]
    fn what_has_another_name_here_gets_it() {
        let window = |old: &str| says(&carry_over(Some(old), None).text.unwrap(), "display_mode");
        assert_eq!(window("borderless = off\n").as_deref(), Some("windowed"));
        assert_eq!(window("borderless = on\n").as_deref(), Some("borderless"));
        assert_eq!(window("borderless = default\n"), None);
        assert_eq!(window("borderless = on\ndisplay_mode = windowed\n").as_deref(), Some("windowed"), "what is said here already counts");
        let new = carry_over(Some("borderless = off\nvehicle_camera = auto\n"), None);
        assert_eq!((says(new.text.as_ref().unwrap(), "borderless"), says(new.text.as_ref().unwrap(), "vehicle_camera")), (None, None));
        assert_eq!(new.camera.as_deref(), Some("auto"));
    }

    #[test]
    fn a_size_there_is_no_picture_of_is_said() {
        let said = |size: &str| {
            let new = carry_over(Some(&format!("resolution = {size}\n")), None);
            assert_eq!(says(&new.text.unwrap(), "resolution").as_deref(), Some(size));
            new.said
        };
        assert!(said("1920x1080").is_empty() && said("default").is_empty());
        assert_eq!(said("3440x1440"), ["resolution = 3440x1440: this version has no such picture. It makes one of 2560x1440."]);
    }

    #[test]
    fn two_options_of_the_launchers_stand_in_this_file_here() {
        let options = "; the launcher's\nprompts = xbox\ndepth_of_field = off ; blur\naim_vignette = on\n";
        let new = carry_over(None, Some(options));
        let text = new.text.unwrap();
        assert_eq!((says(&text, "depth_of_field").as_deref(), says(&text, "aim_vignette").as_deref()), (Some("off"), Some("default")));
        assert_eq!(new.prompts.as_deref(), Some("xbox"));
        // Nothing to write: no file, or the game would find one that says nothing.
        assert!(carry_over(None, Some("depth_of_field = on\n")).text.is_none());
        assert_eq!(says(&carry_over(Some("depth_of_field = on\n"), Some(options)).text.unwrap(), "depth_of_field").as_deref(), Some("on"));
    }
}
