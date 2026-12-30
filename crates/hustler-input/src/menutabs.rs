//! A menu tab clicked with the mouse (`LARP_MENU_TABS=1`): the title goes to it as it goes to the next one for a bumper, in one step. (Its function
//! for that takes any tab; only the pad's bumpers ever call it.) Where the tab bar is not as expected the click becomes presses of the bumper, one for
//! each tab.
//!
//! The window's thread asks what a click is on ([`ask`]), the interface's looks at its next
//! frame ([`look`], [`say`]), and the frame of input after that has the answer ([`answer`]).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use crate::pad::{LEFT_SHOULDER, RIGHT_SHOULDER};
use crate::uiscreens::{Screens, Ui, holds, running, same, u8_at, u32_at, u64_at};

/// How long the bumper is down, and up again, for each tab.
const HALF: Duration = Duration::from_millis(50);
/// A tab of the title's menu tab bar; bit 0 of its +0x1d8 is set on the selected one.
const TAB_VTABLE: u64 = 0x631_4590;
/// The tab bar (a tab has it at +0x1c8), and its part that the bumpers' presses come to.
const BAR_VTABLE: u64 = 0x631_49a0;
const BAR_INPUT_VTABLE: u64 = 0x631_4d58;
/// The bar goes to a tab: `(bar, which, to the right)`. What the bumpers' handler (0x2a2_e820) calls with the next tab that can be selected.
const GO_TO: usize = 0x2a2_eb70;
const GO_TO_ENTRY: [u8; 20] =
    [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x38, 0x48, 0x89, 0xce, 0x48, 0x8b, 0x89, 0x30, 0x03, 0x00, 0x00, 0x44];
/// What that handler does before, if the last page still fades out: ends the fading, shows the page it was for, and lets go of its animation.
const END_FADE: usize = 0x230_7480;
const END_FADE_ENTRY: [u8; 15] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x4c, 0x89, 0xc6, 0x48, 0x89, 0xd3, 0x89, 0xcf];
const SHOW: usize = 0x2a2_e920;
const SHOW_ENTRY: [u8; 19] =
    [0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x30, 0x48, 0x89, 0xce, 0x48, 0x8b, 0x89, 0x30, 0x03, 0x00];
const FADE_ENDED: usize = 0x2a2_e9e0;
const FADE_ENDED_ENTRY: [u8; 13] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x80, 0xb9, 0xa9, 0x00, 0x00, 0x00, 0x01];
/// The bar's +0x34d while a page fades out.
const FADES_OUT: u8 = 2;

/// Whether the change is on.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_MENU_TABS").is_some_and(|v| v == "1"))
}

/// What a click on a menu is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClickOn {
    /// A row, or nothing known: the A button.
    Row,
    /// A tab, and the title is there already.
    Tab,
    /// The tab that many to the right of the selected one, which the bumpers have to go to.
    TabsAway(i32),
    /// The arrows of a row's value.
    Less,
    More,
    /// The bar of a row's value ([`crate::menuhover::pulled`]).
    Bar,
    /// A prompt that shows this button ([`crate::menuprompts`]).
    Press(u32),
    /// Nothing that a click should press, or it is done already.
    Nothing,
}

/// The question: none, asked, or its answer (a small number: tabs away).
static CLICK: AtomicI32 = AtomicI32::new(NONE);
const NONE: i32 = i32::MIN;
const ASKED: i32 = i32::MIN + 1;
const ROW: i32 = i32::MIN + 2;
const TAB: i32 = i32::MIN + 3;
const LESS: i32 = i32::MIN + 4;
const MORE: i32 = i32::MIN + 5;
const BAR: i32 = i32::MIN + 6;
const NOTHING: i32 = i32::MIN + 7;
/// And the button, 16 bits.
const PRESS: i32 = i32::MIN + 0x1_0000;

/// Asks what is under the cursor; `false`: nobody would answer.
pub fn ask() -> bool {
    let answered = (enabled() || crate::menuhover::enabled()) && running();
    CLICK.store(if answered { ASKED } else { NONE }, Ordering::Release);
    answered
}

pub(crate) fn asked() -> bool {
    CLICK.load(Ordering::Acquire) == ASKED
}

/// The answer, once.
pub fn answer() -> Option<ClickOn> {
    let on = match CLICK.load(Ordering::Acquire) {
        NONE | ASKED => return None,
        ROW => ClickOn::Row,
        TAB => ClickOn::Tab,
        LESS => ClickOn::Less,
        MORE => ClickOn::More,
        BAR => ClickOn::Bar,
        NOTHING => ClickOn::Nothing,
        press if (PRESS..PRESS + 0x1_0000).contains(&press) => ClickOn::Press((press - PRESS) as u32),
        away => ClickOn::TabsAway(away),
    };
    CLICK.store(NONE, Ordering::Release);
    Some(on)
}

/// The question is not waited for any longer.
pub fn forget() {
    CLICK.store(NONE, Ordering::Release);
}

/// The presses under way: how many tabs (negative: to the left), since when.
#[derive(Clone, Copy, Debug)]
pub struct Presses {
    steps: i32,
    since: Instant,
}

impl Presses {
    pub fn new(steps: i32, since: Instant) -> Self {
        Self { steps, since }
    }

    /// The buttons down `at` that time, or `None` when all presses are done.
    pub fn buttons(self, at: Instant) -> Option<u32> {
        let half = at.saturating_duration_since(self.since).as_millis() / HALF.as_millis();
        if half >= u128::from(self.steps.unsigned_abs()) * 2 {
            return None;
        }
        Some(match (half % 2, self.steps < 0) {
            (0, true) => LEFT_SHOULDER,
            (0, false) => RIGHT_SHOULDER,
            _ => 0,
        })
    }
}

/// The tabs of the first tab bar under `w`, and the widget they scroll in; `left`: how many widgets are still looked at.
fn find_tabs(ui: Ui, w: u64, parent: u64, depth: usize, left: &mut u32) -> Option<(Vec<u64>, u64)> {
    if depth > 16 || *left == 0 {
        return None;
    }
    *left -= 1;
    let children = ui.visible_children(w);
    if children.len() > 1 && children.iter().all(|&c| u64_at(c) == ui.base + TAB_VTABLE) {
        return Some((children, parent));
    }
    children.into_iter().find_map(|c| find_tabs(ui, c, w, depth + 1, left))
}

/// Goes to the tab under the cursor, on the screen under `top`; `None`: it is on none.
fn tab_at(ui: Ui, top: u64, [nx, ny]: [f32; 2]) -> Option<ClickOn> {
    let [x, y, w, h] = ui.bounds(top)?;
    let point = [x + nx * w, y + ny * h];
    let (tabs, view) = find_tabs(ui, top, top, 0, &mut 4000)?;
    let under = |w: u64| ui.bounds(w).is_some_and(|rect| holds(rect, point));
    // A tab scrolled out of the bar is under the icon beside it, or off the menu.
    if !under(view) {
        return None;
    }
    let hit = tabs.iter().position(|&t| under(t))?;
    let selected = tabs.iter().position(|&t| u32_at(t + 0x1d8) & 1 != 0)?;
    let there = hit == selected || go_to(ui, tabs[selected], tabs[hit]);
    tracing::info!(hit, selected, there, "menu tab clicked");
    Some(if there { ClickOn::Tab } else { ClickOn::TabsAway(hit as i32 - selected as i32) })
}

/// Has the title go from the tab `from`, which is selected, to `to`; `false`: the bar is not as expected, and nothing was done.
fn go_to(ui: Ui, from: u64, to: u64) -> bool {
    let (base, bar, row) = (ui.base as usize, u64_at(to + 0x1c8), u64_at(to + 0x70));
    let known = u64_at(from + 0x1c8) == bar
        && u64_at(from + 0x70) == row
        && u64_at(bar) == ui.base + BAR_VTABLE
        && u64_at(bar + 0x1c8) == ui.base + BAR_INPUT_VTABLE
        && same(base, GO_TO, &GO_TO_ENTRY)
        && same(base, END_FADE, &END_FADE_ENTRY)
        && same(base, SHOW, &SHOW_ENTRY)
        && same(base, FADE_ENDED, &FADE_ENDED_ENTRY);
    // Its numbers are the places among all tabs, those that are hidden too.
    let all = ui.children(row);
    let place = |tab: u64| all.iter().position(|&t| t == tab).map(|i| i as u32);
    let (Some(now), Some(wanted)) = (place(from), place(to)) else { return false };
    // (The bumpers pass over a tab that is off.)
    let can_be = u8_at(to + 0x153) == 1 && u8_at(to + 0x155) == 1;
    if !known || !can_be || u32_at(bar + 0x33c) != now {
        return false;
    }
    // SAFETY: the title's own functions, their entries just checked, on a tab bar of the title's class whose selected tab is where it says, with what
    // the bumpers' handler gives them, in the job of the frame that calls that handler.
    unsafe {
        if u8_at(bar + 0x34d) == FADES_OUT {
            let end: unsafe extern "C" fn(u32, u64, u64) = std::mem::transmute(base + END_FADE);
            let show: unsafe extern "C" fn(u64, u32, u8, u8) = std::mem::transmute(base + SHOW);
            let ended: unsafe extern "C" fn(u64) = std::mem::transmute(base + FADE_ENDED);
            end(u32_at(bar + 0x2b0), u64_at(bar + 0x2b8), bar + 0x288);
            show(bar, u32_at(bar + 0x340), u8_at(bar + 0x348), 1);
            ended(bar + 0x1d8);
        }
        let go: unsafe extern "C" fn(u64, u32, u8) = std::mem::transmute(base + GO_TO);
        go(bar, wanted, u8::from(wanted > now));
    }
    true
}

/// The tab under the cursor, on the interface's thread: of the menus in front only.
pub(crate) fn look(screens: &Screens) -> Option<ClickOn> {
    if !enabled() {
        return None;
    }
    let ui = screens.ui;
    let cursor = crate::menumouse::cursor_norm();
    let front = screens.systems.iter().filter_map(|entries| entries.first());
    let tops = front.flat_map(|&entry| ui.tops(entry)).filter(|&(_, focus)| focus);
    tops.into_iter().find_map(|(top, _)| tab_at(ui, top, cursor))
}

/// Answers the question.
pub(crate) fn say(on: ClickOn) {
    let said = match on {
        ClickOn::Row => ROW,
        ClickOn::Tab => TAB,
        ClickOn::Less => LESS,
        ClickOn::More => MORE,
        ClickOn::Bar => BAR,
        ClickOn::Nothing => NOTHING,
        ClickOn::Press(button) => PRESS + (button & 0xffff) as i32,
        ClickOn::TabsAway(away) => away,
    };
    CLICK.store(said, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_two_tabs_to_the_left_presses_the_left_bumper_twice() {
        let since = Instant::now();
        let presses = Presses::new(-2, since);
        let at = |ms| presses.buttons(since + Duration::from_millis(ms));
        const L: Option<u32> = Some(LEFT_SHOULDER);
        assert_eq!([at(0), at(49), at(50), at(99)], [L, L, Some(0), Some(0)]);
        assert_eq!([at(100), at(150), at(200)], [L, Some(0), None]);
        assert_eq!(Presses::new(1, since).buttons(since), Some(RIGHT_SHOULDER));
        assert_eq!(Presses::new(0, since).buttons(since), None);
    }

    #[test]
    fn an_answer_is_given_once_and_nobody_is_asked_without_the_switch() {
        assert!(!ask());
        assert_eq!(answer(), None);
        let presses = [ClickOn::Press(crate::pad::MENU), ClickOn::Press(crate::pad::RIGHT_STICK), ClickOn::Nothing];
        for said in [ClickOn::Row, ClickOn::Tab, ClickOn::TabsAway(-3), ClickOn::Less, ClickOn::More, ClickOn::Bar].into_iter().chain(presses) {
            say(said);
            assert_eq!(answer(), Some(said));
            assert_eq!(answer(), None);
        }
        CLICK.store(ASKED, Ordering::Release);
        assert_eq!(answer(), None);
        forget();
        assert!(!asked());
    }

    #[test]
    fn a_bar_that_is_not_there_is_left_alone() {
        // (Nothing of the title is mapped: the first check has to end it.)
        assert!(!go_to(Ui { base: 0x1_4000_0000 }, 0x10000, 0x10008));
    }
}
