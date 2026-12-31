// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What stands on the PC Config screen: its tabs, their sections and rows, in order. A new option needs one line here.
//!
//! A row names an option by its key in `settings.ini` ([`on`]), or one that is not made yet ([`later`]) with the job it waits for. Nothing has to be
//! changed here when that job is done under the same key: a row works as soon as the settings have the option and something here goes by it, and is
//! greyed until then. The jobs are those of the table of main's options (RB.SETTINGS, #165). What that table proposes to leave out has no row: greyed,
//! it would promise something nobody means to make.

/// A row of the screen.
#[derive(Clone, Copy, Debug)]
pub(super) struct Row {
    pub(super) key: &'static str,
    /// What the row says while the settings do not know the key.
    pub(super) label: &'static str,
    pub(super) about: &'static str,
    /// Who makes it, for as long as nothing here goes by it.
    pub(super) job: &'static str,
}

/// An option the settings know. `job`: for one that nothing goes by yet.
const fn on(key: &'static str, job: &'static str) -> Row {
    Row { key, label: "", about: "", job }
}

/// An option that is not made yet: the key it is expected under, and what it will be.
const fn later(key: &'static str, job: &'static str, label: &'static str, about: &'static str) -> Row {
    Row { key, label, about, job }
}

pub(super) struct Section {
    pub(super) title: &'static str,
    pub(super) rows: &'static [Row],
}

pub(super) struct Tab {
    pub(super) title: &'static str,
    pub(super) sections: &'static [Section],
    /// The settings of keyboard and mouse (`bindings.ini`) below them.
    pub(super) controls: bool,
}

const fn section(title: &'static str, rows: &'static [Row]) -> Section {
    Section { title, rows }
}

const fn tab(title: &'static str, sections: &'static [Section]) -> Tab {
    Tab { title, sections, controls: false }
}

pub(super) const TABS: &[Tab] = &[
    tab(
        "Display",
        &[
            section(
                "Screen",
                &[
                    on("display_mode", ""),
                    on("resolution", "RB.LAUNCHER"),
                    later("monitor", "RB.PACING", "Monitor", "The screen the game opens on."),
                    on("gamma", ""),
                    later("field_of_view", "RB.ENGINEFIX", "Field of view", "How wide the camera sees."),
                    on("first_person_fov", ""),
                ],
            ),
            section(
                "Frame rate",
                &[
                    on("frame_rate", ""),
                    later("live_vsync", "RB.PACING", "V-Sync", "Waits for the screen, so no picture is torn."),
                    later("frame_cap", "RB.PACING", "Shown frames cap", "The most frames a second that are shown, generated ones among them."),
                    on("reflex", "HR.FG"),
                ],
            ),
        ],
    ),
    // Short on purpose: what a player sees on their own screen, as other games ask for it. What else the tone mapper has stays at values that were
    // tried out; one row here may move several of them together.
    tab(
        "HDR",
        &[section(
            "HDR",
            &[
                on("hdr", "HR.HDR"),
                later("hdr_max_nits", "HR.HDR", "Peak brightness", "The brightest your screen can show. Raise it until the picture gets no brighter."),
                later("hdr_paper_white", "HR.HDR", "Paper white", "How bright ordinary white is, in the world and in the menus together."),
                later("hdr_shadows", "HR.HDR", "Shadows", "Shows more in the dark parts, or makes them deeper."),
                later("hdr_highlights", "HR.HDR", "Highlights", "Makes the sun, lamps and reflections stronger or softer."),
            ],
        )],
    ),
    tab(
        "Graphics",
        &[
            section(
                "Quality",
                &[
                    later("quality_preset", "RB.MENU", "Quality preset", "Sets every row of this tab at once."),
                    on("texture_quality", ""),
                    on("lighting_quality", ""),
                    on("volumetrics_quality", ""),
                    on("water_quality", ""),
                ],
            ),
            section(
                "Shadows",
                &[
                    on("directional_shadow_quality", ""),
                    on("local_shadow_quality", ""),
                    on("shadow_soft_shadows", ""),
                    later("sun_shadow_sharpness", "RB.ENGINEFIX", "Sun shadow sharpness", "How sharp the edges of the sun's shadows are."),
                ],
            ),
            section("Effects", &[on("motion_blur", ""), on("depth_of_field", ""), on("vignette", "")]),
        ],
    ),
    tab(
        "World",
        &[section("Distance and life", &[on("draw_scale", ""), on("crowd_density", ""), on("traffic_density", "")])],
    ),
    tab(
        "Upscaling",
        &[
            section(
                "Upscaler",
                &[
                    on("upscaler", "HR.DLSS"),
                    on("upscaler_mode", "HR.DLSS"),
                    on("upscaler_sharpening", "HR.DLSS"),
                    later("texture_bias", "RB.TEXBIAS", "Texture sharpness", "Sharper or softer textures while the picture is upscaled."),
                    on("taa", ""),
                ],
            ),
            section(
                "Frame generation",
                &[
                    on("frame_generation", "HR.FG"),
                    on("frame_generator", "HR.FG"),
                    later("fg_min_fps", "HR.FG", "Least frame rate for it", "Below this many frames a second none are generated."),
                    later("antilag2", "RB.ANTILAG", "AMD Anti-Lag 2", "Less delay between your hand and the picture, on AMD cards."),
                ],
            ),
        ],
    ),
    tab(
        "DLSS",
        &[
            section(
                "Models",
                &[
                    later("dlss_preset", "HR.DLSS", "DLSS model", "Which of NVIDIA's models upscales the picture."),
                    on("ray_reconstruction", "HR.RR"),
                    later("rr_preset", "HR.RR", "Ray Reconstruction model", "Which of NVIDIA's models cleans up ray tracing."),
                ],
            ),
        ],
    ),
    tab(
        "Ray Tracing",
        &[
            section(
                "Ray tracing",
                &[
                    later("rt_preset", "RB.MENU", "Ray tracing preset", "Sets every row of this tab at once."),
                    on("global_illumination_quality", ""),
                    on("reflection_quality", ""),
                    on("mirror_quality", ""),
                    on("bvh_quality", ""),
                ],
            ),
            section(
                "Ray-traced shadows",
                &[on("rt_directional_shadows", ""), on("rt_local_shadows", ""), on("rt_dynamic_shadows", ""), on("rt_lod_light_shadows", "")],
            ),
        ],
    ),
    Tab {
        title: "Controls",
        sections: &[section(
            "Mouse pointer",
            &[
                later("mouse_confine", "HR.INPUT", "Keep the pointer in the window", "The mouse does not leave the game for another screen."),
                later("pad_hides_cursor", "HR.INPUT", "Controller hides the pointer", "The pointer goes away while you use a controller."),
            ],
        )],
        controls: true,
    },
    tab(
        "DualSense",
        &[
            section(
                "Triggers",
                &[
                    later("ds_triggers", "RB.LAUNCHER", "Adaptive triggers", "The triggers push back, as on the PS5."),
                    later("ds_trigger_strength", "RB.LAUNCHER", "Trigger strength", "How hard the triggers push back."),
                    later("ds_speed_limiter", "HR.INPUT", "Speed limiter", "The trigger holds a car at the speed limit."),
                ],
            ),
            section(
                "Haptics and sound",
                &[
                    later("ds_haptics", "RB.LAUNCHER", "Haptics", "The controller shakes as finely as on the PS5."),
                    later("ds_haptics_gain", "RB.LAUNCHER", "Haptics strength", "How strongly it shakes."),
                    later("ds_speaker", "HR.INPUT", "Controller speaker", "Phone calls and more come out of the controller."),
                    later("ds_police_radio", "HR.INPUT", "Police radio", "The police are heard from the controller."),
                ],
            ),
            section(
                "Pad",
                &[
                    later("ds_lightbar", "RB.LAUNCHER", "Light bar", "The light shows what happens in the game."),
                    later("ds_touchpad", "RB.LAUNCHER", "Touchpad", "Swipes and presses of the touchpad do something."),
                ],
            ),
        ],
    ),
];
