//! The game behind PC Config (`LARP_MENU_SEE_THROUGH=1`): the right stick pressed, or a key bound to it, hides the large pictures behind the
//! rows and stops the menu's blur; pressed again, both are back.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use larp_loader::callhook::{self, Regs};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

use crate::pad::RIGHT_STICK;
use crate::uiscreens::{Screens, Ui, same, u8_at, u64_at};

/// Whether the change is on.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_MENU_SEE_THROUGH").is_some_and(|v| v == "1"))
}

/// The menu this is for: whether it is open, and what it does once this is there (its prompt).
struct Menu {
    open: fn() -> bool,
    ready: fn(),
}

static MENU: OnceLock<Menu> = OnceLock::new();

/// Gives the menu that shows the game behind it. Before the input is installed; without it nothing is hidden.
pub fn offer(open: fn() -> bool, ready: fn()) {
    let _ = MENU.set(Menu { open, ready });
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What was hidden: the widget, its class and its opacity.
static HIDDEN: Mutex<Vec<(u64, u64, u8)>> = Mutex::new(Vec::new());
static ON: AtomicBool = AtomicBool::new(false);
static CAN_HIDE: AtomicBool = AtomicBool::new(false);
/// The title's setter of a widget's opacity (the byte at +0x157, 0 to 100), which has it drawn again.
const SET_OPACITY: usize = 0x194_f690;
const SET_OPACITY_ENTRY: [u8; 12] = [0x56, 0x48, 0x83, 0xec, 0x20, 0x38, 0x91, 0x57, 0x01, 0x00, 0x00, 0x75];
/// The classes of a plain area and of a picture: the backdrop is one of each, the colour and the palms.
const AREA_VTABLE: u64 = 0x61a_0f90;
const PICTURE_VTABLE: u64 = 0x619_dba0;

/// The title's screen effects (its ANIMPOSTFX functions): start (hash, owner, a flag, strength 1, a flag),
/// stop (hash, owner), and whether one plays (hash).
const EFFECT_START: usize = 0xb2_cb00;
const EFFECT_START_ENTRY: [u8; 16] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x78];
const EFFECT_STOP: usize = 0xb2_c820;
const EFFECT_STOP_ENTRY: [u8; 16] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38];
const EFFECT_PLAYS: usize = 0x31_3300;
const EFFECT_PLAYS_ENTRY: [u8; 8] = [0x56, 0x48, 0x83, 0xec, 0x20, 0x66, 0x83, 0x3d];

/// An effect the title started: when, its hash, its owner, its flag.
#[derive(Clone, Copy, Debug)]
struct Effect {
    at: Instant,
    hash: u32,
    owner: u32,
    flag: u32,
}

/// The effects started last, and those stopped to see the game.
static STARTED: Mutex<Vec<Effect>> = Mutex::new(Vec::new());
static STOPPED: Mutex<Vec<Effect>> = Mutex::new(Vec::new());
static OURS: AtomicBool = AtomicBool::new(false);
static HOOKED: AtomicBool = AtomicBool::new(false);

/// Keeps the last 64, each effect of an owner once.
fn note(started: &mut Vec<Effect>, effect: Effect) {
    started.retain(|e| e.hash != effect.hash || e.owner != effect.owner);
    started.push(effect);
    if started.len() > 64 {
        started.remove(0);
    }
}

unsafe extern "C" fn effect_started(regs: *mut Regs) {
    // SAFETY: the hook's registers at the function's entry.
    let r = unsafe { &*regs };
    if !OURS.load(Ordering::Relaxed) {
        note(&mut lock(&STARTED), Effect { at: Instant::now(), hash: r.rcx as u32, owner: r.rdx as u32, flag: r.r8 as u32 });
    }
}

/// Listens to the title's screen effects from its start.
///
/// # Safety
/// `base` is where the program of this build is mapped, and nothing of it runs yet.
pub(crate) unsafe fn install(base: usize) {
    let Some(menu) = MENU.get().filter(|_| enabled()) else { return };
    if !same(base, SET_OPACITY, &SET_OPACITY_ENTRY) {
        tracing::warn!("menu see-through: the opacity setter differs; off");
        return;
    }
    CAN_HIDE.store(true, Ordering::Relaxed);
    (menu.ready)();
    if !same(base, EFFECT_STOP, &EFFECT_STOP_ENTRY) || !same(base, EFFECT_PLAYS, &EFFECT_PLAYS_ENTRY) {
        tracing::warn!("menu see-through: the screen effects' functions differ; the menu's blur stays");
        return;
    }
    // SAFETY: the caller's; a function entry of this build, whole instructions (checked by the hook).
    match unsafe { callhook::hook_entry(base + EFFECT_START, &EFFECT_START_ENTRY, effect_started) } {
        Ok(()) => HOOKED.store(true, Ordering::Relaxed),
        Err(e) => tracing::warn!("menu see-through: the screen effects are not listened to ({e})"),
    }
}

/// Stops the effects that started with the pause (`since`), or starts those again.
fn effects(base: u64, stop: bool, since: Option<Instant>) {
    if !HOOKED.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: the title's own functions, their entries checked at install.
    let (start_fn, stop_fn, plays) = unsafe {
        (
            std::mem::transmute::<usize, extern "win64" fn(u32, u32, u32, f32, u8)>(base as usize + EFFECT_START),
            std::mem::transmute::<usize, extern "win64" fn(u32, u32)>(base as usize + EFFECT_STOP),
            std::mem::transmute::<usize, extern "win64" fn(u32) -> u8>(base as usize + EFFECT_PLAYS),
        )
    };
    let started = lock(&STARTED).clone();
    let mut stopped = lock(&STOPPED);
    OURS.store(true, Ordering::Relaxed);
    if stop {
        for e in started {
            let (on, menu) = (plays(e.hash) != 0, since.is_some_and(|s| e.at + Duration::from_secs(1) >= s));
            if on && menu {
                stop_fn(e.hash, e.owner);
                stopped.push(e);
            }
        }
    } else {
        for e in stopped.drain(..) {
            start_fn(e.hash, e.owner, e.flag, 1.0, 0);
        }
    }
    OURS.store(false, Ordering::Relaxed);
}

/// Whether the right stick, or a key bound to it, went down since the last frame.
fn pressed() -> bool {
    static WAS_DOWN: AtomicBool = AtomicBool::new(true);
    static KEYS: OnceLock<Vec<u8>> = OnceLock::new();
    let keys = KEYS.get_or_init(|| {
        let bound = crate::mnk::bound_keys().into_iter();
        bound.filter(|b| b.0 == larp_core::pad::PadControl::RightStick).flat_map(|b| b.1).collect()
    });
    // SAFETY: a plain query.
    let key = keys.iter().any(|&vk| (unsafe { GetAsyncKeyState(vk.into()) }) < 0);
    let down = crate::frame::is_the_games() && (key || crate::frame::pads_now().buttons & RIGHT_STICK != 0);
    (down & !WAS_DOWN.swap(down, Ordering::Relaxed)) | CLICKED.swap(false, Ordering::Relaxed)
}

/// Its prompt was clicked with the mouse.
static CLICKED: AtomicBool = AtomicBool::new(false);

/// Its prompt is clicked, which counts as the press in the next frame; `false`: the menu this is for is not open.
pub(crate) fn click() -> bool {
    let open = CAN_HIDE.load(Ordering::Relaxed) && MENU.get().is_some_and(|menu| (menu.open)());
    CLICKED.store(open, Ordering::Relaxed);
    open
}

fn set_opacity(ui: Ui, w: u64, to: u8) {
    // SAFETY: the title's setter (its entry checked at install) on a live widget of it, on the thread that
    // updates its interface.
    unsafe { std::mem::transmute::<usize, extern "win64" fn(u64, u8)>(ui.base as usize + SET_OPACITY)(w, to) };
}

/// A widget with nothing in it that is the backdrop: by its class and how much of the screen it takes.
fn is_backdrop(class: u64, share: f32) -> bool {
    class == AREA_VTABLE && share > 0.95 || class == PICTURE_VTABLE && share > 0.2
}

/// The large pictures and areas under `w` that have nothing in them.
fn backdrop(ui: Ui, w: u64, screen: f32, depth: usize, found: &mut Vec<u64>) {
    if depth > 20 || !ui.object(w) {
        return;
    }
    let children = ui.visible_children(w);
    if children.is_empty() {
        let class = u64_at(w) - ui.base;
        if (class == AREA_VTABLE || class == PICTURE_VTABLE)
            && is_backdrop(class, ui.bounds(w).map_or(0.0, |[_, _, a, b]| a * b / screen))
            && !found.contains(&w)
        {
            found.push(w);
        }
    }
    for c in children {
        backdrop(ui, c, screen, depth + 1, found);
    }
}

/// Since when the game is paused or in a menu.
static SINCE: Mutex<Option<Instant>> = Mutex::new(None);
/// The press found by [`frame_wants`], for the [`frame`] after it.
static PRESSED: AtomicBool = AtomicBool::new(false);

/// Each frame of the title's interface, before its screens are gathered: whether they are needed.
pub(crate) fn frame_wants() -> bool {
    if !CAN_HIDE.load(Ordering::Relaxed) {
        return false;
    }
    let mut since = lock(&SINCE);
    *since = crate::mouselook::menu_or_paused().and_then(|_| since.or_else(|| Some(Instant::now())));
    let (pressed, open) = (pressed(), MENU.get().is_some_and(|menu| (menu.open)()));
    PRESSED.store(pressed && open, Ordering::Relaxed);
    if ON.load(Ordering::Relaxed) { pressed || !open } else { pressed && open }
}

/// Hides what is behind the menu, or puts it back.
pub(crate) fn frame(screens: &Screens) {
    let ui = screens.ui;
    let since = *lock(&SINCE);
    let pressed = PRESSED.swap(false, Ordering::Relaxed);
    let open = MENU.get().is_some_and(|menu| (menu.open)());
    if ON.load(Ordering::Relaxed) {
        if !pressed && open {
            return;
        }
        ON.store(false, Ordering::Relaxed);
        for (w, class, opacity) in std::mem::take(&mut *lock(&HIDDEN)) {
            if u64_at(w) == class && u8_at(w + 0x155) == 1 {
                set_opacity(ui, w, opacity);
            }
        }
        // Not after the menu has closed: the title has ended them itself by then.
        if since.is_some() {
            effects(ui.base, false, None);
        } else {
            lock(&STOPPED).clear();
        }
        tracing::info!(open, "menu see-through: off");
        return;
    }
    if !pressed {
        return;
    }
    let mut found = Vec::new();
    for (top, _) in screens.systems.iter().flatten().flat_map(|&entry| ui.tops(entry)) {
        let Some([_, _, w, h]) = ui.bounds(top) else { continue };
        backdrop(ui, top, w * h, 0, &mut found);
    }
    *lock(&HIDDEN) = found.iter().map(|&w| (w, u64_at(w), u8_at(w + 0x157))).collect();
    for &w in &found {
        set_opacity(ui, w, 0);
    }
    effects(ui.base, true, since);
    tracing::info!(hidden = found.len(), "menu see-through: on");
    ON.store(true, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backdrop_is_the_whole_colour_and_the_large_picture() {
        for (class, share, wanted) in [
            (AREA_VTABLE, 1.0, true),
            (AREA_VTABLE, 0.5, false),
            (PICTURE_VTABLE, 0.6, true),
            (PICTURE_VTABLE, 0.05, false),
            (0x631_4590, 1.0, false),
        ] {
            assert_eq!(is_backdrop(class, share), wanted, "{class:#x} {share}");
        }
    }

    #[test]
    fn an_effect_is_kept_once_for_each_owner_and_only_the_last_ones() {
        let effect = |hash, flag| Effect { at: Instant::now(), hash, owner: 7, flag };
        let mut started = Vec::new();
        note(&mut started, effect(1, 0));
        note(&mut started, effect(1, 5));
        assert_eq!((started.len(), started[0].flag), (1, 5));
        for hash in 0..100 {
            note(&mut started, effect(hash, 0));
        }
        assert_eq!((started.len(), started[0].hash), (64, 36));
    }

    #[test]
    fn without_the_menu_nothing_is_wanted() {
        assert!(!frame_wants());
        assert!(!ON.load(Ordering::Relaxed));
    }
}
