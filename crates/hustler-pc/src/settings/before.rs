// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Options of the layer that ran this game before that have no key here. Its players bring their `settings.ini` along,
//! and it writes every option it has into it. So a key of its is not a mistake of the player's: nothing is said of one at its default, one line
//! names all that are set and would do something, and of what is gone on purpose the log says nothing.
//!
//! Who makes one takes its key out of here.

/// There is nothing for them here yet.
pub(super) const LATER: &[&str] = &[
    "field_of_view",
    "f10_menu_style",
    "menu_opacity",
    "panel_opacity",
    "trainer_opacity",
    "trainer_scale",
    "language",
    "rr_preset",
    "live_drop_late",
    "live_tear_line",
    "antilag2",
    "vram_limit",
    "hdr_tonemap",
    "hdr_peak_nits",
    "hdr_game_nits",
    "hdr_vignette",
    "hdr_black_floor",
    "hdr_exposure",
    "hdr_highlights",
    "hdr_shadows",
    "hdr_contrast",
    "hdr_saturation",
    "hdr_highlight_saturation",
    "hdr_blowout",
    "hdr_hue_correction",
    "hdr_grade_strength",
    "hdr_white_clip",
    "hdr_gamma_correction",
    "hdr_hue_processor",
    "hdr_per_channel",
    "hdr_blowout_restoration",
    "hdr_saturation_correction",
    "hdr_grade_hue_correction",
    "hdr_dither",
    "texture_bias",
    "dlss_nr_intensity",
    "dlss_nr_structure",
    "dlss_nr_tone",
    "dlss_nr_skin",
    "dlss_nr_model",
    "dlss_nr_automask",
];

/// They are here under another name: `display_mode` in this file, `VehicleAutoCenter` in `bindings.ini`. `MOVE.cmd` writes them so.
pub(super) const RENAMED: &[(&str, &str)] = &[("borderless", "display_mode"), ("vehicle_camera", "VehicleAutoCenter in bindings.ini")];

/// Nothing is missing without them.
pub(super) const GONE: &[&str] = &[
    // (Says what `bindings.ini` decides, there and here.)
    "darner_mouse",
    // (Classic-only toggle; Native PC handles GPU_UPLOAD / NVAPI CVV automatically via `LARP_CVV`.)
    "nvapi_cvv",
    // (What its menu did at once to many options, each of which stands in the file by itself.)
    "quality_preset",
    "rt_preset",
];

/// What the player should know of a key that is no option here.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Says {
    /// It is the earlier program's, and there is nothing to say.
    Nothing,
    /// It is set, and does nothing here yet.
    NotYet,
    /// It is set, and has this name here.
    Renamed(&'static str),
    /// Nobody knows it.
    Unknown,
}

pub(super) fn says(key: &str, value: &str) -> Says {
    let renamed = RENAMED.iter().find(|(old, _)| *old == key);
    if GONE.contains(&key) || renamed.is_some() && value.eq_ignore_ascii_case("default") {
        Says::Nothing
    } else if let Some((_, name)) = renamed {
        Says::Renamed(name)
    } else if !LATER.contains(&key) {
        Says::Unknown
    } else if value.eq_ignore_ascii_case("default") {
        Says::Nothing
    } else {
        Says::NotYet
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_game::settings::SETTINGS;

    #[test]
    fn a_key_is_an_option_here_or_the_earlier_programs() {
        let all = || LATER.iter().chain(GONE).copied().chain(RENAMED.iter().map(|r| r.0));
        for key in all() {
            assert!(!SETTINGS.iter().any(|s| s.key == key), "{key} is an option by now");
            assert_eq!(all().filter(|k| *k == key).count(), 1, "{key} stands there twice");
        }
    }
}
