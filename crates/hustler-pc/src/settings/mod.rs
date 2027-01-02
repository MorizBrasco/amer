// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What the player set (`docs/PC_SYSTEM.md`, "Settings"): `settings.ini` beside the saves, and what comes of it.
//!
//! An option is one of three kinds. Most are the engine's: fields of its own settings, for which the console's version has no menu. They go into
//! every block of settings the engine is about to make current ([`applying`]), so that already the first one has them. Some are ours, and who hears
//! of those stands in [`tell`]. The rest are options of the program that ran this game before: there is nothing for them here yet. They stay in the
//! file as they are, and the log names those that would change something. Some of its keys are no option here at all ([`before`]).
//!
//! The file is the player's: a key is only ever replaced in its line, when the player changes it here. An environment variable that says the same
//! wins over it.
mod before;
pub(crate) mod earlier;
mod file;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use larp_core::patience::Patience;
use larp_game::hooks::SettingsManager;
use larp_game::settings::{AUTO_RATE, BLOCK_SIZE, Kind, SETTINGS, ScreenEffect, Setting, TITLE_SIZES, Target, When, auto_frame_rate, size, size_of, title_lists};

use crate::engine::{self, upscaler::Who};
use crate::render::output::{self, Output};
use crate::render::streamline;

/// An option, and what the player wants of it.
struct Opt {
    def: &'static Setting,
    /// Which of its choices stands in the file; none: as the engine has it, or we.
    pick: Option<usize>,
    /// What an environment variable says.
    env: Option<f64>,
    /// The engine's own value, as its first settings have it.
    own: Option<f64>,
    /// Of the size of the picture: that of the main screen, which it has if nobody says another.
    screen: Option<f64>,
    /// What the player wanted when the engine's first settings were made, once they are: what counts from the next start stays at that.
    begun: Option<Option<f64>>,
}

impl Opt {
    fn value(&self) -> Option<f64> {
        self.env.or_else(|| self.pick.map(|i| self.def.choices[i].value))
    }

    /// The rate of frames is to be the screen's.
    fn by_screen(&self) -> bool {
        self.def.key == "frame_rate" && self.value() == Some(AUTO_RATE)
    }

    /// What of it goes into the engine's settings, on a screen that shows `refresh` pictures a second.
    fn given(&self, refresh: Option<u32>) -> Option<f64> {
        if self.by_screen() { Some(auto_frame_rate(refresh).into()) } else { self.value().or(self.screen) }
    }

    /// A value as the file would have it.
    fn text(&self, v: f64) -> String {
        match (self.def.choices.iter().find(|c| (c.value - v).abs() < 1e-4), self.def.target) {
            (Some(c), _) => c.text.into(),
            (None, Target::OutputSize { .. } | Target::WindowBuffers) => {
                let (w, h) = size_of(v);
                format!("{w}x{h}")
            }
            _ => format!("{}", (v * 1000.0).round() / 1000.0),
        }
    }
}

struct State {
    path: PathBuf,
    /// Why nothing of what stands in the file counts.
    unread: Option<String>,
    opts: Vec<Opt>,
    /// The size of the pictures the engine makes, once its first settings are current.
    output: Option<(u32, u32)>,
    /// What of the engine's own the player changed, and the engine has not heard of.
    changed: Vec<&'static str>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- The file and the environment ---------------------------------------------------------------------------------------------------------

/// The choice of `of` with this text, or with this number; `Some(None)`: `default`; none: it has no such choice.
fn choice(of: &Setting, text: &str) -> Option<Option<usize>> {
    let by_screen = matches!(of.target, Target::OutputSize { .. }) && text.eq_ignore_ascii_case("auto");
    if by_screen || text.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    let text = match of.target {
        Target::OutputSize { .. } if text.eq_ignore_ascii_case("1366x768") => "1360x768",
        Target::ColorFilter if text.eq_ignore_ascii_case("original") => "Off",
        Target::ColorFilter if text.eq_ignore_ascii_case("clean") => "Natural",
        Target::ColorFilter if text.eq_ignore_ascii_case("nextgen") || text.eq_ignore_ascii_case("next_gen") => "Next-Gen",
        _ => text,
    };
    let by_text = of.choices.iter().position(|c| c.text.eq_ignore_ascii_case(text));
    let by_number = || text.parse::<f64>().ok().and_then(|n| of.choices.iter().position(|c| (c.value - n).abs() < 1e-4));
    by_text.or_else(by_number).map(Some)
}

/// A part of the whole: "75%", "0.75".
fn part(text: &str, from: f64, to: f64) -> Option<f64> {
    let part = match text.strip_suffix('%') {
        Some(percent) => percent.trim().parse::<f64>().ok()? / 100.0,
        None => text.parse().ok()?,
    };
    (from..=to).contains(&part).then_some(part)
}

/// What the text of an option's environment variable means.
fn meant(of: &Setting, text: &str) -> Option<f64> {
    let text = text.trim();
    let word = text.to_ascii_lowercase();
    match of.target {
        Target::Field { .. } if word == "auto" => choice(of, text).flatten().map(|i| of.choices[i].value),
        // (Any rate, not only those of the menus.)
        Target::Field { .. } => text.parse::<u32>().ok().filter(|n| (1..=1000).contains(n)).map(f64::from),
        Target::DrawScale => part(text, 0.2, 1.5),
        Target::OutputSize { .. } if word == "auto" => crate::system::window::screen_size().map(|(w, h)| listed(w, h)).map(|(w, h)| size(w, h)),
        // (Any size of the table: the largest the engine has in it is taken.)
        Target::OutputSize { .. } => choice(of, &word).flatten().map(|i| of.choices[i].value),
        Target::CrowdDensity | Target::TrafficDensity => part(text, 0.0, 1.5),
        Target::YellowFilter => part(text, 0.0, 1.0),
        // (In hundredths, with or without the sign.)
        Target::SunShadowSharpness => text.trim_end_matches('%').trim().parse::<f64>().ok().map(|n| n / 100.0).filter(|n| (1.0..=20.0).contains(n)),
        Target::UpscalerScale => choice(of, text).flatten().map(|i| of.choices[i].value).or_else(|| part(text, 0.2, 1.0)),
        Target::DisplayMode => match word.as_str() {
            "windowed" | "window" | "0" => Some(0.0),
            "borderless" | "borderless-fullscreen" | "borderless_fullscreen" | "fullscreen" | "exclusive" | "1" => Some(1.0),
            _ => None,
        },
        // (Any size, not only those of the menu.)
        Target::WindowBuffers if word.contains('x') => {
            let (width, height) = word.split_once('x')?;
            let side = |text: &str| text.trim().parse::<u32>().ok().filter(|n| (1..=16384).contains(n));
            Some(size(side(width)?, side(height)?))
        }
        _ => match (choice(of, text).flatten(), word.as_str()) {
            (Some(i), _) => Some(of.choices[i].value),
            (None, "off" | "false" | "no") => Some(0.0),
            (None, "on" | "true" | "yes") => Some(1.0),
            _ => None,
        },
    }
}

fn environment(of: &Setting) -> Option<f64> {
    let name = of.env?;
    let text = std::env::var(name).ok()?;
    let value = meant(of, &text);
    if value.is_none() {
        tracing::warn!("settings: {name}={text} is nothing {} can be; the file counts", of.key);
    }
    value
}

/// The options as `file` has them. Of a key that stands there twice the last value counts that is one.
fn options(path: &Path, file: &file::File) -> Vec<Opt> {
    let screen = |def: &Setting| if def.at_launch() { meant(def, "auto") } else { None };
    let mut opts: Vec<_> = SETTINGS.iter().map(|def| Opt { def, pick: None, env: environment(def), own: None, screen: screen(def), begun: None }).collect();
    for line in file.strays() {
        tracing::warn!("settings: {} line {line}: no `key = value`", path.display());
    }
    for e in file.entries() {
        let at = format!("{} line {}", path.display(), e.line);
        let Some(o) = opts.iter_mut().find(|o| o.def.key == e.key) else {
            if before::says(e.key, e.value) == before::Says::Unknown {
                tracing::warn!("settings: {at}: nobody knows `{}`", e.key);
            }
            continue;
        };
        match choice(o.def, e.value) {
            Some(pick) => o.pick = pick,
            None => tracing::warn!("settings: {at}: {} is one of {}, not `{}`", e.key, file::values(o.def), e.value),
        }
    }
    opts
}

/// What `file` sets of the earlier program's options that there is nothing for here yet, as it has them.
fn not_yet(file: &file::File) -> Vec<String> {
    let set = file.entries().filter(|e| before::says(e.key, e.value) == before::Says::NotYet);
    set.map(|e| format!("{} = {}", e.key, e.value)).collect()
}

/// How long somebody else may have the file for himself.
const PATIENCE: Duration = Duration::from_secs(3);

fn read(path: &Path) -> std::io::Result<Option<String>> {
    match Patience::of(PATIENCE).with(|| larp_core::text::read(path)) {
        Ok(text) if text.contains('\0') => Err(std::io::Error::other("it has bytes that are no text")),
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Puts `text` in the place of the file, which still has to say `before` (nothing: there is none). Either all of it is there afterwards or nothing
/// has changed.
fn write(path: &Path, before: Option<&str>, text: &str) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let new = path.with_extension(format!("ini.{}.{}.new", std::process::id(), NEXT.fetch_add(1, Relaxed)));
    let mut file = std::fs::File::create_new(&new)?;
    let done = (|| {
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        Patience::of(PATIENCE).with(|| {
            if read(path)?.as_deref() != before {
                return Err(std::io::Error::other("somebody else changed it meanwhile"));
            }
            std::fs::rename(&new, path)
        })
    })();
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done
}

/// Writes what is chosen for one option into the file. One after the other, and each what is chosen by then: of two changes in quick succession the last
/// one stands there.
fn keep_chosen(path: &Path, of: &'static Setting) -> Result<(), String> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let pick = state().as_ref().and_then(|s| s.opts.iter().find(|o| o.def.key == of.key)?.pick);
    let kept = keep(path, of, pick.map_or("default", |i| of.choices[i].text));
    kept.map_err(|e| format!("it counts until the game ends; it is not kept: {e}"))
}

/// Writes a value for one option into the file, as it is by now.
fn keep(path: &Path, of: &Setting, value: &str) -> std::io::Result<()> {
    let before = read(path)?;
    let mut file = file::File::parse(&before.clone().unwrap_or_else(file::default_text));
    file.set(of.key, value, of.page);
    write(path, before.as_deref(), &file.text())
}

/// Reads the player's settings (a file with every option at its default is written if there is none) and tells everybody of ours. Once, before the
/// engine is changed.
pub fn load(path: PathBuf) {
    let mut unread = None;
    let text = match read(&path) {
        Ok(Some(text)) => text,
        Ok(None) => {
            let text = file::default_text();
            if let Err(e) = write(&path, None, &text) {
                tracing::warn!("settings: {} is not written: {e}", path.display());
            }
            text
        }
        Err(e) => {
            tracing::warn!("settings: {} is not read, everything is as if nothing were set: {e}", path.display());
            unread = Some(format!("settings.ini was not read, and nothing in it counts until the next start: {e}"));
            String::new()
        }
    };
    let file = file::File::parse(&text);
    let opts = options(&path, &file);
    let not_yet = not_yet(&file);
    if !not_yet.is_empty() {
        tracing::info!("settings: set for the program before this one, and nothing here does it yet: {}", not_yet.join(", "));
    }
    for e in file.entries() {
        if let before::Says::Renamed(name) = before::says(e.key, e.value) {
            tracing::warn!("settings: {} = {} does nothing: it is {name} here (MOVE.cmd carries it over)", e.key, e.value);
        }
    }
    let set = opts.iter().filter(|o| o.value().is_some());
    let (later, now): (Vec<_>, Vec<_>) = set.partition(|o| idle(o.def));
    let [now, later] = [now, later].map(|some| some.into_iter().filter_map(|o| Some((o.def.key, o.text(o.value()?)))).collect::<Vec<_>>());
    crate::session::settings(&path, &now, &later, opts.len());
    opts.iter().for_each(tell);
    *state() = Some(State { path, unread, opts, output: None, changed: Vec::new() });
}

/// What the player should know of the file.
pub(crate) fn trouble() -> Option<String> {
    state().as_ref()?.unread.clone()
}

// ---- What is ours -------------------------------------------------------------------------------------------------------------------------

/// Tells who has to know of an option that is not only a field of the engine's settings.
fn tell(o: &Opt) {
    let value = o.value();
    match o.def.target {
        // (The engine counts its time by the field; how long a frame really takes is the renderer's.)
        Target::Field { .. } if o.by_screen() => {
            let refresh = crate::system::window::refresh();
            let most = below(refresh);
            match refresh {
                Some(hz) => tracing::info!("settings: frame_rate = auto: the screen shows {hz} pictures a second, the game makes at most {most}"),
                None => tracing::warn!("settings: frame_rate = auto: nobody knows how many pictures a second the screen shows; at most {most}"),
            }
            crate::render::frames::limit(Some(most));
        }
        Target::Field { .. } if o.def.key == "frame_rate" => crate::render::frames::limit(value.map(|v| v.round() as u32)),
        Target::DisplayMode => crate::system::window::covers(value != Some(0.0)),
        Target::SunShadowSharpness => engine::sun_shadow::set(value),
        Target::WindowBuffers => output::want(buffers(value)),
        Target::VSync => crate::render::frames::wait_refreshes(value.map_or(0, |v| v as u32)),
        Target::TextureDetail => engine::leave_out_levels(value.unwrap_or(0.0) as u32),
        Target::FirstPerson => engine::first_person::set(value == Some(1.0)),
        Target::FirstPersonFov => engine::view_angle::set(value.map(|v| v as f32).filter(|&v| v > 0.0)),
        Target::CrowdDensity => engine::crowds::set_people(value.map(|v| v as f32)),
        Target::TrafficDensity => engine::crowds::set_cars(value.map(|v| v as f32)),
        Target::ScreenEffect(effect) => engine::effects::keep(effect, value.map_or(effect.by_default(), |v| v != 0.0)),
        Target::FrameGeneration => {
            streamline::generate(value);
            crate::render::between::configure(None, Some(value.map_or(0, |v| v.round().clamp(0.0, 5.0) as u32)));
        }
        Target::FrameGenerator => {
            crate::render::between::configure(value.map(|v| v.round().clamp(0.0, 4.0) as u32), None);
        }
        Target::Reflex => streamline::hold_back(value),
        Target::Upscaler => {
            let who = upscaler(value.or(usual_upscaler())).unwrap_or_else(|why| {
                tracing::warn!("settings: {} = {}: {why}", o.def.key, o.text(value.unwrap_or_default()));
                Who::Engine
            });
            engine::upscaler::wants(who);
        }
        Target::UpscalerScale => engine::upscaler::wants_part(value.map(|v| v as f32)),
        Target::RayReconstruction => crate::upscaler::wants_rays(value == Some(1.0)),
        Target::ColorFilter => crate::render::grade::set_preset(value.map_or(8, |v| v.round().clamp(0.0, 8.0) as u32)),
        Target::YellowFilter => engine::color_filter::set(value.map(|v| v as f32)),
        Target::FilterStrength => crate::render::grade::set_strength(value.unwrap_or(1.0)),
        Target::FilterBlackLevel => crate::render::grade::set_black_level(value.unwrap_or(0.0)),
        Target::FilterVibrance => crate::render::grade::set_vibrance(value.unwrap_or(0.0)),
        Target::FilterContrast => crate::render::grade::set_contrast(value.unwrap_or(0.0)),
        Target::FilterSharpen => crate::render::grade::set_sharpen(value.unwrap_or(0.0)),
        Target::Exposure => crate::render::grade::set_exposure(value.unwrap_or(0.0)),
        _ => {}
    }
}

/// How large the window's buffers are to be.
fn buffers(value: Option<f64>) -> Output {
    match value {
        None | Some(0.0) => Output::Picture,
        Some(1.0) => Output::Screen,
        Some(v) => Output::Given(size_of(v).into()),
    }
}

/// Who it is if the player says nothing: DLSS where whoever starts the program has its files (`LARP_PC_DLSS=1`), else the engine itself.
fn usual_upscaler() -> Option<f64> {
    std::env::var("LARP_PC_DLSS").is_ok_and(|v| v.trim() == "1").then_some(1.0)
}

/// Who the option for the upscaler means; an error: nobody yet.
fn upscaler(value: Option<f64>) -> Result<Who, &'static str> {
    match value.unwrap_or(0.0) as u32 {
        0 => Ok(Who::Engine),
        1 => Ok(Who::Dlss),
        _ => Err("it is not here yet"),
    }
}

/// So many frames a second are just below what the screen shows: a screen of variable refresh shows each when it is there, and none waits for the
/// screen. (`refresh - refresh * refresh / 3600`, as Reflex has it; the earlier layer's rule too.)
fn below(refresh: Option<u32>) -> u32 {
    refresh.map_or(60, |hz| hz - (hz * hz).div_ceil(3600).min(hz / 2))
}

/// The window is on a screen that shows another number of pictures a second than before.
pub(crate) fn screen_changed() {
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let Some(o) = s.opts.iter().find(|o| o.by_screen()) else { return };
    tell(o);
    // (Before its first settings the engine has none to change: those get it.)
    if s.output.is_some() {
        s.changed.push(o.def.key);
        CHANGED.store(true, Release);
    }
}

fn wanted(target: Target) -> Option<f64> {
    state().as_ref()?.opts.iter().find(|o| o.def.target == target)?.value()
}

/// Whether one of the engine's effects of the screen stays.
pub fn screen_effect_kept(effect: ScreenEffect) -> bool {
    wanted(Target::ScreenEffect(effect)).map_or(effect.by_default(), |v| v != 0.0)
}

/// The size of the picture the player gives.
pub(crate) fn given_size() -> Option<(u32, u32)> {
    let guard = state();
    guard.as_ref()?.opts.iter().find(|o| o.def.at_launch())?.value().map(size_of)
}

/// The size of the picture, the player's or else the main screen's: the engine has a list of them, and of another size the largest of those in it is taken, unless the
/// engine was changed for it ([`crate::wide`]).
pub fn output() -> Option<(u32, u32)> {
    let given = || state().as_ref()?.opts.iter().find(|o| o.def.at_launch())?.given(None);
    crate::wide::size().or_else(|| given().map(size_of).map(|(w, h)| listed(w, h)))
}

/// The largest size of the engine's list that has room in this one.
pub(crate) fn listed(w: u32, h: u32) -> (u32, u32) {
    let fits = TITLE_SIZES.iter().copied().filter(|&(lw, lh)| lw <= w && lh <= h);
    fits.max_by_key(|&(lw, lh)| u64::from(lw) * u64::from(lh)).unwrap_or((1280, 720))
}

/// Initial `(frame_generator, extra_frames)` read from `settings.ini` / env vars at startup.
/// `generator`: `1 = dlss`, `2 = fsr`, `3 = xess`, `4 = mvfg` (defaults to `1` when unset).
/// `extra_frames`: `0 = off`, `1 = 2x`, `2 = 3x`, `3 = 4x`, `4 = 5x`, `5 = 6x`.
pub(crate) fn initial_fg() -> Option<(u32, u32)> {
    let guard = state();
    let s = guard.as_ref()?;
    let extra = s.opts.iter().find(|o| o.def.target == Target::FrameGeneration)?.value().map_or(0, |v| v.round().clamp(0.0, 5.0) as u32);
    let gen_id = s
        .opts
        .iter()
        .find(|o| o.def.target == Target::FrameGenerator)
        .and_then(Opt::value)
        .map_or(1, |v| v.round().clamp(1.0, 4.0) as u32);
    Some((gen_id, extra))
}

/// Whether the figures of how the game runs are on the left side, and how large they are.
pub(crate) fn panel_left() -> bool {
    wanted(Target::PanelSide) == Some(0.0)
}

pub(crate) fn panel_scale() -> f32 {
    wanted(Target::PanelScale).map_or(1.0, |v| v.clamp(0.25, 4.0) as f32)
}

/// An option as a menu shows it.
pub(crate) struct Shown {
    pub(crate) def: &'static Setting,
    /// What it is if nothing is chosen, if that is known.
    pub(crate) usual: String,
    pub(crate) pick: Option<usize>,
    /// An environment variable says it: the value, and which.
    pub(crate) fixed: Option<(String, &'static str)>,
}

impl Shown {
    fn of(o: &Opt) -> Shown {
        let upscaler = || if usual_upscaler().is_some() { "dlss" } else { "off" };
        Shown {
            def: o.def,
            usual: (o.def.target == Target::Upscaler)
                .then(upscaler)
                .or(o.def.target.layer_default())
                .map(str::to_owned)
                .or_else(|| o.screen.or(o.own).map(|v| o.text(v)))
                .unwrap_or_default(),
            pick: o.pick,
            fixed: o.env.map(|v| (o.text(v), o.def.env.unwrap_or_default())),
        }
    }
}

/// All options that do something here.
pub(crate) fn shown() -> Vec<Shown> {
    let guard = state();
    let there = |o: &&Opt| !(o.def.ini_only() || idle(o.def));
    guard.iter().flat_map(|s| &s.opts).filter(there).map(Shown::of).collect()
}

/// The options of `keys` in their order, each with whether it does something here and can be chosen while the game runs; `None`: there is none.
pub(crate) fn named_shown(keys: &[&str]) -> Vec<Option<(Shown, bool)>> {
    let guard = state();
    let opts = guard.as_ref().map_or(&[][..], |s| &s.opts);
    let works = |o: &Opt| !(o.def.at_launch() || o.def.ini_only() || idle(o.def));
    keys.iter().map(|k| opts.iter().find(|o| o.def.key == *k).map(|o| (Shown::of(o), works(o)))).collect()
}

/// This program has nothing for it to change (yet).
fn idle(of: &Setting) -> bool {
    use Target::*;
    let later = [FrameWarp, Sharpening, Sharpener];
    // (The engine makes all its pictures anew for `scaling_mode`, in the sizes they had: its own upscaler has the say, see `crate::scale`.)
    later.contains(&of.target) || matches!(of.target, Hdr) || ["sync_interval", "scaling_mode"].contains(&of.key)
}

/// The player chooses for an option: one of its choices, or none. It counts at once where that is possible; the file keeps it. An error says why it
/// does not, or that it only counts until the game ends.
pub(crate) fn choose(key: &str, pick: Option<usize>) -> Result<(), String> {
    let (path, def) = take(key, pick)?;
    keep_chosen(&path, def)
}

/// An option gets another value until the game ends, as the file would name it. (For scenes.)
pub(crate) fn try_out(key: &str, value: &str) -> Result<(), String> {
    take(key, named(key, value)?).map(|_| ())
}

/// The choice of an option that the file would name so (none: its default).
pub(crate) fn named(key: &str, value: &str) -> Result<Option<usize>, String> {
    let pick = SETTINGS.iter().find(|def| def.key == key).and_then(|def| choice(def, value));
    pick.ok_or_else(|| format!("no setting is {key} = {value}"))
}

/// Several at once, which the engine hears of together: each change by itself could have it make its pictures anew. The options that were refused, and
/// why.
pub(crate) fn choose_together(changes: &[(&'static str, Option<usize>)]) -> Vec<(&'static str, String)> {
    let mut taken = Vec::new();
    let mut refused = Vec::new();
    // (Asked before anybody waits for the settings.)
    let can: Vec<_> = changes.iter().filter(|(key, pick)| can_be_had(key, *pick).map_err(|why| refused.push((*key, why))).is_ok()).copied().collect();
    {
        let mut guard = state();
        for (key, pick) in can {
            match guard.as_mut().ok_or("there are no settings".to_owned()).and_then(|s| put(s, key, pick)) {
                Ok(done) => taken.push(done),
                Err(why) => refused.push((key, why)),
            }
        }
        if guard.as_ref().is_some_and(|s| !s.changed.is_empty()) {
            CHANGED.store(true, Release);
        }
    }
    for (path, def) in taken {
        if let Err(why) = keep_chosen(&path, def) {
            refused.push((def.key, why));
        }
    }
    refused
}

/// An upscaler is chosen only if there is one, and Ray Reconstruction too. (They are looked for now, before anybody waits for the settings: that takes a
/// moment.)
fn can_be_had(key: &str, pick: Option<usize>) -> Result<(), String> {
    let Some(def) = SETTINGS.iter().find(|def| def.key == key) else { return Ok(()) };
    let Some(value) = pick.and_then(|i| def.choices.get(i)).map(|c| c.value) else { return Ok(()) };
    match def.target {
        Target::Upscaler => match upscaler(Some(value))? {
            Who::Engine => Ok(()),
            Who::Dlss => crate::upscaler::prepare(),
        },
        Target::RayReconstruction if value == 1.0 => crate::upscaler::prepare_rays(),
        _ => Ok(()),
    }
}

/// The choice counts, as far as that is possible at once. The file, and the option it is.
fn take(key: &str, pick: Option<usize>) -> Result<(PathBuf, &'static Setting), String> {
    can_be_had(key, pick)?;
    let mut guard = state();
    let s = guard.as_mut().ok_or("there are no settings")?;
    let taken = put(s, key, pick)?;
    if !s.changed.is_empty() {
        CHANGED.store(true, Release);
    }
    Ok(taken)
}

/// The choice stands among the options, and those of ours that go by it are told; the engine hears of it with [`CHANGED`].
fn put(s: &mut State, key: &str, pick: Option<usize>) -> Result<(PathBuf, &'static Setting), String> {
    let o = s.opts.iter_mut().find(|o| o.def.key == key).ok_or("nobody knows it")?;
    if let Some(by) = o.def.env.filter(|_| o.env.is_some()) {
        return Err(format!("{by} in the environment says it"));
    }
    if pick.is_some_and(|i| i >= o.def.choices.len()) {
        return Err("it has no such choice".into());
    }
    o.pick = pick;
    let def = o.def;
    tracing::info!("settings: {key} = {}", pick.map_or("default", |i| def.choices[i].text));
    tell(o);
    if def.target.in_block() && !matches!(def.when, When::Start(_)) {
        s.changed.push(def.key);
    }
    Ok((s.path.clone(), def))
}

/// The player looks through the eyes of the person played, or does not any more; the file keeps it.
pub fn change_first_person() {
    let on = !engine::first_person::on();
    engine::first_person::set(on);
    let path = state().as_mut().and_then(|s| {
        let o = s.opts.iter_mut().find(|o| o.def.target == Target::FirstPerson)?;
        o.pick = choice(o.def, if on { "on" } else { "off" }).flatten();
        Some((s.path.clone(), o.def))
    });
    let Some((path, def)) = path else { return };
    // (Whoever presses the key is the thread the game runs on, and a disk may take its time.)
    let written = move || match keep_chosen(&path, def) {
        Ok(()) => tracing::info!("settings: {} = {}", def.key, if on { "on" } else { "off" }),
        Err(why) => tracing::warn!("settings: {} = {}: {why}", def.key, if on { "on" } else { "off" }),
    };
    if let Err(e) = std::thread::Builder::new().name("pc-settings".into()).spawn(written) {
        tracing::warn!("settings: what was changed is not kept: {e}");
    }
}

// ---- The engine's own ---------------------------------------------------------------------------------------------------------------------

/// A block of the engine's settings.
#[derive(Clone, Copy)]
struct Block(*mut u8);

impl Block {
    /// # Safety
    /// It is a block of the engine's, which nobody else is at, and has a field of `kind` at `at`.
    unsafe fn get(self, at: usize, kind: Kind) -> f64 {
        // SAFETY: by contract.
        unsafe {
            let at = self.0.add(at);
            match kind {
                Kind::Bool => f64::from(at.read()),
                Kind::U32 => f64::from(at.cast::<u32>().read_unaligned()),
                Kind::I32 => f64::from(at.cast::<i32>().read_unaligned()),
                Kind::F32 => f64::from(at.cast::<f32>().read_unaligned()),
            }
        }
    }

    /// # Safety
    /// As for [`Self::get`].
    unsafe fn put(self, at: usize, kind: Kind, v: f64) {
        // SAFETY: by contract.
        unsafe {
            let at = self.0.add(at);
            match kind {
                Kind::Bool => at.write((v != 0.0).into()),
                Kind::U32 => at.cast::<u32>().write_unaligned(v as u32),
                Kind::I32 => at.cast::<i32>().write_unaligned(v as i32),
                Kind::F32 => at.cast::<f32>().write_unaligned(v as f32),
            }
        }
    }

    /// The value of an option; none: it is not one of the engine's.
    ///
    /// # Safety
    /// As for [`Self::get`]: the fields are those of the table.
    unsafe fn has(self, target: Target) -> Option<f64> {
        // SAFETY: by contract.
        unsafe {
            match target {
                Target::Field { at, kind } => Some(self.get(at, kind)),
                Target::OutputSize { width_at, height_at } => Some(size(self.get(width_at, Kind::U32) as u32, self.get(height_at, Kind::U32) as u32)),
                _ => None,
            }
        }
    }

    /// # Safety
    /// As for [`Self::has`].
    unsafe fn takes(self, target: Target, v: f64) {
        // SAFETY: by contract.
        unsafe {
            match target {
                Target::Field { at, kind } => self.put(at, kind, v),
                Target::OutputSize { width_at, height_at } => {
                    let (w, h) = size_of(v);
                    self.put(width_at, Kind::U32, w.into());
                    self.put(height_at, Kind::U32, h.into());
                }
                _ => {}
            }
        }
    }
}

/// What the option for how far things are drawn makes of the engine's own value of a field; none: it does not concern this one.
fn at_distance(key: &str, own: f64, scale: f64) -> Option<f64> {
    Some(match key {
        "lod_scale" if own > 0.0 => (own * scale).clamp(0.15, 4.0),
        "grass_lod" if own > 0.0 => (own * scale).clamp(0.1, 4.0),
        // (From which size on something is left out: it goes the other way, and only things closer than usual are.)
        "small_cull_threshold" if scale < 1.0 && own > 0.0 => (own / scale).min(4.0),
        "small_cull_threshold" if scale < 1.0 => ((1.0 - scale) * 2.5).clamp(0.0, 4.0),
        _ => return None,
    })
}

fn opt_in_flag(name: &str) -> bool {
    matches!(std::env::var(name).ok().as_deref().map(str::trim).map(str::to_ascii_lowercase).as_deref(), Some("1" | "on" | "true" | "yes"))
}

/// The engine is about to make these settings current: the player's go in. What there is to say, the first time.
///
/// # Safety
/// `block` is a block of the engine's settings, and nobody else is at it.
unsafe fn applying(s: &mut State, block: Block) -> Option<String> {
    let first = s.output.is_none();
    let refresh = crate::system::window::refresh();
    let scale = s.opts.iter().find(|o| o.def.target == Target::DrawScale).and_then(Opt::value);
    let alpha_trans_low = opt_in_flag("LARP_ALPHA_TRANS_LOW");
    let vol_raymarch_low = opt_in_flag("LARP_VOL_RAYMARCH_LOW");
    let guard_lod = engine::sceneguard::lod_multiplier();
    let mut ours = Vec::new();
    // SAFETY: by contract; the places of the fields are the table's.
    unsafe {
        for o in &mut s.opts {
            let Some(was) = block.has(o.def.target) else { continue };
            let own = *o.own.get_or_insert(was);
            let given = o.given(refresh);
            let begun = *o.begun.get_or_insert(given);
            let wanted = if matches!(o.def.when, When::Start(_)) { begun } else { given };
            let mut now = wanted.or_else(|| at_distance(o.def.key, own, scale?));
            if alpha_trans_low && o.def.key == "alpha_transmission" && now.is_none() {
                now = Some(0.0);
            }
            if o.def.key == "lod_scale" && guard_lod < 0.999 {
                let base_lod = now.unwrap_or(own);
                if base_lod > 0.0 {
                    now = Some((base_lod * guard_lod).clamp(engine::sceneguard::MIN_SAFE_LOD_SCALE, 4.0));
                }
            }
            if let Some(v) = now {
                block.takes(o.def.target, v);
                ours.push(format!("{} = {} (it had {})", o.def.key, o.text(v), o.text(was)));
            }
        }
        // Opt-in `LARP_VOL_RAYMARCH_LOW=1` (default OFF): matches Classic `+0x5E4` Tier 1 -> Tier 0.
        if vol_raymarch_low {
            let v_5e4 = (block.0.add(0x5E4) as *const u32).read_unaligned();
            if (1..=3).contains(&v_5e4) {
                (block.0.add(0x5E4) as *mut u32).write_unaligned(0u32);
                if first {
                    ours.push(format!("vol_raymarch_5e4 = 0 (it had {v_5e4})"));
                }
            }
        }
        // The size of the picture is settled once: the engine makes its pictures once.
        if let Some(o) = s.opts.iter().find(|o| o.def.at_launch()) {
            let (w, h) = size_of(block.has(o.def.target).unwrap_or_default());
            let (w, h) = *s.output.get_or_insert(crate::wide::size().unwrap_or(if title_lists(w, h) { (w, h) } else { listed(w, h) }));
            block.takes(o.def.target, size(w, h));
            interface(block, (w, h));
            ours.push(format!("the picture is {w}x{h}"));
        }
    }
    first.then(|| ours.join(", "))
}

/// The engine can draw its interface into a picture of its own over the other one. It is to have one of 3840x2160 unless the picture is as large
/// itself: the memory for both is measured for that ([`engine::budget`]).
///
/// # Safety
/// As for [`applying`].
unsafe fn interface(block: Block, output: (u32, u32)) {
    const OWN: usize = 0x638;
    const WIDTH: usize = 0x63C;
    const HEIGHT: usize = 0x640;
    // SAFETY: by contract; read in the engine's code.
    unsafe {
        if output == (3840, 2160) {
            block.put(OWN, Kind::Bool, 0.0);
        } else {
            block.put(OWN, Kind::Bool, 1.0);
            block.put(WIDTH, Kind::U32, 3840.0);
            block.put(HEIGHT, Kind::U32, 2160.0);
        }
    }
}

static BASE: OnceLock<usize> = OnceLock::new();
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

extern "system" fn apply(manager: usize, block: *mut u8, flag: u32) -> u64 {
    let told = state().as_mut().map(|s| {
        let given = crate::wide::size().is_some() || s.opts.iter().any(|o| o.def.at_launch() && o.given(None).is_some());
        // SAFETY: the engine's settings, which it is about to copy.
        let said = unsafe { applying(s, Block(block)) };
        (said, s.output.filter(|_| !given))
    });
    if let Some((Some(said), output)) = told {
        tracing::info!("settings: the engine's first ones: {said}");
        // (A size it kept itself is not known before.)
        if let (Some((w, h)), Some(&base)) = (output, BASE.get()) {
            // SAFETY: the program of this build, which makes its pictures after this.
            if let Err(why) = unsafe { engine::budget::fit(base, w, h) } {
                tracing::error!("{why}");
            }
        }
    }
    // SAFETY: the engine's function, with its own arguments.
    let res = unsafe {
        let original: extern "system" fn(usize, *mut u8, u32) -> u64 = std::mem::transmute(ORIGINAL.load(Relaxed));
        original(manager, block, flag)
    };
    engine::rt_tune::apply_runtime_clamps("settings_applied");
    res
}

/// Something waits for the engine to hear of it.
static CHANGED: AtomicBool = AtomicBool::new(false);
static ASKED: AtomicUsize = AtomicUsize::new(0);
/// So much memory of the card's may be in pictures the engine gave up for the change before when it hears of the next: a change may have it make
/// all of them anew, and there is not room for many sets of them.
pub(crate) const GIVEN_UP: u64 = 512 << 20;
/// What the option for how far things are drawn changes ([`at_distance`]).
const BY_DISTANCE: [&str; 3] = ["lod_scale", "grass_lod", "small_cull_threshold"];

/// Puts what the player changed into a copy of the engine's settings. What it was, for the log.
///
/// # Safety
/// As for [`applying`].
unsafe fn changing(s: &mut State, block: Block) -> String {
    let changed = std::mem::take(&mut s.changed);
    let farther = changed.contains(&"draw_scale");
    let scale = s.opts.iter().find(|o| o.def.target == Target::DrawScale).and_then(Opt::value);
    let guard_lod = engine::sceneguard::lod_multiplier();
    let refresh = crate::system::window::refresh();
    let mut given = Vec::new();
    for o in &s.opts {
        let key = o.def.key;
        let Some(own) = o.own.filter(|_| changed.contains(&key) || (farther && BY_DISTANCE.contains(&key))) else { continue };
        let mut v = o.given(refresh).or_else(|| at_distance(key, own, scale?)).unwrap_or(own);
        if key == "lod_scale" && guard_lod < 0.999 && v > 0.0 {
            v = (v * guard_lod).clamp(engine::sceneguard::MIN_SAFE_LOD_SCALE, 4.0);
        }
        // SAFETY: by contract.
        unsafe { block.takes(o.def.target, v) };
        given.push(format!("{key} = {}", o.text(v)));
    }
    given.join(", ")
}

/// The engine asks once a frame whether its settings want something done. What the player changed meanwhile goes to it then, the way its own menus
/// would change it: a copy of what is current with the new values in it, given to its function for that. It makes them current when it is time.
extern "system" fn asked(manager: usize) -> u64 {
    engine::rt_tune::apply_runtime_clamps("settings_asked");
    if engine::sceneguard::tick_frame() {
        if let Some(s) = state().as_mut() {
            if !s.changed.contains(&"lod_scale") {
                s.changed.push("lod_scale");
            }
            CHANGED.store(true, Release);
        }
    }
    if CHANGED.load(Acquire)
        && crate::render::pictures_given_up() < GIVEN_UP
        && let Some(m) = engine::places().ok().and_then(|places| places.settings.as_ref())
    {
        // SAFETY: the engine's keeper of its settings, on the thread that looks after them.
        unsafe { hand_over(manager, m) };
    }
    // SAFETY: the engine's function, with its own argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(ASKED.load(Relaxed)) };
    original(manager)
}

/// # Safety
/// `manager` is the engine's keeper of its settings, as `m` has it, and nobody else is at it.
unsafe fn hand_over(manager: usize, m: &SettingsManager) {
    // SAFETY: by contract.
    let waits = [m.pending_flag_at, m.restart_flag_at].iter().any(|at| unsafe { ((manager + at) as *const u8).read() } != 0);
    if waits {
        // (It is still at the change before: with the next frame, then.)
        return;
    }
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let block = copy.as_mut_ptr().cast::<u8>();
    let given = {
        let mut guard = state();
        let Some(s) = guard.as_mut() else { return };
        CHANGED.store(false, Relaxed);
        // SAFETY: as many bytes on both sides; the copy is ours alone.
        unsafe {
            std::ptr::copy_nonoverlapping((manager + m.current_at) as *const u8, block, BLOCK_SIZE);
            changing(s, Block(block))
        }
    };
    if given.is_empty() {
        return;
    }
    // SAFETY: the function in the keeper's own table; it copies the block.
    let took = unsafe {
        let table = (manager as *const usize).read();
        let take: extern "system" fn(usize, *const u8) -> u8 = std::mem::transmute(((table + m.set_slot) as *const usize).read());
        take(manager, block) & 1 != 0
    };
    tracing::info!("settings: the engine {}: {given}", if took { "changes" } else { "has already" });
}

/// Puts [`applying`] before the engine's own function that makes settings current, and [`asked`] before the one that says whether there are new ones.
///
/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet; [`load`] was called.
pub unsafe fn install(base: usize) -> Result<(), String> {
    let _ = BASE.set(base);
    let manager = engine::places()?.settings.as_ref().ok_or("the engine: its settings are not in the table for this build")?;
    let f = &manager.apply;
    // SAFETY: by contract; the bytes are compared.
    unsafe {
        if let Some((w, h)) = output() {
            engine::budget::fit(base, w, h)?;
        }
        let ours = [(f, apply as *const () as usize, &ORIGINAL), (&manager.needs_update, asked as *const () as usize, &ASKED)];
        for (f, ours, original) in ours {
            larp_loader::detour(base + f.rva, f.entry, f.rip_relative, ours, original).map_err(|e| format!("settings: the engine's at +{:#x}: {e}", f.rva))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use larp_game::settings::BLOCK_SIZE;

    use super::*;
    use std::os::windows::fs::OpenOptionsExt as _;

    fn opts(text: &str) -> Vec<Opt> {
        let mut all = options(Path::new("settings.ini"), &file::File::parse(text));
        // (Whoever runs the tests may have some of the variables, and any screen.)
        all.iter_mut().for_each(|o| (o.env, o.screen) = (None, None));
        all
    }

    fn opt<'a>(all: &'a mut [Opt], key: &str) -> &'a mut Opt {
        all.iter_mut().find(|o| o.def.key == key).unwrap()
    }

    fn setting(key: &str) -> &'static Setting {
        SETTINGS.iter().find(|s| s.key == key).unwrap()
    }

    #[test]
    fn the_last_good_value_counts_and_the_environment_before_it() {
        let mut all = opts("[picture]\nframe_rate = 30\nframe_rate = 40\nframe_rate = 45\nvignette = OFF\nvignette = typo\nheat_haze = off\nheat_haze = default\nwho = 1\nstray\n");
        assert_eq!(opt(&mut all, "frame_rate").value(), Some(40.0));
        assert_eq!((opt(&mut all, "vignette").value(), opt(&mut all, "heat_haze").value()), (Some(0.0), None));
        let rate = opt(&mut all, "frame_rate");
        rate.env = Some(144.0);
        assert_eq!((rate.value(), rate.text(144.0), rate.text(40.0)), (Some(144.0), "144".into(), "40".into()));
    }

    #[test]
    fn the_size_of_the_picture_may_stand_in_the_file() {
        let mut all = opts("[picture]\nresolution = 1920x1080\n");
        let o = opt(&mut all, "resolution");
        assert_eq!(o.value().map(size_of), Some((1920, 1080)));
        // Whoever starts the program has the last word.
        o.env = meant(o.def, "3840x2160");
        assert_eq!(o.value().map(size_of), Some((3840, 2160)));
        assert_eq!(opt(&mut opts("resolution = default\n"), "resolution").value(), None);
    }

    #[test]
    fn the_screens_own_rate_is_never_what_the_engine_gets_as_it_stands() {
        let mut all = opts("frame_rate = auto\nlod_scale = 2\n");
        let rate = opt(&mut all, "frame_rate");
        assert_eq!((rate.value(), rate.text(AUTO_RATE), rate.by_screen()), (Some(AUTO_RATE), "auto".into(), true));
        assert_eq!([None, Some(120), Some(143), Some(360)].map(|hz| rate.given(hz)), [60.0, 120.0, 144.0, 360.0].map(Some));
        // The game's clock moves on by a frame of that rate at the least: what is shown never comes faster.
        assert_eq!([None, Some(24), Some(60), Some(120), Some(144), Some(165), Some(240), Some(500)].map(below), [60, 23, 59, 116, 138, 157, 224, 430]);
        assert!((24..=1000).all(|hz| below(Some(hz)) < hz && below(Some(hz)) <= auto_frame_rate(Some(hz))));
        // Any other rate goes as it is, whatever the screen.
        rate.pick = choice(rate.def, "30").unwrap();
        assert_eq!((rate.by_screen(), rate.given(Some(120))), (false, Some(30.0)));
        assert_eq!(opt(&mut all, "lod_scale").given(Some(120)), opt(&mut all, "lod_scale").value());
    }

    #[test]
    fn the_picture_is_as_large_as_chosen_or_as_the_screen() {
        // Neither word for the screen's is a choice. (Those the engine does not list are: `crate::wide`.)
        for (text, want) in [("", None), ("resolution = 1920x1080\n", Some((1920, 1080))), ("resolution = 3440x1440\n", Some((3440, 1440))), ("resolution = auto\n", None), ("resolution = default\n", None)] {
            let mut all = opts(text);
            let o = opt(&mut all, "resolution");
            assert_eq!(o.value().map(size_of), want, "{text}");
            assert_eq!(o.given(None), o.value());
            o.screen = Some(size(2560, 1440));
            assert_eq!(o.given(None).map(size_of), want.or(Some((2560, 1440))), "{text}");
            // A variable has the last word.
            o.env = Some(size(1280, 720));
            assert_eq!(o.given(None).map(size_of), Some((1280, 720)));
        }
        // Chosen in play, the picture stays as it was made, also when the engine makes its settings current again.
        let Target::OutputSize { width_at, height_at } = setting("resolution").target else { panic!() };
        let mut bytes = vec![0u8; BLOCK_SIZE];
        let block = Block(bytes.as_mut_ptr());
        let mut s = State { path: PathBuf::new(), unread: None, opts: opts("resolution = 2560x1440\n"), output: None, changed: Vec::new() };
        // SAFETY: this test's own.
        unsafe {
            assert!(applying(&mut s, block).unwrap().contains("the picture is 2560x1440"));
            let o = opt(&mut s.opts, "resolution");
            o.pick = choice(o.def, "1280x720").unwrap();
            applying(&mut s, block);
            assert_eq!((block.get(width_at, Kind::U32), block.get(height_at, Kind::U32)), (2560.0, 1440.0));
        }
    }

    #[test]
    fn a_variable_may_say_it_in_its_own_words() {
        let all = [
            ("frame_rate", " Auto ", Some(AUTO_RATE)),
            ("frame_rate", "144", Some(144.0)),
            ("frame_rate", "0", None),
            ("frame_rate", "fast", None),
            ("traffic_density", "75%", Some(0.75)),
            ("traffic_density", "0.5", Some(0.5)),
            ("traffic_density", "9", None),
            ("display_mode", " Windowed ", Some(0.0)),
            ("display_mode", "fullscreen", Some(1.0)),
            ("output_size", "Screen", Some(1.0)),
            ("output_size", "picture", Some(0.0)),
            ("output_size", " 1720X720 ", Some(size(1720, 720))),
            ("output_size", "1720x0", None),
            ("output_size", "17200x720", None),
            ("output_size", "1720", None),
            ("output_size", "x", None),
            ("resolution", "2560x1440", Some(size(2560, 1440))),
            ("resolution", "2560x1441", None),
            ("resolution", "1366x768", Some(size(1360, 768))),
            ("resolution", "1360x768", Some(size(1360, 768))),
            ("resolution", "3440x1440", Some(size(3440, 1440))),
            ("hdr", "true", Some(1.0)),
            ("sun_shadow_sharpness", "100", Some(1.0)),
            ("sun_shadow_sharpness", "250 %", Some(2.5)),
            ("sun_shadow_sharpness", "2000", Some(20.0)),
            ("sun_shadow_sharpness", "8", None),
            ("live_vsync", "1", Some(1.0)),
            ("live_vsync", "true", Some(1.0)),
            ("live_vsync", "0", Some(0.0)),
            ("live_vsync", "Half", Some(2.0)),
            ("live_vsync", "4", Some(4.0)),
            ("live_vsync", "5", None),
            ("upscaler", "off", Some(0.0)),
            ("first_person", "1", Some(1.0)),
        ];
        for (key, text, want) in all {
            assert_eq!(meant(setting(key), text), want, "{key}={text}");
        }
    }

    #[test]
    fn the_windows_buffers_are_as_large_as_the_player_says() {
        let of = |text: &str| buffers(opt(&mut opts(text), "output_size").value());
        assert_eq!([of(""), of("output_size = picture\n"), of("output_size = screen\n")], [Output::Picture, Output::Picture, Output::Screen]);
        // (A size of its own is for tests, and only the variable says it.)
        assert_eq!(of("output_size = 1720x720\n"), Output::Picture);
        let given = meant(setting("output_size"), "1720x720");
        assert_eq!(buffers(given), Output::Given([1720, 720]));
        assert_eq!(opt(&mut opts(""), "output_size").text(given.unwrap()), "1720x720");
    }

    #[test]
    fn the_log_names_what_cannot_be_done_yet() {
        let text = "reflex = on\nhdr = off\ndepth_of_field = off\nvignette = on\naim_vignette = off\nframe_generation = 2x\nframe_generator = dlss\nray_reconstruction = off\nframe_rate = 60\npanel_scale = 100%\n";
        let missing: Vec<_> = opts(text).iter().filter(|o| o.value().is_some() && idle(o.def)).map(|o| o.def.key).collect();
        let mut want = vec!["hdr"];
        want.sort_by_key(|k| SETTINGS.iter().position(|s| s.key == *k));
        assert_eq!(missing, want);
    }

    #[test]
    fn a_file_of_the_program_before_brings_no_heap_of_warnings() {
        use before::Says::*;
        let text = "field_of_view = 90\nhdr_peak_nits = default\nlive_drop_late = DEFAULT\nquality_preset = ultra\nf10_menu_style = dock_right\nreflex = boost\nexposur = 1\n";
        let file = file::File::parse(text);
        // (What has a key here and nothing behind it is named with the options.)
        assert_eq!(not_yet(&file), ["field_of_view = 90", "f10_menu_style = dock_right"]);
        let said: Vec<_> = file.entries().filter(|e| !SETTINGS.iter().any(|s| s.key == e.key)).map(|e| before::says(e.key, e.value)).collect();
        assert_eq!(said, [NotYet, Nothing, Nothing, Nothing, NotYet, Unknown]);
    }

    #[test]
    fn a_choice_changes_one_line_of_the_players_file() {
        let folder = std::env::temp_dir().join(format!("hustler-settings-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("settings.ini");
        // None yet: all of it is written, and reads as nothing set.
        keep(&path, setting("first_person"), "on").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let set: Vec<_> = opts(&text).iter().filter(|o| o.value().is_some()).map(|o| o.def.key).collect();
        assert_eq!(set, ["first_person"]);
        // The player's own, with notes, other line ends and keys nobody here knows.
        let theirs = "; mine\r\n[picture]\r\nhdr = on ; for the TV\r\nsync_interval_of_mine = 1\r\nfirst_person = on\r\n";
        std::fs::write(&path, theirs).unwrap();
        keep(&path, setting("first_person"), "off").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs.replace("first_person = on", "first_person = off"));
        // Somebody else wrote it meanwhile: theirs stays.
        assert!(write(&path, Some("what it was"), "ours").is_err());
        assert!(write(&path, None, "ours").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs.replace("first_person = on", "first_person = off"));
        // Written with an editor that takes two bytes for a letter: read all the same, and written the usual way.
        let wide = |text: &str| [vec![0xFF, 0xFE], text.encode_utf16().flat_map(u16::to_le_bytes).collect()].concat();
        std::fs::write(&path, wide(theirs)).unwrap();
        keep(&path, setting("first_person"), "off").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs.replace("first_person = on", "first_person = off"));
        // Somebody has it for himself for a moment.
        let held = std::fs::File::options().read(true).share_mode(0).open(&path).unwrap();
        assert!(std::fs::read(&path).is_err());
        std::thread::scope(|s| {
            s.spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                drop(held);
            });
            keep(&path, setting("first_person"), "on").unwrap();
        });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1, "nothing is left over");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// The player makes another choice in play, and then the engine applies its settings for some other reason.
    #[test]
    fn what_counts_from_the_next_start_waits_for_it() {
        let Target::Field { at, kind } = setting("reflection_quality").target else { panic!() };
        // (With a choice in the file, and with none, where the engine's own value stays.)
        for file in ["reflection_quality = low\n", ""] {
            let mut block = vec![0u8; BLOCK_SIZE];
            let b = Block(block.as_mut_ptr());
            let mut s = State { path: PathBuf::new(), unread: None, opts: opts(file), output: None, changed: Vec::new() };
            // SAFETY: a block of this test's.
            unsafe {
                b.put(at, kind, 1.0);
                applying(&mut s, b);
                let begun = b.get(at, kind);
                assert_eq!(begun, if file.is_empty() { 1.0 } else { opt(&mut s.opts, "reflection_quality").value().unwrap() });
                let o = opt(&mut s.opts, "reflection_quality");
                let other = o.def.choices.iter().position(|c| c.value != begun).unwrap();
                o.pick = Some(other);
                applying(&mut s, b);
                assert_eq!(b.get(at, kind), begun);
            }
        }
    }

    #[test]
    fn the_engines_settings_get_the_players_and_keep_the_rest() {
        let mut block = vec![0u8; BLOCK_SIZE];
        let b = Block(block.as_mut_ptr());
        let field = |key: &str| match setting(key).target {
            Target::Field { at, kind } => (at, kind),
            _ => panic!("{key} is no field"),
        };
        let (rate, lod, grass, small) = (field("frame_rate"), field("lod_scale"), field("grass_lod"), field("small_cull_threshold"));
        let Target::OutputSize { width_at, height_at } = setting("resolution").target else { panic!() };
        // SAFETY: a block of this test's.
        unsafe {
            let fill = || {
                b.put(rate.0, rate.1, 30.0);
                b.put(lod.0, lod.1, 1.0);
                b.put(grass.0, grass.1, 0.5);
                b.put(small.0, small.1, 0.0);
                b.put(width_at, Kind::U32, 1920.0);
                b.put(height_at, Kind::U32, 1200.0);
                b.put(0x638, Kind::Bool, 0.0);
            };
            fill();
            let mut s = State { path: PathBuf::new(), unread: None, opts: opts("frame_rate = 60\ngrass_lod = default\n"), output: None, changed: Vec::new() };
            opt(&mut s.opts, "draw_scale").env = Some(0.5);
            let said = applying(&mut s, b).unwrap();
            assert!(said.contains("frame_rate = 60 (it had 30)") && said.contains("the picture is 1920x1080"), "{said}");
            let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-5, "{a} {b}");
            near(b.get(rate.0, rate.1), 60.0);
            near(b.get(lod.0, lod.1), 0.5);
            near(b.get(grass.0, grass.1), 0.25);
            near(b.get(small.0, small.1), 1.25);
            // The size the engine does not have became one it has, and the interface has its own picture.
            assert_eq!((b.get(width_at, Kind::U32), b.get(height_at, Kind::U32)), (1920.0, 1080.0));
            assert_eq!([0x638, 0x63C, 0x640].map(|at| b.get(at, if at == 0x638 { Kind::Bool } else { Kind::U32 })), [1.0, 3840.0, 2160.0]);
            // Again: the same comes out of it, and nothing is said.
            fill();
            assert_eq!(applying(&mut s, b), None);
            near(b.get(lod.0, lod.1), 0.5);
            assert_eq!(b.get(height_at, Kind::U32), 1080.0);
            // As large as the interface's picture: it needs none.
            let mut s = State { path: PathBuf::new(), unread: None, opts: opts(""), output: None, changed: Vec::new() };
            b.put(width_at, Kind::U32, 3840.0);
            b.put(height_at, Kind::U32, 2160.0);
            assert!(applying(&mut s, b).unwrap().ends_with("the picture is 3840x2160"));
            assert_eq!(b.get(0x638, Kind::Bool), 0.0);
        }
        assert_eq!([(2560, 1600), (3440, 1440), (1680, 1050), (800, 600)].map(|(w, h)| listed(w, h)), [(2560, 1440), (2560, 1440), (1664, 936), (1280, 720)]);
    }

    #[test]
    fn a_change_goes_into_a_copy_of_what_the_engine_has() {
        let at = |key: &str| match setting(key).target {
            Target::Field { at, kind } => (at, kind),
            _ => unreachable!(),
        };
        let mut bytes = vec![0u8; BLOCK_SIZE];
        let block = Block(bytes.as_mut_ptr());
        // SAFETY: this test's own.
        let get = |key: &str| unsafe { block.get(at(key).0, at(key).1) };
        let put = |key: &str, v| unsafe { block.put(at(key).0, at(key).1, v) };
        put("frame_rate", 30.0);
        put("lod_scale", 1.0);
        put("small_cull_threshold", 1.0);
        let mut s = State { path: PathBuf::new(), unread: None, opts: opts("frame_rate = 60\n"), output: Some((2560, 1440)), changed: Vec::new() };
        // SAFETY: as above.
        let turn = |s: &mut State| unsafe { changing(s, block) };
        // (What the engine had by itself is known from its first settings.)
        for o in &mut s.opts {
            // SAFETY: as above.
            o.own = unsafe { block.has(o.def.target) };
        }
        assert_eq!(turn(&mut s), "");
        let pick = |s: &mut State, key: &'static str, text: &str| {
            let o = s.opts.iter_mut().find(|o| o.def.key == key).unwrap();
            o.pick = choice(o.def, text).unwrap();
            s.changed.push(key);
        };
        pick(&mut s, "frame_rate", "default");
        assert_eq!((turn(&mut s).as_str(), get("frame_rate")), ("frame_rate = 30", 30.0));
        // The screen's own rate is one the engine can count with.
        pick(&mut s, "frame_rate", "auto");
        assert!(turn(&mut s).starts_with("frame_rate = ") && get("frame_rate") >= 60.0, "{}", get("frame_rate"));
        // How far things are drawn is three fields, except what the player has set by itself.
        pick(&mut s, "draw_scale", "50%");
        pick(&mut s, "small_cull_threshold", "4");
        turn(&mut s);
        assert_eq!((get("lod_scale"), get("small_cull_threshold"), get("grass_lod")), (0.5, 4.0, 0.0));
        pick(&mut s, "draw_scale", "default");
        pick(&mut s, "small_cull_threshold", "default");
        turn(&mut s);
        assert_eq!((get("lod_scale"), get("small_cull_threshold")), (1.0, 1.0));
        assert!(s.changed.is_empty());
    }

    #[test]
    fn a_menu_has_only_what_does_something() {
        let hidden: Vec<_> = SETTINGS.iter().filter(|d| idle(d)).map(|d| d.key).collect();
        let nothing = ["hdr", "sync_interval", "frame_warp"];
        assert!(nothing.iter().all(|key| hidden.contains(key)), "{hidden:?}");
        assert!(!["dark_edges", "upscaler", "upscaler_mode", "ray_reconstruction", "frame_generation", "frame_generator", "reflex"].iter().any(|key| hidden.contains(key)), "{hidden:?}");
        assert!(choose("no such thing", None).is_err());
    }

    #[test]
    fn an_upscaler_is_the_engines_until_one_is_chosen_that_is_there() {
        assert_eq!([None, Some(0.0), Some(1.0)].map(|v| upscaler(v).unwrap()), [Who::Engine, Who::Engine, Who::Dlss]);
        let of = |value: &str| can_be_had("upscaler", named("upscaler", value).unwrap());
        assert_eq!([of("off"), can_be_had("upscaler", None), can_be_had("vsync", Some(1))], [Ok(()), Ok(()), Ok(())]);
        // (Those that are not here are no choice.)
        assert!(["fsr", "xess"].iter().all(|v| named("upscaler", v).is_err()) && upscaler(Some(2.0)).is_err());
        // (A test has no card for it.)
        assert!(of("dlss").is_err());
        let rays = |value: &str| can_be_had("ray_reconstruction", named("ray_reconstruction", value).unwrap());
        assert!(rays("off").is_ok() && rays("on").is_err());
        // Any part of the output, by its name or as a number.
        let part_of = |text| meant(SETTINGS.iter().find(|def| def.key == "upscaler_mode").unwrap(), text);
        assert_eq!(["performance", "0.5", "1", "native", "0.6", "60%", "0.1", "2"].map(part_of), [Some(0.5), Some(0.5), Some(1.0), Some(1.0), Some(0.6), Some(0.6), None, None]);
        // Each choice has its number: what `upscaler` takes them for.
        let values = ["off", "dlss"].map(|v| {
            let def = SETTINGS.iter().find(|def| def.key == "upscaler").unwrap();
            def.choices.iter().find(|c| c.text == v).map(|c| c.value)
        });
        assert_eq!(values, [0.0, 1.0].map(Some));
    }
}
