//! What the mouse points at in the title's menus is selected, and a click presses it (`LARP_MENU_HOVER=1`): in every menu that is made of the
//! title's focus trees, ours among them.
//!
//! The hover of [`crate::mouselook`] sits at a loop over the screens that runs when a message with a pointer comes, which the menus hardly ever
//! get. This one looks once a frame ([`crate::uiscreens`]), as larp frontier's `menu_pointer = hover` does (`apps/larp/src/native_input.rs` on
//! `prior-base`), after Darner's (GPL-3.0, TrustNo1): its way through the trees, its checks and its rules are kept. Reads are copies that fail where
//! no memory is, and the title's own functions are only called on objects of its own classes.
//!
//! * Only when the mouse has moved, and the screens have held still for a moment: a tree that is being built is not walked.
//! * What the wheel has selected stands until the mouse really moves.
//! * A click selects what it is on first, and is the A button in the frame after that ([`crate::menumouse`]); on one of the two arrows of a row's
//!   value it is the pad's left or right, and the bar of one goes where the mouse is until that lets go ([`pulled`]).
//! * A click where nothing can be selected may be on a button prompt ([`crate::menuprompts`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::menumouse as mm;
use crate::menuprompts;
use crate::menutabs::ClickOn;
use crate::mouselook::{self as fwui, HitTarget, UiMode};
use crate::uiscreens::{Entry, Screens, Ui, holds, pointer, u8_at, u16_at, u32_at, u64_at};

/// The screens have been the same for so long.
const STILL: Duration = Duration::from_millis(120);
/// How far the mouse has to go (a part of the window) before the wheel's choice is given up.
const REALLY: f32 = 0.012;
/// What every row that can be selected has among its children: the area behind it that lights up, and that of a round icon.
const ROW_LIGHT: u64 = 0x61a_0f90;
const ICON_LIGHT: u64 = 0x61a_7660;
/// The title's bar (it has a value and a greatest one), and its texts.
const BAR: u64 = 0x619_f340;
const TEXT: u64 = 0x61a_2c90;

/// Whether the change is on.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_MENU_HOVER").is_some_and(|v| v == "1"))
}

/// The title's functions are the ones known.
static READY: AtomicBool = AtomicBool::new(false);

/// The bar of a row's value that the mouse holds.
#[derive(Clone, Copy, Debug)]
struct Held {
    row: i32,
    /// Where it begins and ends across the window.
    ends: [f32; 2],
    since: Instant,
    /// When the mouse let go, and where.
    let_go: Option<(Instant, f32)>,
}

static HELD: Mutex<Option<Held>> = Mutex::new(None);
/// So long after the mouse has let go the last place still counts: a short click may be over before the screen has selected the row.
const AFTER: Duration = Duration::from_millis(250);

/// Where the mouse holds the bar of a row's value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pulled {
    /// The row's number in its list, headings counted.
    pub row: i32,
    /// How far along the bar: 0 to 1.
    pub to: f32,
    pub since: Instant,
}

/// The bar the mouse holds now. Its row's owner (the Settings screen) sets the value.
pub fn pulled() -> Option<Pulled> {
    let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
    let now = held.as_ref().and_then(|h| h.at(mm::cursor_norm()[0], Instant::now()));
    if now.is_none() {
        *held = None;
    }
    now
}

impl Held {
    fn at(&self, cursor: f32, now: Instant) -> Option<Pulled> {
        let x = match self.let_go {
            Some((when, _)) if now.saturating_duration_since(when) >= AFTER => return None,
            Some((_, x)) => x,
            None => cursor,
        };
        let [from, to] = self.ends;
        Some(Pulled { row: self.row, to: ((x - from) / (to - from)).clamp(0.0, 1.0), since: self.since })
    }
}

/// The mouse lets go of the bar.
pub(crate) fn let_go() {
    if let Some(held) = HELD.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
        held.let_go = held.let_go.or(Some((Instant::now(), mm::cursor_norm()[0])));
    }
}

/// The menu is gone.
pub(crate) fn forget() {
    *HELD.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

#[derive(Default)]
struct State {
    /// The screens as they were last, and since when.
    screens: Option<(u64, Instant)>,
    /// Where the mouse was when the wheel (or a card at the edge) moved the list.
    held_at: Option<[f32; 2]>,
    /// The list and the row asked for last.
    asked: Option<(u64, i32)>,
}

static STATE: Mutex<State> = Mutex::new(State { screens: None, held_at: None, asked: None });

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// # Safety
/// `base` is where the program of this build is mapped, and nothing of it runs yet.
pub(crate) unsafe fn install(base: usize) -> bool {
    if !enabled() {
        return false;
    }
    let known = fwui::menus_code_expected(base);
    READY.store(known, Ordering::Release);
    if known {
        tracing::info!("menu mouse: what it points at is selected, looked at once a frame (LARP_MENU_HOVER)");
    } else {
        tracing::warn!("menu mouse: the menus' code is not as expected; nothing is selected by pointing at it");
    }
    known
}

/// The mouse has moved on a menu since it was last looked at.
pub(crate) fn wants() -> bool {
    READY.load(Ordering::Acquire) && mm::hover_waits() && fwui::ui_mode() == UiMode::Menu
}

/// The wheel moves the selection: it stands until the mouse does.
pub(crate) fn wheel_moved() {
    if enabled() {
        let mut state = state();
        state.held_at = Some(mm::cursor_norm());
        state.asked = None;
    }
}

/// Selects what is under the mouse, on the interface's thread; `click`: the mouse is pressed there, so it need not have moved, and what that is on
/// is asked for.
pub(crate) fn frame(screens: &Screens, click: bool) -> ClickOn {
    let on_foot = click && at_the_foot() && READY.load(Ordering::Acquire) && fwui::ui_mode() == UiMode::Menu;
    // (A second click on *Back* may come before the next screen has held still: it is not to be the A button there.)
    let prompt = if on_foot { menuprompts::look(screens) } else { None };
    prompt.or_else(|| pointed_at(screens, click)).unwrap_or(ClickOn::Row)
}

fn at_the_foot() -> bool {
    mm::cursor_norm()[1] > menuprompts::FOOT
}

fn pointed_at(screens: &Screens, click: bool) -> Option<ClickOn> {
    if !READY.load(Ordering::Acquire) || fwui::ui_mode() != UiMode::Menu {
        return None;
    }
    let entries: Vec<Entry> = screens.systems.iter().flatten().copied().collect();
    if !held_still(&entries, Instant::now()) {
        return None;
    }
    let moved = mm::take_hover_if_moved();
    let cursor = moved.or_else(|| click.then(mm::cursor_norm))?;
    {
        let mut state = state();
        if !click && state.held_at.is_some_and(|at| !really_moved(at, cursor)) {
            return None;
        }
        state.held_at = None;
    }
    let ui = screens.ui;
    let mut best: Option<Best> = None;
    for entry in entries {
        for (object, manager, root) in ui.focus_trees(entry) {
            let point: [f32; 2] = match ui.bounds(ui.top(root)) {
                Some([x, y, w, h]) => [x + cursor[0] * w, y + cursor[1] * h],
                None => cursor,
            };
            Walk { ui, kind: if manager { &MANAGER } else { &CONTROLLER }, root: object, point }.node(object, 0, &mut best);
        }
    }
    let Some(best) = best else { return if click && !at_the_foot() { menuprompts::look(screens) } else { None } };
    if best.cut {
        // A card half outside its row is brought in: that is not to go on under a mouse that stands still.
        state().held_at = Some(cursor);
    }
    select(ui, best.on, click);
    let row = ui.bounds(best.widget).filter(|_| click)?;
    let (mut parts, mut left) = (Vec::new(), 400);
    ends(ui, best.widget, 0, &mut left, &mut parts);
    let rects = |of: &dyn Fn(u64) -> bool| parts.iter().filter(|p| of(p.0)).map(|p| p.1).collect::<Vec<_>>();
    let mut on = arrow(row, &rects(&|class| class != BAR), best.point);
    if let (None, On::Row { id, .. }) = (on, best.on)
        && let Some(track) = bar(row, &rects(&|class| class == BAR), &rects(&|class| class != BAR && class != TEXT), best.point)
        && let Some([x, _, w, _]) = ui.bounds(ui.top(best.widget))
    {
        let ends = [track[0], track[0] + track[2]].map(|at| (at - x) / w);
        *HELD.lock().unwrap_or_else(PoisonError::into_inner) = Some(Held { row: id, ends, since: Instant::now(), let_go: None });
        on = Some(ClickOn::Bar);
    }
    on
}

/// The visible widgets under `widget` that have none under them, and the bars: their classes, and where they are.
fn ends(ui: Ui, widget: u64, depth: usize, left: &mut u32, found: &mut Vec<(u64, [f32; 4])>) {
    if depth > 12 || *left == 0 {
        return;
    }
    *left -= 1;
    let children = ui.visible_children(widget);
    let class = u64_at(widget).wrapping_sub(ui.base);
    if children.is_empty() || class == BAR {
        found.extend(ui.bounds(widget).map(|rect| (class, rect)));
    }
    for child in children {
        ends(ui, child, depth + 1, left, found);
    }
}

/// The bar of a row's value, if the mouse is on it: one of the title's `bars`, else the longest thing in the right half of the row that is much longer
/// than a switch and not as long as the row (its light and the line under it are).
fn bar(row: [f32; 4], bars: &[[f32; 4]], others: &[[f32; 4]], point: [f32; 2]) -> Option<[f32; 4]> {
    let [x, _, wide, tall] = row;
    let may_be = |p: &&[f32; 4]| p[2] >= 1.5 * tall && p[2] <= 0.6 * wide && p[3] <= 0.6 * tall && p[0] >= x + 0.4 * wide;
    let longest = |of: &[[f32; 4]]| of.iter().filter(may_be).max_by(|a, b| a[2].total_cmp(&b[2])).copied();
    let track = longest(bars).or_else(|| longest(others))?;
    let room = 0.2 * tall;
    (holds(row, point) && point[0] >= track[0] - room && point[0] <= track[0] + track[2] + room).then_some(track)
}

/// Which arrow of a row's value is under the mouse: `parts` are what the row is made of. The arrows are the last two things in it: alike, on one line,
/// near each other, and nothing else is there or like them (a switch's knob lies on its track; stars and other icons are more than two).
fn arrow(row: [f32; 4], parts: &[[f32; 4]], point: [f32; 2]) -> Option<ClickOn> {
    let tall = row[3];
    let middle = |r: [f32; 4]| [r[0] + r[2] / 2.0, r[1] + r[3] / 2.0];
    let near = |a: f32, b: f32| (a - b).abs() <= 2.0 + 0.02 * tall;
    let same_place = |a: [f32; 4], b: [f32; 4]| near(middle(a)[0], middle(b)[0]) && near(middle(a)[1], middle(b)[1]);
    let mut small: Vec<[f32; 4]> = Vec::new();
    for &part in parts.iter().filter(|p| p[2] <= tall && p[3] <= tall * 1.1) {
        // (One arrow may be more than one picture.)
        if !small.iter().any(|&s| same_place(s, part)) {
            small.push(part);
        }
    }
    small.sort_by(|a, b| middle(*a)[0].total_cmp(&middle(*b)[0]));
    let &[.., less, more] = &small[..] else { return None };
    let alike = |a: [f32; 4], b: [f32; 4]| near(a[2], b[2]) && near(a[3], b[3]) && near(middle(a)[1], middle(b)[1]);
    let apart = middle(more)[0] - middle(less)[0];
    let two = small.iter().filter(|&&s| alike(s, more)).count() == 2;
    let beside = apart >= 0.8 * more[2] && apart <= 1.5 * tall && middle(less)[0] > row[0] + row[2] / 2.0;
    if !alike(less, more) || !two || !beside {
        return None;
    }
    let between = f32::midpoint(middle(less)[0], middle(more)[0]);
    let room = (apart / 2.0).max(more[2] / 2.0);
    let on = holds(row, point) && point[0] >= middle(less)[0] - room && point[0] <= middle(more)[0] + room;
    on.then_some(if point[0] < between { ClickOn::Less } else { ClickOn::More })
}

fn really_moved(from: [f32; 2], to: [f32; 2]) -> bool {
    (from[0] - to[0]).abs() >= REALLY || (from[1] - to[1]).abs() >= REALLY
}

/// Whether the screens have been the same ones for [`STILL`].
fn held_still(entries: &[Entry], now: Instant) -> bool {
    let sum = entries.iter().fold(0xcbf2_9ce4_8422_2325_u64, |sum, e| {
        let first = u64_at(e.at);
        [e.count, e.at, first, u64_at(first)].iter().fold(sum, |sum, v| (sum ^ v).wrapping_mul(0x100_0000_01b3))
    });
    still_since(&mut state(), sum, now)
}

fn still_since(state: &mut State, sum: u64, now: Instant) -> bool {
    match state.screens {
        Some((same, since)) if same == sum => now.saturating_duration_since(since) >= STILL,
        _ => {
            (state.screens, state.asked) = (Some((sum, now)), None);
            false
        }
    }
}

/// Something that can be selected.
#[derive(Clone, Copy, Debug, PartialEq)]
enum On {
    /// A widget of a tree of the title's focus controllers, or of its focus managers.
    Widget { manager: bool, root: u64, widget: u64 },
    /// A row of a list.
    Row { manager: bool, root: u64, list: u64, list_widget: u64, id: i32 },
}

#[derive(Clone, Copy, Debug)]
struct Best {
    area: f32,
    /// It lies partly outside what its list shows.
    cut: bool,
    on: On,
    /// What is seen of it, and where the mouse is on its screen.
    widget: u64,
    point: [f32; 2],
}

/// A row under the mouse.
#[derive(Clone, Copy, Debug)]
struct Row {
    id: i32,
    area: f32,
    cut: bool,
    widget: u64,
}

/// The smallest one under the mouse is meant.
fn consider(best: &mut Option<Best>, new: Best) {
    if new.area > 0.0 && best.is_none_or(|b| new.area < b.area) {
        *best = Some(new);
    }
}

/// Where the two kinds of focus trees have what: a node's children and how many, whether it is a list, the row that is selected and the one asked
/// for, how that is asked, and the title's functions for it.
struct Kind {
    manager: bool,
    children: u64,
    count: u64,
    list: u64,
    now: u64,
    asked: u64,
    how: u32,
    focusable: usize,
    set_target: usize,
    process: usize,
}

const CONTROLLER: Kind = Kind {
    manager: false,
    children: 0x60,
    count: 0x68,
    list: 0x1a8,
    now: 0x19c,
    asked: 0x180,
    how: 3,
    focusable: fwui::FWUI_IS_FOCUSABLE_1,
    set_target: fwui::FWUI_CTRL_SET_TARGET,
    process: fwui::FWUI_CTRL_PROCESS_FOCUS,
};
const MANAGER: Kind = Kind {
    manager: true,
    children: 0x58,
    count: 0x60,
    list: 0x198,
    now: 0x190,
    asked: 0x178,
    how: 2,
    focusable: fwui::FWUI_IS_FOCUSABLE_2,
    set_target: fwui::FWUI_MGR_SET_TARGET,
    process: fwui::FWUI_MGR_PROCESS_FOCUS,
};

struct Walk<'a> {
    ui: Ui,
    kind: &'a Kind,
    root: u64,
    point: [f32; 2],
}

impl Walk<'_> {
    fn node(&self, node: u64, depth: usize, best: &mut Option<Best>) {
        let (ui, kind) = (self.ui, self.kind);
        if depth > 6 || !ui.object(node) || !ui.has_focus(node) {
            return;
        }
        let (count, children) = (u64::from(u16_at(node + kind.count)), u64_at(node + kind.children));
        if (1..=256).contains(&count) && pointer(children) {
            for child in (0..count).map(|i| u64_at(children + i * 8)) {
                if !ui.object(child) || !ui.has_focus(child) {
                    continue;
                }
                let Some(widget) = ui.widget_of(child) else { continue };
                let below = u16_at(child + kind.count);
                if below > 0 {
                    self.node(child, depth + 1, best);
                }
                if self.focusable(child) != Some(true) {
                    continue;
                }
                if u32_at(child + kind.list) != 0 {
                    if let Some(row) = self.row(widget, 0, ui.bounds(widget)) {
                        self.found_row(child, widget, row, best);
                    }
                } else if below == 0
                    && let Some(rect) = ui.bounds(widget).filter(|&rect| holds(rect, self.point))
                {
                    let on = On::Widget { manager: kind.manager, root: self.root, widget };
                    consider(best, Best { area: rect[2] * rect[3], cut: false, on, widget, point: self.point });
                }
            }
        } else if u32_at(node + kind.list) != 0
            && let Some(widget) = ui.widget_of(node)
        {
            let row = match self.focusable(node) {
                Some(false) => None,
                Some(true) => self.row(widget, 0, ui.bounds(widget)),
                // The pause menu's own list: whether it can have the focus cannot be asked. Its rows by the title's numbers, else by their order.
                None => self.row(widget, 0, ui.bounds(widget)).or_else(|| self.row_by_order(widget)),
            };
            if let Some(row) = row {
                self.found_row(node, widget, row, best);
            }
        }
    }

    fn found_row(&self, list: u64, list_widget: u64, Row { id, area, cut, widget }: Row, best: &mut Option<Best>) {
        let on = On::Row { manager: self.kind.manager, root: self.root, list, list_widget, id };
        consider(best, Best { area, cut, on, widget, point: self.point });
    }

    /// Whether the title would give `node` the focus; `None`: its function must not be asked, for it calls everything in the list at +0x78, and in
    /// some nodes one of those is no object.
    fn focusable(&self, node: u64) -> Option<bool> {
        let list = u64_at(node + 0x78);
        if list != 0 {
            let (entries, count) = (u64_at(list), u64::from(u16_at(list + 8)));
            let sound = pointer(list)
                && (count == 0
                    || count <= 64
                        && pointer(entries)
                        && (0..count).map(|i| u64_at(entries + i * 8)).all(|entry| entry == 0 || self.ui.object(entry)));
            if !sound {
                return None;
            }
        }
        // SAFETY: the title's own function, its entry checked at install, on an object of the title's whose list was sound just now, on the
        // interface's thread.
        Some(unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(u64) -> u8>(self.ui.base as usize + self.kind.focusable)(node) } != 0)
    }

    /// The smallest row under the mouse in the lists at and under `widget`.
    fn row(&self, widget: u64, depth: usize, shown: Option<[f32; 4]>) -> Option<Row> {
        let ui = self.ui;
        if depth > 5 || !ui.visible(widget) {
            return None;
        }
        let children = ui.children(widget);
        if children.is_empty() {
            return None;
        }
        // SAFETY: the title's own functions, their entries checked at install, on a visible widget of its own, on the interface's thread.
        let (dyn_list, number) = unsafe {
            (
                std::mem::transmute::<usize, unsafe extern "C" fn(u64) -> u64>(ui.base as usize + fwui::FWUI_DYN_LIST_WIDGET),
                std::mem::transmute::<usize, unsafe extern "C" fn(u64, i32) -> i32>(ui.base as usize + fwui::FWUI_LIST_ITEM_ID0),
            )
        };
        // SAFETY: as above.
        let is_list = unsafe { dyn_list(widget) } != 0;
        let mut best: Option<Row> = None;
        for (i, &child) in children.iter().enumerate() {
            if !ui.visible(child) {
                continue;
            }
            let mut take = |row: Row| {
                if best.is_none_or(|b| row.area < b.area) {
                    best = Some(row);
                }
            };
            if let Some(row) = self.row(child, depth + 1, shown) {
                take(row);
            }
            if is_list && let Some((area, cut)) = self.under(child, shown) {
                // SAFETY: as above.
                let id = unsafe { number(widget, i as i32) };
                if id != -1 {
                    take(Row { id, area, cut, widget: child });
                }
            }
        }
        best
    }

    /// As [`Self::row`], for a list without numbers: by the place of the row among the children.
    fn row_by_order(&self, widget: u64) -> Option<Row> {
        let ui = self.ui;
        if !ui.visible(widget) {
            return None;
        }
        let shown = ui.bounds(widget);
        // (What scrolls lies in a widget of its own, which is the only child.)
        let mut inner = widget;
        for _ in 0..2 {
            match ui.children(inner)[..] {
                [only] if ui.visible(only) && ui.children(only).len() > 1 => inner = only,
                _ => break,
            }
        }
        let rows = ui.children(inner).into_iter().enumerate().filter(|&(_, row)| ui.visible(row));
        let under = rows.filter_map(|(i, row)| self.under(row, shown).map(|(area, cut)| Row { id: i as i32, area, cut, widget: row }));
        under.min_by(|a, b| a.area.total_cmp(&b.area))
    }

    /// The size of a row that can be selected, if the mouse is on it and its list shows it, and whether it is cut off.
    fn under(&self, row: u64, shown: Option<[f32; 4]>) -> Option<(f32, bool)> {
        if !self.lights_up(row, 0) {
            return None;
        }
        let rect = self.ui.bounds(row).filter(|&rect| can_be_pointed_at(rect, shown, self.point))?;
        Some((rect[2] * rect[3], !inside(rect, shown)))
    }

    /// Headings and lines between rows do not; selecting one would send the list back to its first row.
    fn lights_up(&self, widget: u64, depth: usize) -> bool {
        let children = self.ui.children(widget);
        children.len() <= 64
            && children.into_iter().any(|child| {
                let class = u64_at(child).wrapping_sub(self.ui.base);
                class == ROW_LIGHT || (depth == 0 && class == ICON_LIGHT) || (depth < 2 && self.ui.object(child) && self.lights_up(child, depth + 1))
            })
    }
}

/// Whether all of `rect` is shown (a pixel or so does not count).
fn inside([x, y, w, h]: [f32; 4], shown: Option<[f32; 4]>) -> bool {
    shown.is_none_or(|[sx, sy, sw, sh]| x >= sx - 1.0 && y >= sy - 1.0 && x + w <= sx + sw + 1.0 && y + h <= sy + sh + 1.0)
}

/// A row half scrolled out is not selected: the list would move it in, and the next one would be under the mouse. A large card is, if two
/// fifths of it are shown.
fn can_be_pointed_at(rect: [f32; 4], shown: Option<[f32; 4]>, point: [f32; 2]) -> bool {
    if !holds(rect, point) {
        return false;
    }
    let Some(view) = shown.filter(|_| !inside(rect, shown)) else { return true };
    let ([x, y, w, h], [vx, vy, vw, vh]) = (rect, view);
    let (across, down) = ((x + w).min(vx + vw) - x.max(vx), (y + h).min(vy + vh) - y.max(vy));
    holds(view, point) && w >= 300.0 && h >= 300.0 && across > 0.0 && down > 0.0 && across * down >= 0.4 * w * h
}

/// Has the title select it.
fn select(ui: Ui, on: On, click: bool) {
    let base = ui.base as usize;
    let of = |manager: bool| if manager { &MANAGER } else { &CONTROLLER };
    let target = |kind: &Kind, root: u64, widget: u64| {
        let target = HitTarget::widget(widget);
        // SAFETY: the title's own function, its entry checked at install, on the tree and the widget just walked, on the interface's thread.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(u64, *const HitTarget, u32)>(base + kind.set_target)(root, &target, kind.how) };
    };
    match on {
        On::Widget { manager, root, widget } => target(of(manager), root, widget),
        On::Row { manager, root, list, list_widget, id } => {
            let kind = of(manager);
            let before = state().asked.replace((list, id));
            if !row_is_asked_for(u32_at(list + kind.now) as i32, id, before == Some((list, id)), click) {
                return;
            }
            if list != root {
                target(kind, root, list_widget);
            }
            // SAFETY: the list's own fields for this, as the title fills them, and its own function that reads them (its entry checked at install);
            // the list was walked just now, on the interface's thread.
            unsafe {
                ((list + kind.asked) as *mut u32).write_unaligned(id as u32);
                ((list + kind.asked + 4) as *mut u32).write_unaligned(u32::MAX);
                std::mem::transmute::<usize, unsafe extern "C" fn(u64, u32, u8)>(base + kind.process)(list, kind.how, 1);
            }
        }
    }
}

/// Whether to ask for row `id`: not if it is selected. Some lists do not say which one is (-1): those are not asked for the same one twice, but by a
/// click, for keys may have moved the selection since.
fn row_is_asked_for(now: i32, id: i32, same_as_before: bool, click: bool) -> bool {
    now != id && (now != -1 || !same_as_before || click)
}

/// A node of a focus tree has the focus or may have it.
impl Ui {
    fn has_focus(self, node: u64) -> bool {
        let focus = u64_at(node + 0x48);
        pointer(focus) && u8_at(focus + 0x20) != 0
    }

    /// The visible widget of a node.
    fn widget_of(self, node: u64) -> Option<u64> {
        let holder = u64_at(node + 0x30);
        Some(u64_at(holder + 0x10)).filter(|&widget| pointer(holder) && self.visible(widget))
    }

    /// The focus trees of an entry's screens that have the focus: the object, whether it is a manager's, its widget.
    fn focus_trees(self, entry: Entry) -> Vec<(u64, bool, u64)> {
        let of = |i: u64| {
            let wrapper = u64_at(entry.at + i * 8);
            let (object, kind) = (u64_at(wrapper), u8_at(wrapper + 8));
            let good = pointer(wrapper) && kind <= 1 && self.object(object) && self.has_focus(object);
            good.then(|| self.widget_of(object).map(|widget| (object, kind == 1, widget))).flatten()
        };
        (0..entry.count).filter_map(of).collect()
    }

    /// The topmost widget over this one.
    fn top(self, mut widget: u64) -> u64 {
        for _ in 0..16 {
            let parent = u64_at(widget + 0x70);
            if !pointer(parent) || parent == widget {
                break;
            }
            widget = parent;
        }
        widget
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: Option<[f32; 4]> = Some([0.0, 100.0, 1000.0, 500.0]);

    #[test]
    fn a_row_half_scrolled_out_is_not_pointed_at_but_a_large_card_is() {
        assert!(can_be_pointed_at([0.0, 200.0, 900.0, 40.0], VIEW, [10.0, 210.0]));
        assert!(!can_be_pointed_at([0.0, 200.0, 900.0, 40.0], VIEW, [10.0, 260.0]), "the mouse is beside it");
        assert!(!can_be_pointed_at([0.0, 80.0, 900.0, 40.0], VIEW, [10.0, 110.0]), "a row cut off");
        assert!(can_be_pointed_at([800.0, 150.0, 400.0, 400.0], VIEW, [900.0, 300.0]), "half of a card is shown");
        assert!(!can_be_pointed_at([900.0, 150.0, 400.0, 400.0], VIEW, [950.0, 300.0]), "a quarter of one");
        assert!(!can_be_pointed_at([800.0, 150.0, 400.0, 400.0], VIEW, [1100.0, 300.0]), "where it is not shown");
        assert!(can_be_pointed_at([0.0, 80.0, 900.0, 40.0], None, [10.0, 110.0]));
    }

    #[test]
    fn the_smallest_under_the_mouse_is_meant() {
        let widget = |area, cut, widget| Best { area, cut, on: On::Widget { manager: false, root: 1, widget }, widget, point: [0.0; 2] };
        let mut best = None;
        for new in [widget(50.0, false, 5), widget(20.0, true, 6), widget(30.0, false, 7), widget(0.0, false, 8)] {
            consider(&mut best, new);
        }
        assert_eq!(best.map(|b| (b.widget, b.cut)), Some((6, true)));
    }

    /// A row of PC Config at 4K, as in a picture of it: "1 / 102 < >".
    const ROW: [f32; 4] = [64.0, 940.0, 1874.0, 136.0];
    const LESS: [f32; 4] = [1774.0, 990.0, 24.0, 40.0];
    const MORE: [f32; 4] = [1846.0, 990.0, 24.0, 40.0];

    #[test]
    fn a_click_on_an_arrow_of_a_value_is_left_or_right() {
        let parts = [ROW, [98.0, 990.0, 920.0, 44.0], [1506.0, 990.0, 18.0, 40.0], [1570.0, 990.0, 14.0, 40.0], [1616.0, 990.0, 82.0, 40.0], LESS, MORE];
        // (Where the user clicked, in parts of the screen: 0.4638 and 0.4885, 0.4648.)
        for (x, wanted) in [(1781.0, Some(ClickOn::Less)), (1876.0, Some(ClickOn::More)), (1700.0, None), (600.0, None), (1930.0, None)] {
            assert_eq!(arrow(ROW, &parts, [x, 1005.0]), wanted, "{x}");
        }
        assert_eq!(arrow(ROW, &parts, [1781.0, 1100.0]), None, "another row");
        let glowing = [&parts[..], &[[1770.0, 985.0, 32.0, 50.0]]].concat();
        assert_eq!(arrow(ROW, &glowing, [1781.0, 1005.0]), Some(ClickOn::Less), "an arrow of two pictures");
    }

    #[test]
    fn a_bar_is_where_the_mouse_can_pull_it() {
        let (track, fill) = ([1316.0, 1000.0, 552.0, 14.0], [1316.0, 1000.0, 200.0, 14.0]);
        let line = [64.0, 1074.0, 1874.0, 3.0];
        let on = |bars: &[[f32; 4]], others: &[[f32; 4]], x| bar(ROW, bars, others, [x, 1010.0]);
        for x in [1300.0, 1316.0, 1600.0, 1880.0] {
            assert_eq!(on(&[], &[ROW, track, fill, line], x), Some(track), "{x}");
        }
        assert_eq!(on(&[track], &[ROW, line], 1400.0), Some(track), "the title's own");
        assert_eq!(on(&[], &[ROW, track, fill, line], 1200.0), None, "beside it");
        assert_eq!(on(&[], &[ROW, [1750.0, 975.0, 126.0, 66.0], line], 1800.0), None, "a switch");
        assert_eq!(bar(ROW, &[], &[track], [1400.0, 1200.0]), None, "another row");
    }

    #[test]
    fn a_pulled_bar_follows_the_mouse_and_stops_where_it_let_go() {
        let since = Instant::now();
        let at = |ms| since + Duration::from_millis(ms);
        let mut held = Held { row: 17, ends: [0.25, 0.75], since, let_go: None };
        let to = |h: &Held, x, ms| h.at(x, at(ms)).map(|p| p.to);
        assert_eq!([to(&held, 0.5, 0), to(&held, 0.1, 5000), to(&held, 0.9, 5000)], [Some(0.5), Some(0.0), Some(1.0)]);
        held.let_go = Some((at(6000), 0.5));
        assert_eq!([to(&held, 0.9, 6000), to(&held, 0.9, 6249), to(&held, 0.9, 6250)], [Some(0.5), Some(0.5), None]);
    }

    #[test]
    fn switches_and_rows_of_icons_have_no_arrows() {
        let at = [1781.0, 1005.0];
        let (track, knob) = ([1750.0, 975.0, 126.0, 66.0], [1758.0, 985.0, 46.0, 46.0]);
        assert_eq!(arrow(ROW, &[ROW, track, knob], at), None);
        let caps = [[1750.0, 975.0, 33.0, 66.0], [1843.0, 975.0, 33.0, 66.0]];
        assert_eq!(arrow(ROW, &[ROW, caps[0], caps[1], knob], [1760.0, 1005.0]), None, "a track of two halves");
        assert_eq!(arrow(ROW, &[ROW, LESS, MORE, [1702.0, 990.0, 24.0, 40.0]], at), None, "three stars");
        assert_eq!(arrow(ROW, &[ROW, LESS], at), None);
        assert_eq!(arrow(ROW, &[], at), None);
    }

    #[test]
    fn a_selected_row_is_left_alone_and_a_silent_list_is_asked_once() {
        assert!(!row_is_asked_for(3, 3, false, true), "it is selected");
        assert!(row_is_asked_for(2, 3, true, false), "keys went elsewhere since");
        assert!(row_is_asked_for(-1, 3, false, false));
        assert!(!row_is_asked_for(-1, 3, true, false));
        assert!(row_is_asked_for(-1, 3, true, true), "a click is sure of it");
    }

    #[test]
    fn screens_that_change_are_not_walked_yet() {
        let mut state = State::default();
        let began = Instant::now();
        let at = |ms| began + Duration::from_millis(ms);
        assert!(!still_since(&mut state, 7, at(0)));
        assert!(!still_since(&mut state, 7, at(119)));
        assert!(still_since(&mut state, 7, at(120)));
        state.asked = Some((1, 2));
        assert!(!still_since(&mut state, 8, at(130)), "another menu");
        assert_eq!(state.asked, None);
        assert!(still_since(&mut state, 8, at(250)));
    }

    #[test]
    fn a_trembling_mouse_does_not_undo_the_wheel() {
        assert!(!really_moved([0.5, 0.5], [0.505, 0.49]));
        assert!(really_moved([0.5, 0.5], [0.5, 0.52]));
    }

    #[test]
    fn trees_that_are_not_there_have_nothing() {
        let ui = Ui { base: 0x1_4000_0000 };
        let mut best = None;
        for kind in [&CONTROLLER, &MANAGER] {
            let walk = Walk { ui, kind, root: 0x10000, point: [0.0; 2] };
            walk.node(0x10000, 0, &mut best);
            assert!(best.is_none() && walk.row(0x10000, 0, None).is_none() && walk.row_by_order(0x10000).is_none());
        }
        assert_eq!(ui.children(0x10000), [0_u64; 0]);
    }
}
