// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Panels of ours over the picture (`docs/PC_RENDER.md`, "Panels"): how the game runs (F9) and the player's settings (F10).
//!
//! A thread of its own has them. It hears the keys from the window, reads the pads while the menu is open, does what the player wants, and paints a
//! panel anew when something on it has changed. The renderer asks with every picture what lies over it: a look at one number as long as nothing does.
pub(crate) mod controls;
mod figures;
mod hud;
mod load;
mod menu;
mod page;
mod paint;
mod sensors;
pub(crate) mod waiting;

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::*};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use hustler_input::{mnk, pad};
use larp_game::settings::{Setting, Target};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VSC_TO_VK_EX, MapVirtualKeyW};
use windows_sys::Win32::UI::WindowsAndMessaging::{WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP};

use crate::{render, settings};
use figures::Figures;
use load::Load;
use menu::{Act, Do, Is, Item, Leaf, Menu};
use page::Page;

/// A panel as it lies over a picture.
pub(crate) struct Pane {
    /// Its upper left corner in the picture.
    pub(crate) at: [u32; 2],
    pub(crate) size: [u32; 2],
    /// Row by row: blue in the lowest byte, green, red, and how much it covers. The colours are multiplied by that.
    pub(crate) texels: Vec<u32>,
}

/// The menu is open.
static OPEN: AtomicBool = AtomicBool::new(false);
/// How much there is of the figures: none, how fast the game runs, all.
static FIGURES: AtomicU8 = AtomicU8::new(0);
/// The size of the pictures the panels lie over: width, height.
static PICTURE: AtomicU64 = AtomicU64::new(0);
/// Something lies over them.
static ANY: AtomicBool = AtomicBool::new(false);
static PANES: Mutex<Vec<Arc<Pane>>> = Mutex::new(Vec::new());
static THREAD: OnceLock<Sender<Event>> = OnceLock::new();

/// What the thread hears of.
enum Event {
    /// The menu was opened or closed, there are more or fewer figures, or the picture has another size.
    Changed,
    /// A key went down while the menu is open; again and again as long as it is held.
    Key { vk: u8, again: bool },
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

fn tell(event: Event) {
    if let Some(thread) = THREAD.get() {
        let _ = thread.send(event);
    }
}

/// Begins the thread that has the panels. Without it there are none, and the game runs as well.
pub fn install() {
    let (say, heard) = channel();
    match std::thread::Builder::new().name("pc-panels".into()).spawn(move || Panels::default().run(&heard)) {
        Ok(_) => _ = THREAD.set(say),
        Err(e) => tracing::warn!("panels: there are none: {e}"),
    }
    let begins = std::env::var("LARP_PERF_OVERLAY").unwrap_or_default();
    let figures = match begins.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "off" => 0,
        "mini" | "small" | "simple" => 1,
        _ => 2,
    };
    FIGURES.store(figures, Relaxed);
    if figures > 0 {
        tell(Event::Changed);
    }
}

/// The menu is open: pads, keys and the mouse are its own.
pub fn open() -> bool {
    OPEN.load(Relaxed)
}

/// What lies over a picture of this size.
pub(crate) fn over(size: [u32; 2]) -> Vec<Arc<Pane>> {
    let picture = u64::from(size[0]) << 32 | u64::from(size[1]);
    if PICTURE.load(Relaxed) != picture {
        PICTURE.store(picture, Relaxed);
        tell(Event::Changed);
    }
    if ANY.load(Acquire) { lock(&PANES).clone() } else { Vec::new() }
}

/// Whom a message for the game's window is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum For {
    /// The game and Windows.
    Windows,
    /// It belongs to a panel, and nothing comes of it.
    Nobody,
    /// More or fewer figures.
    Figures,
    /// The menu opens or closes.
    Opening,
    /// A key that went down for the menu.
    Menu,
}

/// ... with the menu `open` or not.
fn meant(message: u32, wparam: usize, lparam: isize, open: bool) -> For {
    const ALT: isize = 1 << 29;
    const F4: usize = 0x73;
    const F9: usize = 0x78;
    const F10: usize = 0x79;
    match (wparam, message) {
        (F9 | F10, WM_KEYUP | WM_SYSKEYUP) => For::Nobody,
        (F9, WM_KEYDOWN | WM_SYSKEYDOWN) => For::Figures,
        (F10, WM_KEYDOWN | WM_SYSKEYDOWN) => For::Opening,
        // (Windows closes the window for it, and that ends the game.)
        (F4, WM_SYSKEYDOWN) if lparam & ALT != 0 => For::Windows,
        (_, WM_KEYUP | WM_SYSKEYUP | WM_CHAR | WM_SYSCHAR) if open => For::Nobody,
        (_, WM_KEYDOWN | WM_SYSKEYDOWN) if open => For::Menu,
        _ => For::Windows,
    }
}

/// A message for the game's window. True: it was for a panel, and Windows has nothing more to do with it.
pub(crate) fn message(message: u32, wparam: usize, lparam: isize) -> bool {
    const STILL_DOWN: isize = 1 << 30;
    if THREAD.get().is_none() {
        return false;
    }
    let again = lparam & STILL_DOWN != 0;
    match meant(message, wparam, lparam, open()) {
        For::Windows => return false,
        For::Figures if !again => {
            FIGURES.store((FIGURES.load(Relaxed) + 1) % 3, Relaxed);
            tell(Event::Changed);
        }
        For::Opening if !again => {
            OPEN.fetch_xor(true, Relaxed);
            tell(Event::Changed);
        }
        For::Menu => tell(Event::Key { vk: which(wparam, lparam), again }),
        For::Nobody | For::Figures | For::Opening => {}
    }
    true
}

/// The key that went down: of those there are two of, which one.
fn which(wparam: usize, lparam: isize) -> u8 {
    const EXTENDED: isize = 1 << 24;
    const SHIFT: usize = 0x10;
    const CONTROL: usize = 0x11;
    const ALT: usize = 0x12;
    let right = lparam & EXTENDED != 0;
    match wparam {
        // SAFETY: a plain question.
        SHIFT => match unsafe { MapVirtualKeyW((lparam >> 16 & 0xff) as u32, MAPVK_VSC_TO_VK_EX) } {
            0xa1 => 0xa1,
            _ => 0xa0,
        },
        CONTROL => 0xa2 + u8::from(right),
        ALT => 0xa4 + u8::from(right),
        other => other as u8,
    }
}

/// What a key wants of the menu. (Held down, only the ones that go somewhere do it again.)
fn wanted(vk: u8, again: bool) -> Option<Do> {
    let what = match vk {
        0x26 => Do::Up,
        0x28 => Do::Down,
        0x25 => Do::Left,
        0x27 => Do::Right,
        0x0d => Do::Enter,
        0x1b => Do::Back,
        0x21 | 0x51 => Do::LeafBefore, // PageUp / Q
        0x22 | 0x09 | 0x45 => Do::LeafAfter, // PageDown / Tab / E
        _ => return None,
    };
    (!again || matches!(what, Do::Up | Do::Down | Do::Left | Do::Right)).then_some(what)
}

/// The pads as the menu uses them: what goes down counts, and a direction that is held counts again and again.
#[derive(Default)]
struct Pads {
    held: Option<u32>,
    again: Option<(u32, Instant)>,
}

impl Pads {
    const DIRECTIONS: u32 = pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT;
    const FIRST: Duration = Duration::from_millis(350);
    const EVERY: Duration = Duration::from_millis(90);

    /// The buttons that are pressed; the left stick is the four of the cross as well.
    fn buttons(now: &pad::PadState) -> u32 {
        let far = |v: f32, less: u32, more: u32| match v {
            ..=-0.6 => less,
            0.6.. => more,
            _ => 0,
        };
        now.buttons | far(now.left_y, pad::DOWN, pad::UP) | far(now.left_x, pad::LEFT, pad::RIGHT)
    }

    fn read(&mut self, buttons: u32, now: Instant) -> Option<Do> {
        // (What is held while the menu opens was meant for the game.)
        let before = self.held.replace(buttons).unwrap_or(buttons);
        let new = buttons & !before;
        let mut what = new;
        if new & Self::DIRECTIONS != 0 {
            self.again = Some((new & Self::DIRECTIONS, now + Self::FIRST));
        } else if let Some((which, at)) = self.again {
            if buttons & which == 0 {
                self.again = None;
            } else if now >= at {
                self.again = Some((which, now + Self::EVERY));
                what |= which;
            }
        }
        let all = [
            (pad::UP, Do::Up),
            (pad::DOWN, Do::Down),
            (pad::LEFT, Do::Left),
            (pad::RIGHT, Do::Right),
            (pad::A, Do::Enter),
            (pad::B, Do::Back),
            (pad::LEFT_SHOULDER, Do::LeafBefore),
            (pad::RIGHT_SHOULDER, Do::LeafAfter),
        ];
        all.iter().find(|(button, _)| what & button != 0).map(|&(_, what)| what)
    }
}

/// All settings organized into the exact same 7 clean AAA tabs as Classic F10:
/// Display · Graphics · Upscaling · Frames · Controls · HUD · Advanced.
fn leaves() -> Vec<Leaf> {
    use larp_game::settings::Page;
    let all = settings::shown();
    let mut used = vec![false; all.len()];
    let mut pick_keys = |keys: &[&str]| -> Vec<Item> {
        let mut out = Vec::new();
        for &k in keys {
            if let Some(idx) = all.iter().position(|o| o.def.key == k) {
                if !used[idx] {
                    used[idx] = true;
                    out.push(item(&all[idx]));
                }
            }
        }
        out
    };
    let display = pick_keys(&[
        "display_mode",
        "resolution",
        "output_size",
        "frame_rate",
        "vsync",
        "color_filter",
        "yellow_filter",
        "color_filter_strength",
        "filter_black_level",
        "filter_vibrance",
        "filter_contrast",
        "filter_sharpen",
        "exposure",
        "gamma",
    ]);
    let graphics = pick_keys(&[
        "texture_detail",
        "draw_scale",
        "crowd_density",
        "traffic_density",
        "depth_of_field",
        "vignette",
        "aim_vignette",
        "dark_edges",
        "heat_haze",
        "film_grain",
        "chromatic_aberration",
        "lens_flares",
        "sun_shadow_sharpness",
        "first_person",
        "first_person_fov",
    ]);
    let upscaling = pick_keys(&["upscaler", "upscaler_mode", "ray_reconstruction"]);
    let frames = pick_keys(&["frame_generation", "frame_generator", "reflex"]);
    let hud = pick_keys(&["panel_side", "panel_scale"]);
    let mut advanced: Vec<Item> = all
        .iter()
        .enumerate()
        .filter(|&(i, o)| !used[i] && o.def.page == Page::Picture)
        .map(|(_, o)| item(o))
        .collect();
    advanced.extend(all.iter().enumerate().filter(|&(i, o)| !used[i] && o.def.page == Page::Untested).map(|(_, o)| item(o)));

    let mut out = Vec::new();
    for (name, items) in [
        ("Display", display),
        ("Graphics", graphics),
        ("Upscaling", upscaling),
        ("Frames", frames),
    ] {
        if !items.is_empty() {
            out.push(Leaf { name, items });
        }
    }
    out.push(controls::leaf());
    if !hud.is_empty() {
        out.push(Leaf { name: "HUD", items: hud });
    }
    if !advanced.is_empty() {
        out.push(Leaf { name: "Advanced", items: advanced });
    }
    out
}

/// Game-native Title Case formatting for F10 choices (matched 1:1 with Classic F10).
fn called(of: &Setting, choice: &str) -> String {
    match (of.target, choice) {
        (Target::UpscalerScale, "native") => "Native (DLAA)".into(),
        (Target::ColorFilter, "Off") => "Original".into(),
        (_, "windowed") => "Windowed".into(),
        (_, "borderless") => "Borderless".into(),
        (_, "fullscreen") => "Fullscreen".into(),
        (_, "off") => "Off".into(),
        (_, "on") => "On".into(),
        (_, "auto") => "Auto".into(),
        (_, "low") => "Low".into(),
        (_, "medium") => "Medium".into(),
        (_, "high") => "High".into(),
        (_, "ultra") => "Ultra".into(),
        (_, "performance") => "Performance".into(),
        (_, "balanced") => "Balanced".into(),
        (_, "quality") => "Quality".into(),
        (_, "ultra performance") => "Ultra Performance".into(),
        (_, "dlss") => "DLSS".into(),
        (_, "fsr") => "FSR".into(),
        (_, "xess") => "XeSS".into(),
        (_, "mvfg") => "MVFG".into(),
        (_, "boost") => "On + Boost".into(),
        (_, "full") => "Full".into(),
        (_, "picture") => "Native".into(),
        (_, "screen") => "Screen".into(),
        (_, "left") => "Top Left".into(),
        (_, "right") => "Top Right".into(),
        _ => choice.into(),
    }
}

/// Concise AAA option descriptions.
fn about(of: &Setting) -> &'static str {
    match of.target {
        Target::UpscalerScale => "Internal render resolution before upscaling. Lower boosts FPS; Native enables DLAA.",
        Target::RayReconstruction => "AI denoiser for ray-traced lighting and reflections. Requires DLSS and nvngx_dlssd.dll.",
        _ => of.about,
    }
}

fn item(o: &settings::Shown) -> Item {
    use larp_game::settings::When;
    let is = match &o.fixed {
        Some((value, by)) => Is::Fixed { value: called(o.def, value), by },
        None => {
            let usual = if o.usual.is_empty() { "Default".into() } else { format!("Default ({})", called(o.def, &o.usual)) };
            let of = std::iter::once(usual).chain(o.def.choices.iter().map(|c| called(o.def, c.text))).collect();
            Is::One { of, at: o.pick.map_or(0, |pick| pick + 1) }
        }
    };
    let when = match o.def.when {
        When::Now => None,
        When::Reset => Some("Reloads scene"),
        When::Start(_) => Some("Restart required"),
    };
    Item { key: o.def.key, label: o.def.label, about: about(o.def).into(), when, is }
}

/// What the thread has.
#[derive(Default)]
struct Panels {
    menu: Option<Menu>,
    pads: Pads,
    /// The figures: how much of them is painted, and when they are painted anew.
    figures: u8,
    load: Option<Load>,
    next: Option<Instant>,
    /// The panels as they were painted last: the menu, the figures.
    painted: [Option<Arc<Pane>>; 2],
    /// The size of the picture they were painted for.
    picture: [u32; 2],
    failed: bool,
}

impl Panels {
    /// How often the pads are read while the menu is open.
    const PADS: Duration = Duration::from_millis(12);
    /// How often there are new figures.
    const FIGURES: Duration = Duration::from_millis(250);

    fn run(mut self, heard: &Receiver<Event>) {
        loop {
            let event = if self.menu.is_some() {
                heard.recv_timeout(Self::PADS)
            } else if let Some(next) = self.next {
                heard.recv_timeout(next.saturating_duration_since(Instant::now()))
            } else {
                heard.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            let event = match event {
                Ok(event) => Some(event),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            self.turn(event, Instant::now());
        }
    }

    fn turn(&mut self, event: Option<Event>, now: Instant) {
        let packed = PICTURE.load(Relaxed);
        let picture = [(packed >> 32) as u32, packed as u32];
        let another = std::mem::replace(&mut self.picture, picture) != picture;
        let figures = FIGURES.load(Relaxed);
        let mut menu_changed = another;
        if open() && self.menu.is_none() {
            let mut menu = Menu::new(leaves());
            if let Some(first) = settings::trouble().or_else(|| mnk::trouble().into_iter().next()) {
                menu.tells(first);
            }
            self.menu = Some(menu);
            self.pads = Pads::default();
            menu_changed = true;
        }
        if let Some(menu) = &mut self.menu {
            let mut acts = Vec::new();
            if !open() {
                // (The key that closes it ends what was begun.)
                acts.extend(menu.settle());
                acts.push(Act::Close);
            }
            match event {
                Some(Event::Key { vk, again }) if menu.listens() => {
                    if !again {
                        acts.extend(menu.heard(vk));
                    }
                }
                Some(Event::Key { vk, again }) => {
                    if let Some(what) = wanted(vk, again) {
                        acts.extend(menu.act(what, now));
                        menu_changed = true;
                    }
                }
                _ => {}
            }
            if menu.listens() {
                acts.extend(mnk::take_rebind_mouse_vk().map(|vk| menu.heard(vk)).unwrap_or_default());
            }
            if let Some(what) = self.pads.read(Pads::buttons(&hustler_input::pads_now()), now) {
                // (No button of a pad can be a key.)
                let what = if menu.listens() { menu.heard(0x1b) } else { menu.act(what, now) };
                acts.extend(what);
                menu_changed = true;
            }
            acts.extend(menu.due(now));
            menu_changed |= !acts.is_empty();
            let closes = acts.contains(&Act::Close);
            for act in acts {
                done(menu, act);
            }
            if closes {
                mnk::set_capturing_rebind(false);
                OPEN.store(false, Relaxed);
                self.menu = None;
            }
        }
        let figures_due = figures > 0 && (another || figures != self.figures || self.next.is_none_or(|next| now >= next));
        if !menu_changed && !figures_due && figures == self.figures {
            return;
        }
        self.figures = figures;
        if picture[0] == 0 {
            return;
        }
        if menu_changed {
            let vram = render::card_memory_used();
            self.painted[0] = self.menu.as_ref().map(|m| m.page_with_vram(vram)).and_then(|page| self.paint(&page, 1.0, Place::Middle));
        }
        if figures == 0 {
            (self.painted[1], self.next, self.load) = (None, None, None);
        } else if figures_due {
            self.next = Some(now + Self::FIGURES);
            let all = figures == 2;
            let load = self.load.get_or_insert_with(Load::default);
            let mut numbers = Figures::of_frames(&render::frames::last_minute());
            if let Some((mult, fg_name)) = render::framegen::shown_for_one_with_name() {
                numbers.shown = Some(mult);
                numbers.fg_name = fg_name;
            }
            if all {
                load.fill(&mut numbers, now);
            }
            let place = if settings::panel_left() { Place::Left } else { Place::Right };
            self.painted[1] = if all {
                Some(self.paint_medium(&numbers, settings::panel_scale(), place))
            } else {
                self.paint(&numbers.page(false), settings::panel_scale(), place)
            };
        }
        // Auto-hide F9 telemetry HUD while F10 settings menu is open (matched 1:1 with Classic).
        let panes: Vec<_> = if self.menu.is_some() {
            self.painted[0].iter().cloned().collect()
        } else {
            self.painted[1].iter().cloned().collect()
        };
        let any = !panes.is_empty();
        *lock(&PANES) = panes;
        ANY.store(any, Release);
    }

    /// Paints the F9 Medium Telemetry HUD (Panel 65% + Shadow 40%), placing its card body
    /// flush with the corner margin while letting the outer drop shadow bleed softly outward.
    fn paint_medium(&self, numbers: &Figures, scale: f32, place: Place) -> Arc<Pane> {
        let k = hud::hud_scale(self.picture, scale);
        let (size, texels) = hud::paint_medium(numbers, self.picture, scale);
        let free = [0, 1].map(|i| self.picture[i].saturating_sub(size[i]));
        let margin = (18.0 * k).round() as u32;
        let pad_l = (hud::SHADOW_PAD_L * k).round() as u32;
        let pad_r = (hud::SHADOW_PAD_R * k).round() as u32;
        let pad_t = (hud::SHADOW_PAD_T * k).round() as u32;
        let at = match place {
            Place::Middle => free.map(|n| n / 2),
            Place::Left => [margin.saturating_sub(pad_l).min(free[0]), margin.saturating_sub(pad_t).min(free[1])],
            Place::Right => [
                free[0].saturating_sub(margin.saturating_sub(pad_r)),
                margin.saturating_sub(pad_t).min(free[1]),
            ],
        };
        Arc::new(Pane { at, size, texels })
    }

    /// A panel for the picture as it is; scale: of the usual size of its text.
    fn paint(&mut self, page: &Page, scale: f32, place: Place) -> Option<Arc<Pane>> {
        let [width, height] = self.picture.map(|n| n as f32);
        // F10 Pause Menu fills ~78% x 80% of the screen (identical to Classic F10); F9 keeps compact HUD sizing.
        let em = if matches!(place, Place::Middle) {
            (0.78 * width / page.size[0]).min(0.80 * height / page.size[1]).max(8.0)
        } else {
            (height / 64.0 * scale).min(0.94 * width / page.size[0]).min(0.94 * height / page.size[1]).max(6.0)
        };
        match paint::paint(page, em) {
            Ok((size, texels)) => {
                let free = [0, 1].map(|i| self.picture[i].saturating_sub(size[i]));
                let margin = em.round() as u32;
                let at = match place {
                    Place::Middle => free.map(|n| n / 2),
                    Place::Left => free.map(|n| margin.min(n)),
                    Place::Right => [free[0].saturating_sub(margin), margin.min(free[1])],
                };
                Some(Arc::new(Pane { at, size, texels }))
            }
            Err(why) => {
                if !std::mem::replace(&mut self.failed, true) {
                    tracing::warn!("panels: {why}");
                }
                None
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Place {
    Middle,
    Left,
    Right,
}

/// Does what the player wanted, and lets the menu say how it went.
fn done(menu: &mut Menu, act: Act) {
    let (key, went) = match act {
        Act::Close => return,
        Act::Listen(on) => return mnk::set_capturing_rebind(on),
        Act::Set { key, to } if controls::has(key) => (key, controls::set(key, to)),
        Act::Set { key, to } => (key, settings::choose(key, to.checked_sub(1))),
        Act::Bind { key, to } => (key, controls::bind(key, to)),
        Act::Told(key) => (key, controls::told(key)),
    };
    if let Err(why) = &went {
        tracing::warn!("panels: {key}: {why}");
    }
    menu.renew(leaves());
    menu.went(key, went);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_says_dlaa_and_the_file_native() {
        let of = |key: &str| larp_game::settings::SETTINGS.iter().find(|s| s.key == key).expect("an option");
        let mode = settings::Shown { def: of("upscaler_mode"), usual: "performance".into(), pick: Some(0), fixed: None };
        let shown = item(&mode);
        let Is::One { of: names, at } = &shown.is else { panic!("it can be chosen") };
        assert_eq!((names[*at].as_str(), names[0].as_str(), names.last().unwrap().as_str()), ("Native (DLAA)", "Default (Performance)", "Ultra Performance"));
        assert_eq!(settings::named("upscaler_mode", "native"), Ok(Some(0)));
        assert!(shown.about.contains("DLAA") && !shown.about.contains("Series S"));
        // An environment variable that says it is called the same; every other option keeps its words.
        let fixed = item(&settings::Shown { fixed: Some(("native".into(), "LARP_UPSCALER_SCALE")), pick: None, usual: String::new(), ..mode });
        assert!(matches!(&fixed.is, Is::Fixed { value, .. } if value == "Native (DLAA)"));
        assert_eq!((called(of("upscaler"), "dlss"), about(of("upscaler"))), ("DLSS".to_owned(), of("upscaler").about));
    }

    #[test]
    fn keys_go_to_the_menu_only_while_it_is_open() {
        assert_eq!((wanted(0x26, true), wanted(0x0d, false), wanted(0x0d, true), wanted(b'W', false)), (Some(Do::Up), Some(Do::Enter), None, None));
        const RIGHT: isize = 1 << 24;
        assert_eq!([which(0x11, 0), which(0x11, RIGHT), which(0x12, RIGHT), which(b'Q'.into(), RIGHT)], [0xa2, 0xa3, 0xa5, b'Q']);
        // (The left and the right one have places of their own on every keyboard.)
        assert_eq!([which(0x10, 0x2a << 16), which(0x10, 0x36 << 16)], [0xa0, 0xa1]);
        // Alt+F4 ends the game with the menu open too; F4 alone, and Alt with another key, are the menu's.
        const ALT: isize = 1 << 29;
        let to = |message, wparam, lparam| meant(message, wparam, lparam, true);
        assert_eq!(to(WM_SYSKEYDOWN, 0x73, ALT), For::Windows);
        assert_eq!(to(WM_SYSKEYDOWN, 0x73, ALT | 1 << 30), For::Windows);
        assert_eq!(to(WM_KEYDOWN, 0x73, 0), For::Menu);
        assert_eq!(to(WM_SYSKEYDOWN, b'Q'.into(), ALT), For::Menu);
        assert_eq!((to(WM_SYSCHAR, b'q'.into(), ALT), to(WM_KEYUP, b'Q'.into(), 0)), (For::Nobody, For::Nobody));
        assert_eq!((to(WM_SYSKEYDOWN, 0x79, 0), to(WM_KEYDOWN, 0x78, 0), to(WM_KEYUP, 0x78, 0)), (For::Opening, For::Figures, For::Nobody));
        assert_eq!([(WM_KEYDOWN, 0x57), (WM_KEYUP, 0x57), (WM_SYSKEYDOWN, 0x73)].map(|(m, vk)| meant(m, vk, 0, false)), [For::Windows; 3]);
        // Without the thread nobody would close it again.
        assert!(!message(WM_KEYDOWN, 0x79, 0) && !open());
    }

    #[test]
    fn a_pad_goes_through_the_menu() {
        let (mut pads, t) = (Pads::default(), Instant::now());
        let at = |ms| t + Duration::from_millis(ms);
        assert_eq!(pads.read(pad::A | pad::DOWN, at(0)), None, "held since before the menu");
        assert_eq!(pads.read(pad::A, at(10)), None);
        assert_eq!(pads.read(pad::DOWN, at(20)), Some(Do::Down));
        assert_eq!(pads.read(pad::DOWN, at(300)), None);
        assert_eq!(pads.read(pad::DOWN, at(371)), Some(Do::Down));
        assert_eq!(pads.read(pad::DOWN, at(400)), None);
        assert_eq!(pads.read(pad::DOWN, at(465)), Some(Do::Down));
        assert_eq!(pads.read(pad::DOWN | pad::B, at(470)), Some(Do::Back));
        assert_eq!(pads.read(0, at(480)), None);
        assert_eq!(pads.read(0, at(900)), None);
        let stick = |left_x, left_y| Pads::buttons(&pad::PadState { left_x, left_y, buttons: pad::X, ..Default::default() });
        assert_eq!([stick(0.0, 0.9), stick(-0.7, 0.3), stick(0.5, -0.5)], [pad::X | pad::UP, pad::X | pad::LEFT, pad::X]);
    }
}
