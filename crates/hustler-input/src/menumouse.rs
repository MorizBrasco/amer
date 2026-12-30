//! The mouse on the title's menus and map, ported from Darner's
//! `gameinput.rs` (v2026.12.04.01): the system cursor shows and points.
//!
//! On a menu the item under the cursor is selected (`mouselook`'s screen
//! hook), left click is A, right click B, the wheel the d-pad's up and
//! down, the side buttons the shoulders. On the map the cursor is the map's
//! own: dragging with the left (or middle) button pans it 1:1, the wheel
//! zooms about the cursor, a left click (no drag) is A (a waypoint), right
//! click B, a middle click X.
//!
//! The window's thread feeds it (`window_message`), each frame takes the pad
//! it makes (`pad`), the title's map and menu threads take the cursor, drag
//! and zoom (`mouselook`).

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use crate::menuhover;
use crate::menutabs::{self, ClickOn};
use crate::pad::{A, B, DOWN, LEFT, LEFT_SHOULDER, PadState, RIGHT, RIGHT_SHOULDER, UP, X};

/// What the mouse is for now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UiMode {
    /// The world (or no hooks): not the menus'.
    #[default]
    None,
    Menu,
    Map,
}

/// Drag past this (squared pixels) before the map pans.
const DRAG_THRESHOLD_SQ: i32 = 16;
// WM_MOUSEMOVE carries the button state at the time of the move.
const MK_LBUTTON: usize = 0x0001;
const MK_MBUTTON: usize = 0x0010;
/// Client-pixel motion squared required on the open map before mouse takes over the map cursor
/// (ignores stationary/synthetic `WM_MOUSEMOVE` messages when a gamepad user opens the map).
const MAP_CURSOR_ACTIVATE_SQ: i32 = 4;
/// How long a click's button is pressed.
const PULSE: Duration = Duration::from_millis(80);
/// A frame longer than that shows it anyway, if the click is no older than this.
const LATE: Duration = Duration::from_millis(500);
/// A wheel notch on a menu: pressed this long, then let go this long.
const WHEEL_PULSE: Duration = Duration::from_millis(70);
const WHEEL_GAP: Duration = Duration::from_millis(40);
/// A click on a menu waits this long for what it is on.
const ANSWER: Duration = Duration::from_millis(100);

/// One drag step since the map last took one: where the cursor was and is
/// (normalized to the game's picture), and by how many pixels it moved.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DragStep {
    pub prev_norm: [f32; 2],
    pub cur_norm: [f32; 2],
    pub dx_px: i32,
    pub dy_px: i32,
}

static CURSOR_X: AtomicU32 = AtomicU32::new(0x3f00_0000);
static CURSOR_Y: AtomicU32 = AtomicU32::new(0x3f00_0000);
static HOVER_SEQ: AtomicU64 = AtomicU64::new(0);
static HOVER_TAKEN: AtomicU64 = AtomicU64::new(0);
static MAP_CURSOR_ACTIVE: AtomicBool = AtomicBool::new(false);
static HOLDS: AtomicBool = AtomicBool::new(false);
static ZOOM_WHEEL: AtomicI32 = AtomicI32::new(0);
static DRAG: Mutex<Option<DragStep>> = Mutex::new(None);

/// Where in the window's inside the game's picture is to be seen: left, top, width and height, as parts of it.
static PICTURE: Mutex<[f32; 4]> = Mutex::new([0.0, 0.0, 1.0, 1.0]);

/// The picture lies there from now on, as [`PICTURE`] has it. (Beside it is black.)
pub fn picture_lies(there: [f32; 4]) {
    *lock(&PICTURE) = there;
}

fn lock<T>(m: &'static Mutex<T>) -> MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The cursor, normalized to the game's picture (0..1 each way).
pub fn cursor_norm() -> [f32; 2] {
    [f32::from_bits(CURSOR_X.load(Ordering::Relaxed)), f32::from_bits(CURSOR_Y.load(Ordering::Relaxed))]
}

/// The cursor, if it moved since a menu last took it.
pub fn take_hover_if_moved() -> Option<[f32; 2]> {
    let seq = HOVER_SEQ.load(Ordering::Acquire);
    (HOVER_TAKEN.swap(seq, Ordering::AcqRel) != seq).then(cursor_norm)
}

/// The cursor moved on a menu, and nothing has looked at it since. (Not while an arrow, a prompt or a bar is held: the row it belongs to stays the selected one.)
pub(crate) fn hover_waits() -> bool {
    !HOLDS.load(Ordering::Relaxed) && HOVER_TAKEN.load(Ordering::Acquire) != HOVER_SEQ.load(Ordering::Acquire)
}

/// The map's cursor follows the mouse (it moved, clicked or scrolled on the map).
pub fn map_cursor_active() -> bool {
    MAP_CURSOR_ACTIVE.load(Ordering::Relaxed)
}

pub fn set_map_cursor_active(on: bool) {
    MAP_CURSOR_ACTIVE.store(on, Ordering::Relaxed);
}

/// The wheel's delta on the map since it was last taken (positive: in).
pub fn take_zoom_wheel() -> i32 {
    ZOOM_WHEEL.swap(0, Ordering::AcqRel)
}

/// The drag since it was last taken.
pub fn take_drag() -> Option<DragStep> {
    lock(&DRAG).take()
}

fn clear_map_inputs() {
    ZOOM_WHEEL.store(0, Ordering::Relaxed);
    *lock(&DRAG) = None;
}

/// Discard any gesture interrupted by focus loss or a panel of ours.
pub(super) fn cancel() {
    lock(&UI).sync(UiMode::None);
}

/// Real host gamepad input arrived: yield the map cursor back to the controller
/// immediately so a resting Windows cursor never blocks gamepad map navigation.
pub(super) fn on_pad_activity() {
    let was_cursor = MAP_CURSOR_ACTIVE.swap(false, Ordering::Relaxed);
    let had_wheel = ZOOM_WHEEL.swap(0, Ordering::Relaxed) != 0;
    if !was_cursor && !had_wheel {
        return;
    }
    let mut ui = lock(&UI);
    let mode = ui.mode;
    *ui = Ui { mode, ..Default::default() };
    *lock(&DRAG) = None;
}

#[derive(Clone, Copy, Debug, Default)]
struct Held {
    down: bool,
    origin: (i32, i32),
    last: (i32, i32),
    origin_norm: [f32; 2],
    last_norm: [f32; 2],
    dragged: bool,
}

impl Held {
    fn release(&mut self) -> bool {
        let was = std::mem::take(self);
        was.down && !was.dragged
    }

    fn press(&mut self, at: (i32, i32), norm: [f32; 2]) {
        *self = Held { down: true, origin: at, last: at, origin_norm: norm, last_norm: norm, dragged: false };
    }

    /// The pixels moved and the step's start, `None` short of a drag.
    fn moved(&mut self, at: (i32, i32), norm: [f32; 2]) -> Option<((i32, i32), [f32; 2])> {
        if !self.down {
            return None;
        }
        let from = if self.dragged {
            (self.last, self.last_norm)
        } else {
            let (dx, dy) = (at.0 - self.origin.0, at.1 - self.origin.1);
            if dx * dx + dy * dy < DRAG_THRESHOLD_SQ {
                return None;
            }
            self.dragged = true;
            (self.origin, self.origin_norm)
        };
        self.last = at;
        self.last_norm = norm;
        Some(((at.0 - from.0.0, at.1 - from.0.1), from.1))
    }
}

/// A click's button, since when, and whether a frame had it.
#[derive(Debug)]
struct Pulse {
    button: u32,
    at: Instant,
    shown: bool,
}

#[derive(Debug, Default)]
struct Ui {
    mode: UiMode,
    last_xy: Option<(i32, i32)>,
    lmb: Held,
    mmb: Held,
    rmb: bool,
    xb1: bool,
    xb2: bool,
    pulses: Vec<Pulse>,
    wheel_steps: i32,
    wheel_rest: i32,
    /// The wheel's press: up or down, and since when; then a gap until.
    wheel_now: Option<(bool, Instant)>,
    wheel_free_at: Option<Instant>,
    /// A left click on a menu whose place is still looked up: when, and where.
    asked: Option<(Instant, (i32, i32), [f32; 2])>,
    /// The presses of a click on a menu's tab.
    tabs: Option<menutabs::Presses>,
    /// The mouse is held on an arrow of a row's value or on a prompt: its button of the pad.
    holds: u32,
    /// The mouse holds the bar of a row's value.
    bar: bool,
}

static UI: Mutex<Ui> = Mutex::new(Ui {
    mode: UiMode::None,
    last_xy: None,
    lmb: Held { down: false, origin: (0, 0), last: (0, 0), origin_norm: [0.5; 2], last_norm: [0.5; 2], dragged: false },
    mmb: Held { down: false, origin: (0, 0), last: (0, 0), origin_norm: [0.5; 2], last_norm: [0.5; 2], dragged: false },
    rmb: false,
    xb1: false,
    xb2: false,
    pulses: Vec::new(),
    wheel_steps: 0,
    wheel_rest: 0,
    wheel_now: None,
    wheel_free_at: None,
    asked: None,
    tabs: None,
    holds: 0,
    bar: false,
});

impl Ui {
    fn poll_buttons(&mut self, buttons_held: u32) {
        let held = |vk: u32| buttons_held & (1 << vk) != 0;
        // A map click is emitted on button-up. The physical poll can see
        // a release before the window receives that message (#218,
        // @hodenbaer in #1201). Use the message order for map gestures.
        if self.mode != UiMode::Map && !held(1) {
            self.lmb = Held::default();
            self.holds = 0;
            if std::mem::take(&mut self.bar) {
                menuhover::let_go();
            }
        }
        if !held(2) {
            self.rmb = false;
        }
        if !held(5) {
            self.xb1 = false;
        }
        if !held(6) {
            self.xb2 = false;
        }
    }

    fn map_move_buttons(&mut self, wparam: usize) {
        // If a release was lost outside the client area, the next move
        // must not drag the map or finish the old click.
        if wparam & MK_LBUTTON == 0 {
            self.lmb = Held::default();
        }
        if wparam & MK_MBUTTON == 0 {
            self.mmb = Held::default();
        }
    }

    fn note_move_xy(&mut self, x: i32, y: i32) -> bool {
        match self.last_xy {
            None => {
                self.last_xy = Some((x, y));
                false
            }
            Some((lx, ly)) => {
                let (dx, dy) = (x - lx, y - ly);
                if dx * dx + dy * dy >= MAP_CURSOR_ACTIVATE_SQ {
                    self.last_xy = Some((x, y));
                    true
                } else {
                    false
                }
            }
        }
    }

    /// A left click on the tab that many to the right of the selected one; one while an earlier one still moves is left out.
    fn click_tab(&mut self, steps: i32, now: Instant) {
        if self.tabs.is_none_or(|t| t.buttons(now).is_none()) {
            self.tabs = Some(menutabs::Presses::new(steps, now));
        }
    }

    /// The click that was looked up: on a tab its presses, on an arrow left or right, on a prompt its button, else A (also if no `answer` comes in time).
    fn clicked(&mut self, answer: Option<ClickOn>, held: bool, now: Instant) {
        let Some((since, at, norm)) = self.asked else { return };
        match answer {
            Some(ClickOn::Tab | ClickOn::Nothing) => {}
            Some(ClickOn::Bar) => {
                self.bar = held;
                if !held {
                    menuhover::let_go();
                }
            }
            Some(ClickOn::TabsAway(steps)) => self.click_tab(steps, now),
            Some(on @ (ClickOn::Less | ClickOn::More | ClickOn::Press(_))) => {
                let button = match on {
                    ClickOn::Press(button) => button,
                    ClickOn::Less => LEFT,
                    _ => RIGHT,
                };
                self.holds = if held { button } else { 0 };
                self.pulse(button);
            }
            None if now.saturating_duration_since(since) < ANSWER => return,
            _ => {
                menutabs::forget();
                if held {
                    self.lmb.press(at, norm);
                }
                self.pulse(A);
            }
        }
        self.asked = None;
    }

    fn pulse(&mut self, button: u32) {
        self.pulses.retain(|p| p.button != button);
        self.pulses.push(Pulse { button, at: Instant::now(), shown: false });
    }

    /// The clicks' buttons in the frame made at `now`.
    fn pulsed(&mut self, now: Instant) -> u32 {
        self.pulses.retain(|p| now.saturating_duration_since(p.at) < if p.shown { PULSE } else { LATE });
        self.pulses.iter_mut().fold(0, |all, p| {
            p.shown = true;
            all | p.button
        })
    }

    /// Follows the mode: a new mode starts clean (a button held across
    /// the change is never a click in it).
    fn sync(&mut self, mode: UiMode) {
        if self.mode != mode {
            *self = Ui { mode, ..Default::default() };
            clear_map_inputs();
            menutabs::forget();
            menuhover::forget();
            if mode != UiMode::Map {
                set_map_cursor_active(false);
            }
        }
    }
}

fn client(hwnd: *mut std::ffi::c_void) -> Option<(i32, i32)> {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: a plain query on a window of this process.
    (unsafe { wm::GetClientRect(hwnd, &mut rect) } != 0 && rect.right > 0 && rect.bottom > 0)
        .then_some((rect.right, rect.bottom))
}

/// A place in a window of `size`, normalized to the picture, which lies `there` ([`PICTURE`]).
fn norm_at(x: i32, y: i32, size: (i32, i32), there: [f32; 4]) -> [f32; 2] {
    let [left, top, width, height] = there;
    [((x as f32 / size.0 as f32 - left) / width).clamp(0.0, 1.0), ((y as f32 / size.1 as f32 - top) / height).clamp(0.0, 1.0)]
}

/// The messages the menus do not take while the input is held out: a press or
/// a wheel turn then would queue a pulse, or leave a button held, that presses
/// the title's buttons afterwards. A button pressed then is not held after it;
/// its release is still taken.
fn ignored_while_held_out(message: u32) -> bool {
    matches!(
        message,
        wm::WM_LBUTTONDOWN | wm::WM_RBUTTONDOWN | wm::WM_MBUTTONDOWN | wm::WM_XBUTTONDOWN | wm::WM_MOUSEWHEEL
    )
}

/// A window message while the mouse is the menus' (`mode` not `None`):
/// the cursor's position, clicks, drags and the wheel. Returns whether it
/// was taken (the bindings do not see it).
pub(super) fn window_message(mode: UiMode, hwnd: *mut std::ffi::c_void, message: u32, wparam: usize, lparam: isize) -> bool {
    let mut ui = lock(&UI);
    ui.sync(mode);
    if mode == UiMode::None {
        return false;
    }
    if crate::held_out() && ignored_while_held_out(message) {
        return true;
    }
    let at = ((lparam & 0xffff) as u16 as i16 as i32, ((lparam >> 16) & 0xffff) as u16 as i16 as i32);
    let size = client(hwnd);
    let norm = size.map_or_else(cursor_norm, |s| norm_at(at.0, at.1, s, *lock(&PICTURE)));
    let place = |norm: [f32; 2]| {
        let moved = cursor_norm() != norm;
        CURSOR_X.store(norm[0].to_bits(), Ordering::Relaxed);
        CURSOR_Y.store(norm[1].to_bits(), Ordering::Relaxed);
        if moved {
            HOVER_SEQ.fetch_add(1, Ordering::AcqRel);
        }
    };
    let map = mode == UiMode::Map;
    match message {
        wm::WM_MOUSEMOVE => {
            if map {
                ui.map_move_buttons(wparam);
                let already_active = map_cursor_active();
                let moved_enough = ui.note_move_xy(at.0, at.1);
                if !already_active && !moved_enough && !ui.lmb.down && !ui.mmb.down {
                    return false;
                }
                if size.is_some() {
                    place(norm);
                }
                set_map_cursor_active(true);
                let step = ui.lmb.moved(at, norm).or_else(|| ui.mmb.moved(at, norm));
                if let Some(((dx, dy), prev)) = step {
                    let mut drag = lock(&DRAG);
                    match drag.as_mut() {
                        Some(s) => {
                            s.cur_norm = norm;
                            s.dx_px = s.dx_px.saturating_add(dx);
                            s.dy_px = s.dy_px.saturating_add(dy);
                        }
                        None => *drag = Some(DragStep { prev_norm: prev, cur_norm: norm, dx_px: dx, dy_px: dy }),
                    }
                }
            } else if size.is_some() {
                // The first message of a menu says where the cursor is, not that a hand moved it: that would take the selection from a pad.
                if ui.last_xy.replace(at).is_none() && menuhover::enabled() {
                    CURSOR_X.store(norm[0].to_bits(), Ordering::Relaxed);
                    CURSOR_Y.store(norm[1].to_bits(), Ordering::Relaxed);
                } else {
                    place(norm);
                }
            }
        }
        wm::WM_LBUTTONDOWN => {
            place(norm);
            if !map && menutabs::ask() {
                // On a tab it is not A as well: that would press the row that is selected.
                ui.asked = Some((Instant::now(), at, norm));
                return true;
            }
            ui.lmb.press(at, norm);
            if map {
                ui.last_xy = Some(at);
                set_map_cursor_active(true);
            } else {
                ui.pulse(A);
            }
        }
        wm::WM_LBUTTONUP => {
            if ui.lmb.release() && map {
                ui.pulse(A);
            }
        }
        wm::WM_MBUTTONDOWN if map => {
            place(norm);
            ui.last_xy = Some(at);
            set_map_cursor_active(true);
            ui.mmb.press(at, norm);
        }
        wm::WM_MBUTTONUP if map => {
            if ui.mmb.release() {
                ui.pulse(X);
            }
        }
        wm::WM_MBUTTONDOWN | wm::WM_MBUTTONUP => {}
        wm::WM_RBUTTONDOWN => {
            if map {
                set_map_cursor_active(true);
            }
            ui.rmb = true;
            ui.pulse(B);
        }
        wm::WM_RBUTTONUP => ui.rmb = false,
        wm::WM_XBUTTONDOWN | wm::WM_XBUTTONUP => {
            let down = message == wm::WM_XBUTTONDOWN;
            let (held, button) =
                if (wparam >> 16) & 0xffff == 2 { (&mut ui.xb2, RIGHT_SHOULDER) } else { (&mut ui.xb1, LEFT_SHOULDER) };
            *held = down;
            if down {
                ui.pulse(button);
            }
        }
        wm::WM_MOUSEWHEEL => {
            let delta = i32::from((wparam >> 16) as u16 as i16);
            if map && crate::mouselook::map_zoom_hooked() {
                set_map_cursor_active(true);
                ZOOM_WHEEL.fetch_add(delta, Ordering::Relaxed);
            } else {
                ui.wheel_rest += delta;
                let notches = ui.wheel_rest / 120;
                ui.wheel_rest %= 120;
                ui.wheel_steps = (ui.wheel_steps + notches).clamp(-16, 16);
                if notches != 0 && !map {
                    menuhover::wheel_moved();
                }
            }
        }
        _ => return false,
    }
    true
}

/// The pad the mouse makes on the menus now; `buttons` the mouse buttons
/// held now (bits by virtual key), so a release the window missed lets go.
pub(super) fn pad(mode: UiMode, buttons_held: u32) -> PadState {
    let mut ui = lock(&UI);
    ui.sync(mode);
    if mode == UiMode::None {
        return PadState::default();
    }
    ui.poll_buttons(buttons_held);
    let now = Instant::now();
    if ui.asked.is_some() {
        ui.clicked(menutabs::answer(), buttons_held & 2 != 0, now);
    }
    let mut buttons = ui.pulsed(now) | ui.holds;
    HOLDS.store(ui.holds != 0 || ui.bar, Ordering::Relaxed);
    if mode == UiMode::Menu && ui.lmb.down {
        buttons |= A;
    }
    if ui.rmb {
        buttons |= B;
    }
    match ui.tabs.map(|t| t.buttons(now)) {
        Some(Some(pressed)) => buttons |= pressed,
        _ => ui.tabs = None,
    }
    if ui.xb1 {
        buttons |= LEFT_SHOULDER;
    }
    if ui.xb2 {
        buttons |= RIGHT_SHOULDER;
    }
    // The wheel: one press per notch, a gap between.
    if let Some((_, since)) = ui.wheel_now
        && now.duration_since(since) >= WHEEL_PULSE
    {
        ui.wheel_now = None;
        ui.wheel_free_at = Some(now + WHEEL_GAP);
    }
    if ui.wheel_now.is_none() && ui.wheel_steps != 0 && ui.wheel_free_at.is_none_or(|t| now >= t) {
        let up = ui.wheel_steps > 0;
        ui.wheel_steps -= if up { 1 } else { -1 };
        ui.wheel_now = Some((up, now));
    }
    let mut pad = PadState { buttons, ..Default::default() };
    if let Some((up, _)) = ui.wheel_now {
        match mode {
            UiMode::Menu => pad.buttons |= if up { UP } else { DOWN },
            // The map without the zoom hook: the triggers zoom.
            _ => {
                if up {
                    pad.right_trigger = 1.0;
                } else {
                    pad.left_trigger = 1.0;
                }
            }
        }
    }
    pad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poll_before_the_map_receives_button_up_must_not_lose_the_click() {
        let mut ui = Ui { mode: UiMode::Map, ..Default::default() };
        ui.lmb.press((100, 100), [0.5; 2]);
        ui.mmb.press((100, 100), [0.5; 2]);
        // The poll sees the physical release before Windows dispatches either up message.
        ui.poll_buttons(0);
        assert!(ui.lmb.release());
        assert!(ui.mmb.release());
        assert!(!ui.lmb.release());
        assert!(!ui.mmb.release());
    }

    #[test]
    fn queued_drag_and_missed_release_do_not_set_waypoints() {
        let mut ui = Ui { mode: UiMode::Map, ..Default::default() };
        ui.lmb.press((100, 100), [0.5; 2]);
        ui.poll_buttons(0);
        ui.map_move_buttons(MK_LBUTTON);
        assert!(ui.lmb.moved((120, 120), [0.6; 2]).is_some());
        assert!(!ui.lmb.release());

        ui.lmb.press((100, 100), [0.5; 2]);
        ui.mmb.press((100, 100), [0.5; 2]);
        ui.map_move_buttons(0);
        assert!(ui.lmb.moved((120, 120), [0.6; 2]).is_none());
        assert!(ui.mmb.moved((120, 120), [0.6; 2]).is_none());
        assert!(!ui.lmb.release());
        assert!(!ui.mmb.release());
    }

    #[test]
    fn the_cursor_goes_by_where_the_picture_lies() {
        let whole = [0.0, 0.0, 1.0, 1.0];
        assert_eq!(norm_at(960, 270, (1920, 1080), whole), [0.5, 0.25]);
        // A window twice as wide as its picture: a quarter is black on either side, and nothing is pointed at there but the picture's edge.
        let middle = [0.25, 0.0, 0.5, 1.0];
        let at = |x, y| norm_at(x, y, (5120, 1440), middle);
        assert_eq!([at(1280, 0), at(2560, 720), at(3200, 1440)], [[0.0, 0.0], [0.5, 0.5], [0.75, 1.0]]);
        assert_eq!([at(100, 720), at(5000, 720)], [[0.0, 0.5], [1.0, 0.5]]);
    }

    #[test]
    fn menu_hold_still_ends_even_when_button_up_is_lost() {
        let mut ui = Ui { mode: UiMode::Menu, ..Default::default() };
        ui.lmb.press((100, 100), [0.5; 2]);
        ui.poll_buttons(0);
        assert!(!ui.lmb.down);
    }

    #[test]
    fn presses_and_the_wheel_are_a_panels_but_releases_are_not() {
        for down in [wm::WM_LBUTTONDOWN, wm::WM_RBUTTONDOWN, wm::WM_MBUTTONDOWN, wm::WM_XBUTTONDOWN, wm::WM_MOUSEWHEEL] {
            assert!(ignored_while_held_out(down));
        }
        for other in [wm::WM_LBUTTONUP, wm::WM_RBUTTONUP, wm::WM_MBUTTONUP, wm::WM_XBUTTONUP, wm::WM_MOUSEMOVE] {
            assert!(!ignored_while_held_out(other));
        }
    }

    #[test]
    fn a_click_on_a_tab_waits_for_the_one_before() {
        let mut ui = Ui { mode: UiMode::Menu, ..Default::default() };
        let now = Instant::now();
        let pressed = |ui: &Ui, ms| ui.tabs.and_then(|t| t.buttons(now + Duration::from_millis(ms)));
        ui.click_tab(1, now);
        ui.click_tab(-3, now + Duration::from_millis(60));
        assert_eq!([pressed(&ui, 60), pressed(&ui, 100)], [Some(0), None]);
        ui.click_tab(-3, now + Duration::from_millis(100));
        assert_eq!(pressed(&ui, 100), Some(LEFT_SHOULDER));
        // A menu that closes ends it.
        ui.sync(UiMode::None);
        assert_eq!(pressed(&ui, 100), None);
    }

    #[test]
    fn a_click_is_a_tab_s_or_a_and_a_late_answer_is_not_waited_for() {
        let now = Instant::now();
        let asked = || Ui { mode: UiMode::Menu, asked: Some((now, (5, 5), [0.5; 2])), ..Default::default() };
        let after = |answer, held, ms| {
            let mut ui = asked();
            ui.clicked(answer, held, now + Duration::from_millis(ms));
            (ui.asked.is_some(), ui.tabs.is_some(), ui.pulses.len(), ui.lmb.down)
        };
        use ClickOn::{Row, Tab, TabsAway};
        assert_eq!(after(None, true, 20), (true, false, 0, false), "it waits");
        assert_eq!(after(Some(TabsAway(2)), true, 20), (false, true, 0, false), "a tab");
        assert_eq!(after(Some(Tab), true, 20), (false, false, 0, false), "a tab the title went to");
        assert_eq!(after(Some(Row), true, 20), (false, false, 1, true), "a row, held");
        assert_eq!(after(Some(Row), false, 20), (false, false, 1, false), "a row, let go");
        assert_eq!(after(None, false, 100), (false, false, 1, false), "nobody answers");
    }

    #[test]
    fn an_arrow_is_pressed_as_long_as_the_mouse_is() {
        let now = Instant::now();
        for (on, button) in [(ClickOn::Less, LEFT), (ClickOn::More, RIGHT)] {
            let mut ui = Ui { mode: UiMode::Menu, asked: Some((now, (5, 5), [0.5; 2])), ..Default::default() };
            ui.clicked(Some(on), true, now);
            assert_eq!((ui.holds, ui.pulses[0].button, ui.lmb.down), (button, button, false), "not A as well");
            ui.poll_buttons(1 << 1);
            assert_eq!(ui.holds, button);
            ui.poll_buttons(0);
            assert_eq!(ui.holds, 0);
        }
    }

    #[test]
    fn a_prompt_is_its_button_for_as_long_as_the_mouse_is_held() {
        let now = Instant::now();
        let mut ui = Ui { mode: UiMode::Menu, asked: Some((now, (5, 5), [0.5; 2])), ..Default::default() };
        ui.clicked(Some(ClickOn::Press(X)), true, now);
        ui.poll_buttons(1 << 1);
        assert_eq!((ui.holds, ui.lmb.down), (X, false), "not A as well");
        assert_eq!(ui.pulsed(now), X);
        ui.poll_buttons(0);
        assert_eq!(ui.holds, 0);
        let mut ui = Ui { mode: UiMode::Menu, asked: Some((now, (5, 5), [0.5; 2])), ..Default::default() };
        ui.clicked(Some(ClickOn::Nothing), true, now);
        assert_eq!((ui.holds, ui.pulsed(now), ui.asked.is_none()), (0, 0, true));
    }

    #[test]
    fn a_bar_is_held_until_the_mouse_lets_go() {
        let now = Instant::now();
        let mut ui = Ui { mode: UiMode::Menu, asked: Some((now, (5, 5), [0.5; 2])), ..Default::default() };
        ui.clicked(Some(ClickOn::Bar), true, now);
        assert_eq!((ui.bar, ui.pulses.len(), ui.lmb.down), (true, 0, false), "no button of the pad");
        ui.poll_buttons(1 << 1);
        assert!(ui.bar);
        ui.poll_buttons(0);
        assert!(!ui.bar);
    }

    #[test]
    fn a_click_lasts_and_no_frame_is_too_long_for_it() {
        let mut ui = Ui { mode: UiMode::Menu, ..Default::default() };
        ui.pulse(A);
        let clicked = ui.pulses[0].at;
        let after = |ui: &mut Ui, ms| ui.pulsed(clicked + Duration::from_millis(ms));
        assert_eq!([after(&mut ui, 10), after(&mut ui, 79), after(&mut ui, 81)], [A, A, 0]);
        ui.pulse(B);
        let clicked = ui.pulses[0].at;
        let after = |ui: &mut Ui, ms| ui.pulsed(clicked + Duration::from_millis(ms));
        assert_eq!([after(&mut ui, 300), after(&mut ui, 316)], [B, 0]);
        ui.pulse(B);
        assert_eq!(after(&mut ui, 5000), 0);
    }

    #[test]
    fn stationary_mouse_does_not_steal_map_cursor_and_pad_yields_it_back() {
        let mut ui = Ui::default();
        assert!(!ui.note_move_xy(500, 300));
        assert!(!ui.note_move_xy(500, 300));
        assert!(!ui.note_move_xy(501, 300));
        assert!(ui.note_move_xy(503, 300));

        set_map_cursor_active(true);
        ZOOM_WHEEL.store(120, Ordering::Relaxed);
        on_pad_activity();
        assert!(!map_cursor_active());
        assert_eq!(ZOOM_WHEEL.load(Ordering::Relaxed), 0);
    }
}
