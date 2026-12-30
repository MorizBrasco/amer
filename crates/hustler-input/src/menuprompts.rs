//! The button prompts of the title's menus (Back, Apply, Restore All, ...) clicked with the mouse, a part of [`crate::menuhover`]: a click on one is the
//! button it shows, held as long as the mouse is, so what the pad has to hold the mouse has to hold too.
//!
//! An icon is a widget with the name of its input, a label one with its words, in which icons can stand as `~name~`. Which label is whose is told by
//! where they are: on the line of the icon, all of a line on the same side. Only reads, copies that fail where no memory is, but for the title's
//! function for a widget's bounds.

use std::cell::Cell;
use std::sync::{Mutex, PoisonError};

use crate::menutabs::ClickOn;
use crate::pad::{A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP, X, Y};
use crate::uiscreens::{Screens, Ui, holds, pointer, same, u8_at, u32_at, u64_at};

/// The title's icon of an input: its name is at +0x160. (The title's look at it: 0x1be_3bb0.)
const ICON: u64 = 0x619_d8f0;
const ICON_NAME: u64 = 0x160;
/// The title's two texts: their words are at +0x190. (Set at 0xb8_5050, let go at 0xb8_5160.)
const TEXTS: [u64; 2] = [0x61a_2c90, 0x61a_38e0];
const TEXT_WORDS: u64 = 0x190;
/// Below this part of the window are the prompts of a whole screen.
pub(crate) const FOOT: f32 = 0.88;

/// What a text shows, its own words or the title's for its number: `(widget, its kind of words at +0x1dc)`.
const SHOWN_WORDS: usize = 0xb8_53b0;
const SHOWN_WORDS_ENTRY: [u8; 28] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0xb9, 0x90, 0x01, 0x00, 0x00, 0x41, 0x89, 0xd0, 0x8b, 0x91, 0x98, 0x01, 0x00, 0x00, 0x48, 0x89, 0xce,
    0x48, 0x89, 0xf9,
];

/// The texts the title has looked words up for: the prompts at the foot are not on the menus' screens but in a part of the interface of their own, which
/// these lead to.
static ASKED: Mutex<Vec<u64>> = Mutex::new(Vec::new());
thread_local!(static LOOKING: Cell<bool> = const { Cell::new(false) });

/// The title looks up words: the text they are for is on the stack of the functions that do, and is kept. Nothing is done while no menu is up.
pub fn words_looked_up() {
    let ui = Ui { base: crate::uiscreens::base() };
    if ui.base == 0 || !crate::menuhover::enabled() || LOOKING.get() || crate::mouselook::menu_or_paused().is_none() {
        return;
    }
    let (here, mut low, mut high) = (0_usize, 0, 0);
    // SAFETY: a plain query of this thread's stack.
    unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits(&mut low, &mut high) };
    let from = (std::ptr::from_ref(&here) as usize + 7) & !7;
    let mut found = Vec::new();
    for at in (from..high.min(from + 0x3000)).step_by(8) {
        // SAFETY: within this thread's stack, above this frame.
        let value = unsafe { std::ptr::read_volatile(at as *const u64) };
        let may_be = value % 16 == 0 && pointer(value) && !(low as u64..high as u64).contains(&value) && !found.contains(&value);
        if may_be && TEXTS.contains(&u64_at(value).wrapping_sub(ui.base)) {
            found.push(value);
        }
    }
    let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
    for text in found {
        asked.retain(|&t| t != text);
        asked.push(text);
    }
    let over = asked.len().saturating_sub(1024);
    asked.drain(..over);
}

/// The topmost widget over `widget`, if all on the way are seen.
fn top_of(ui: Ui, widget: u64) -> Option<u64> {
    let mut at = widget;
    for _ in 0..32 {
        if !ui.visible(at) {
            return None;
        }
        let parent = u64_at(at + 0x70);
        if parent == 0 || parent == at {
            return Some(at);
        }
        at = parent;
    }
    None
}

type Rect = [f32; 4];

#[derive(Clone, Debug, PartialEq)]
enum What {
    Icon(String),
    Words(String),
}

/// An icon or a text that is seen, and the widgets it is in, the topmost first.
#[derive(Clone, Debug)]
struct Part {
    what: What,
    rect: Rect,
    within: Vec<u64>,
}

/// What can be clicked: the name of its input, and where.
#[derive(Clone, Debug, PartialEq)]
struct Prompt {
    name: String,
    rect: Rect,
}

/// The menus' inputs of the title and the pad's buttons for them. (The names the title has; what the face buttons do is as in its other menus' inputs:
/// the option is X, the extra one Y.)
/// (`FEED_MESSAGE_`: the *Yes* and *No* of a question.)
const MENUS: [&str; 4] = ["FRONTEND_", "GAME_MENU_", "MAP_MENU_", "FEED_MESSAGE_"];
const BUTTONS: [(&str, u32); 22] = [
    ("ACCEPT", A),
    ("RDOWN", A),
    ("ENDSCREEN_ACCEPT", A),
    ("CANCEL", B),
    ("BACK", B),
    ("RRIGHT", B),
    ("X", X),
    ("RLEFT", X),
    ("OPTION", X),
    ("Y", Y),
    ("RUP", Y),
    ("EXTRA_OPTION", Y),
    ("LB", LEFT_SHOULDER),
    ("TAB_LEFT", LEFT_SHOULDER),
    ("RB", RIGHT_SHOULDER),
    ("TAB_RIGHT", RIGHT_SHOULDER),
    ("LS", LEFT_STICK),
    ("RS", RIGHT_STICK),
    ("UP", UP),
    ("DOWN", DOWN),
    ("LEFT", LEFT),
    ("RIGHT", RIGHT),
];

/// The pad's button of an input, by its name (`INPUT_FRONTEND_X`) or the name's hash (`INPUTHC_0x6db8c62f`); how the prompt looks may follow after a `|`.
fn button(name: &str) -> Option<u32> {
    let name = name.split(['|', '~']).find(|part| !part.is_empty())?;
    let wanted = match name.strip_prefix("INPUTHC_0x") {
        Some(hash) => u32::from_str_radix(hash, 16).ok()?,
        None => hash_of(name),
    };
    let names = MENUS.iter().flat_map(|menu| BUTTONS.iter().map(move |&(input, button)| (format!("INPUT_{menu}{input}"), button)));
    names.into_iter().find(|(name, _)| hash_of(name) == wanted).map(|(_, button)| button)
}

/// The title's hash of a name.
fn hash_of(name: &str) -> u32 {
    let mut hash = name.bytes().fold(0_u32, |hash, byte| {
        let hash = hash.wrapping_add(byte.to_ascii_lowercase().into());
        let hash = hash.wrapping_add(hash << 10);
        hash ^ (hash >> 6)
    });
    hash = hash.wrapping_add(hash << 3);
    hash ^= hash >> 11;
    hash.wrapping_add(hash << 15)
}

/// What the click is on, if that is a prompt or beside one at the foot of the screen; `None`: no prompt is there.
pub(crate) fn look(screens: &Screens) -> Option<ClickOn> {
    let (ui, cursor) = (screens.ui, crate::menumouse::cursor_norm());
    let mut tops: Vec<(u64, bool)> = screens.systems.iter().flatten().flat_map(|&entry| ui.tops(entry)).collect();
    // (Those with the focus first; else in the title's order, the front one first.)
    tops.sort_by_key(|&(_, focus)| !focus);
    let (mut left, mut beside) = (6000, false);
    let screen = tops.iter().find_map(|&(top, _)| ui.bounds(top))?;
    tops.extend(others(ui).into_iter().map(|top| (top, false)));
    let mut seen = Vec::new();
    for (top, _) in tops {
        if seen.contains(&top) {
            continue;
        }
        seen.push(top);
        // (A part of the interface that is not a whole screen has no size to go by.)
        let [x, y, w, h] = ui.bounds(top).filter(|r| r[2] >= 0.9 * screen[2] && r[3] >= 0.9 * screen[3]).unwrap_or(screen);
        let point = [x + cursor[0] * w, y + cursor[1] * h];
        let mut parts = Vec::new();
        {
            let _guard = Looking::begin();
            gather(ui, top, &mut Vec::new(), &mut left, &mut parts);
        }
        let all = prompts(&parts);
        let hit = under(&all, point);
        beside |= cursor[1] > FOOT && all.iter().any(|p| p.rect[1] > y + FOOT * h && on_line(p.rect, point[1]));
        let Some(prompt) = hit else { continue };
        return Some(match button(&prompt.name) {
            Some(RIGHT_STICK) if crate::seethrough::click() => ClickOn::Nothing,
            Some(button) => ClickOn::Press(button),
            None => ClickOn::Nothing,
        });
    }
    beside.then_some(ClickOn::Nothing)
}

/// The parts of the interface that the texts looked up lead to.
fn others(ui: Ui) -> Vec<u64> {
    let asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let mut tops: Vec<u64> = asked.into_iter().filter(|&t| TEXTS.contains(&u64_at(t).wrapping_sub(ui.base))).filter_map(|t| top_of(ui, t)).collect();
    tops.sort_unstable();
    tops.dedup();
    tops
}

/// The icons and texts that are seen under `widget`; `left`: how many widgets are still looked at.
fn gather(ui: Ui, widget: u64, within: &mut Vec<u64>, left: &mut u32, found: &mut Vec<Part>) {
    if within.len() > 24 || *left == 0 {
        return;
    }
    *left -= 1;
    let class = u64_at(widget).wrapping_sub(ui.base);
    let what = if class == ICON {
        Some(What::Icon(text_at(u64_at(widget + ICON_NAME))))
    } else if TEXTS.contains(&class) {
        Some(What::Words(words_of(ui, widget)))
    } else {
        None
    };
    if let Some(what) = what {
        let empty = matches!(&what, What::Words(t) if t.trim().is_empty());
        found.extend(ui.bounds(widget).filter(|_| !empty).map(|rect| Part { what, rect, within: within.clone() }));
        return;
    }
    within.push(widget);
    for child in ui.visible_children(widget) {
        gather(ui, child, within, left, found);
    }
    within.pop();
}

/// While this lives, words that this thread has looked up are for ourselves.
struct Looking;

impl Looking {
    fn begin() -> Self {
        LOOKING.set(true);
        Self
    }
}

impl Drop for Looking {
    fn drop(&mut self) {
        LOOKING.set(false);
    }
}

/// What a text shows: its own words, else the title's for its number.
fn words_of(ui: Ui, widget: u64) -> String {
    let own = text_at(u64_at(widget + TEXT_WORDS));
    let kind = u8_at(widget + 0x1dc);
    if !own.is_empty() || u32_at(widget + 0x198) == 0 || kind > 1 {
        return own;
    }
    if !same(ui.base as usize, SHOWN_WORDS, &SHOWN_WORDS_ENTRY) {
        return "?".into();
    }
    // SAFETY: the title's own function, its entry just checked, on a text of the title's that was there just now, on the interface's thread, which calls
    // it for each text it lays out.
    text_at(unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(u64, u8) -> u64>(ui.base as usize + SHOWN_WORDS)(widget, kind) })
}

/// The text at `at`, 200 bytes at most, by whole words of memory, which never reach into a page that is not there.
fn text_at(at: u64) -> String {
    let mut bytes = Vec::new();
    if at < 0x1_0000 || at >> 47 != 0 {
        return String::new();
    }
    for word in 0..25 {
        let from = (at & !7) + word * 8;
        let skip = if word == 0 { (at & 7) as usize } else { 0 };
        for byte in u64_at(from).to_le_bytes().into_iter().skip(skip) {
            if byte == 0 {
                return String::from_utf8_lossy(&bytes).into_owned();
            }
            bytes.push(byte);
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn on_line([_, y, _, h]: Rect, at: f32) -> bool {
    (y - 0.25 * h..=y + 1.25 * h).contains(&at)
}

fn both(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
    [x, y, (a[0] + a[2]).max(b[0] + b[2]) - x, (a[1] + a[3]).max(b[1] + b[3]) - y]
}

/// The smallest prompt under the mouse; a little beside it counts.
fn under(prompts: &[Prompt], point: [f32; 2]) -> Option<&Prompt> {
    let room = |[x, y, w, h]: Rect| [x - 0.15 * h, y - 0.25 * h, w + 0.3 * h, 1.5 * h];
    let hit = prompts.iter().filter(|p| holds(room(p.rect), point));
    hit.min_by(|a, b| (a.rect[2] * a.rect[3]).total_cmp(&(b.rect[2] * b.rect[3])))
}

/// Every icon with its label, and every icon within a text with its part of that.
fn prompts(parts: &[Part]) -> Vec<Prompt> {
    let mut all = Vec::new();
    let mut taken = Vec::new();
    for icon in parts {
        let What::Icon(name) = &icon.what else { continue };
        if name.is_empty() {
            continue;
        }
        let mut rect = icon.rect;
        if let Some((at, words)) = label(parts, icon) {
            taken.push(at);
            let (own, within) = split(words, parts[at].rect);
            all.extend(within);
            rect = own.map_or(rect, |own| both(rect, own));
        }
        all.push(Prompt { name: name.clone(), rect });
    }
    for (at, part) in parts.iter().enumerate() {
        if let What::Words(words) = &part.what
            && !taken.contains(&at)
        {
            all.extend(split(words, part.rect).1);
        }
    }
    all
}

/// The text that belongs to the icon: in the smallest widget around it that has any on its line, the one next to it, on the side all have it there.
fn label<'a>(parts: &'a [Part], icon: &Part) -> Option<(usize, &'a str)> {
    let middle = icon.rect[1] + icon.rect[3] / 2.0;
    for around in icon.within.iter().rev() {
        let mut line: Vec<(usize, &Part)> =
            parts.iter().enumerate().filter(|(_, p)| p.within.contains(around) && on_line(p.rect, middle) && p.rect[3] <= 4.0 * icon.rect[3]).collect();
        if !line.iter().any(|(_, p)| matches!(p.what, What::Words(_))) {
            continue;
        }
        line.sort_by(|a, b| a.1.rect[0].total_cmp(&b.1.rect[0]));
        let place = line.iter().position(|(_, p)| p.rect == icon.rect && p.what == icon.what)?;
        let first_is_icon = matches!(line[0].1.what, What::Icon(_));
        let beside = if first_is_icon { line.get(place + 1) } else { place.checked_sub(1).and_then(|i| line.get(i)) };
        let &(at, part) = beside?;
        let What::Words(words) = &part.what else { return None };
        let gap = (part.rect[0] - (icon.rect[0] + icon.rect[2])).max(icon.rect[0] - (part.rect[0] + part.rect[2]));
        return (gap <= 3.0 * icon.rect[3]).then_some((at, words));
    }
    None
}

/// The part of a text that is not for an icon within it, and its icons with theirs. A label is before its icon if the text begins with one, else after it.
fn split(words: &str, [x, y, w, h]: Rect) -> (Option<Rect>, Vec<Prompt>) {
    let runs: Vec<&str> = words.split('~').collect();
    // How far along what is: the icons by name, and where the letters of the labels begin and end.
    let (mut at, mut icons, mut labels) = (0.0, Vec::new(), Vec::new());
    if runs.len() % 2 == 0 {
        return (Some([x, y, w, h]), Vec::new());
    }
    for (i, run) in runs.iter().enumerate() {
        if i % 2 == 0 {
            let (start, wide) = (run.len() - run.trim_start().len(), |s: &str| s.chars().map(em).sum::<f32>());
            if !run.trim().is_empty() {
                labels.push([at + wide(&run[..start]), at + wide(run.trim_end())]);
            }
            at += wide(run);
        } else if run.starts_with("INPUT_") || run.starts_with("ACTION_") {
            icons.push((run, [at, at + 1.2]));
            at += 1.2;
        }
    }
    let Some(first) = icons.first() else { return (Some([x, y, w, h]), Vec::new()) };
    let piece = |from: f32, to: f32| [x + w * from / at, y, w * (to - from) / at, h];
    let label_first = labels.first().is_some_and(|label| label[0] < first.1[0]);
    let (mut found, mut from) = (Vec::new(), 0.0);
    for (i, (name, [start, end])) in icons.iter().enumerate() {
        // Up to the middle of the room before what comes next.
        let to = if label_first {
            labels.iter().find(|label| label[0] >= *end).map(|next| f32::midpoint(*end, next[0]))
        } else {
            icons.get(i + 1).map(|(_, next)| f32::midpoint(labels.iter().rfind(|l| l[1] <= next[0]).map_or(*start, |l| l[1].max(*end)), next[0]))
        };
        let last = i + 1 == icons.len();
        found.push(Prompt { name: (**name).to_owned(), rect: piece(from, to.unwrap_or(at)) });
        from = to.unwrap_or(at);
        if last && label_first && from < at {
            return (Some(piece(from, at)), found);
        }
    }
    (None, found)
}

/// About how wide a letter is, for its height.
fn em(c: char) -> f32 {
    match c {
        ' ' => 0.26,
        'i' | 'l' | 'j' | 'I' | '.' | ',' | ':' | '\'' | '!' | '|' => 0.27,
        'f' | 'r' | 't' | '-' | '(' | ')' => 0.35,
        'm' | 'w' | 'M' | 'W' => 0.85,
        c if c.is_uppercase() => 0.65,
        _ => 0.54,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn icon(name: &str, x: f32, within: &[u64]) -> Part {
        Part { what: What::Icon(name.into()), rect: [x, 2060.0, 60.0, 60.0], within: within.to_vec() }
    }

    fn words(text: &str, x: f32, wide: f32, within: &[u64]) -> Part {
        Part { what: What::Words(text.into()), rect: [x, 2055.0, wide, 70.0], within: within.to_vec() }
    }

    fn at(parts: &[Part], x: f32) -> Option<String> {
        under(&prompts(parts), [x, 2090.0]).map(|p| p.name.clone())
    }

    #[test]
    fn the_names_of_the_titles_inputs_are_buttons() {
        for (name, wanted) in [
            ("INPUT_FRONTEND_ACCEPT", Some(A)),
            ("~INPUT_FRONTEND_CANCEL~", Some(B)),
            ("INPUT_FRONTEND_X|Prompt=1", Some(X)),
            ("INPUT_GAME_MENU_EXTRA_OPTION", Some(Y)),
            ("INPUT_FRONTEND_RS", Some(RIGHT_STICK)),
            // As the title's Settings have them: Back, Apply's (Restore Default) and Restore All.
            ("INPUTHC_0x156f7119", Some(B)),
            ("INPUTHC_0x6db8c62f", Some(X)),
            ("INPUTHC_0x7c0162c0|PromptStyle=1", Some(Y)),
            ("INPUTHC_0x7da48d2a", Some(RIGHT_STICK)),
            // A question's Yes and No.
            ("INPUTHC_0x79767699", Some(A)),
            ("INPUTHC_0xe7d49e21", Some(B)),
            ("INPUTHC_0x51104035", None),
            ("INPUTHC_0x", None),
            ("INPUT_FRONTEND_LT", None),
            ("INPUT_JUMP", None),
            ("", None),
        ] {
            assert_eq!(button(name), wanted, "{name}");
        }
    }

    #[test]
    fn a_label_is_its_icons_on_the_side_all_have_it() {
        // Each prompt in a widget of its own, the label first.
        let own = [words("Apply", 2600.0, 120.0, &[1, 2]), icon("Y", 2730.0, &[1, 2]), words("Back", 2900.0, 100.0, &[1, 3]), icon("B", 3010.0, &[1, 3])];
        // All in one, the icon first.
        let one = [icon("Y", 2600.0, &[1]), words("Apply", 2670.0, 120.0, &[1]), icon("B", 2900.0, &[1]), words("Back", 2970.0, 100.0, &[1])];
        for parts in [own, one] {
            assert_eq!([2650.0, 2760.0].map(|x| at(&parts, x)), [Some("Y".into()), Some("Y".into())]);
            assert_eq!([2950.0, 3040.0].map(|x| at(&parts, x)), [Some("B".into()), Some("B".into())]);
            assert_eq!([2300.0, 2850.0, 3300.0].map(|x| at(&parts, x)), [None, None, None]);
        }
    }

    #[test]
    fn an_icon_within_a_text_has_its_part_of_it() {
        let parts = [words("Show Game ~INPUT_FRONTEND_RS~    Restore All", 2300.0, 600.0, &[1, 2]), icon("INPUT_FRONTEND_Y", 2910.0, &[1, 2])];
        for (x, wanted) in [(2310.0, "RS"), (2550.0, "RS"), (2620.0, "RS"), (2700.0, "Y"), (2880.0, "Y"), (2940.0, "Y")] {
            assert_eq!(at(&parts, x), Some(format!("INPUT_FRONTEND_{wanted}")), "{x}");
        }
        let alone = [words("~INPUT_FRONTEND_CANCEL~ Back   ~INPUT_FRONTEND_ACCEPT~ Select", 100.0, 800.0, &[1])];
        assert_eq!(at(&alone, 200.0).as_deref(), Some("INPUT_FRONTEND_CANCEL"));
        assert_eq!(at(&alone, 800.0).as_deref(), Some("INPUT_FRONTEND_ACCEPT"));
    }

    #[test]
    fn the_bar_of_pc_config_as_the_title_has_it() {
        // (From the log of 23 December 2026, 3840x2160.)
        let part = |what, x, y, wide, tall, own| Part { what, rect: [x, y, wide, tall], within: vec![1, 2, own] };
        let icon = |name: &str, x, own| part(What::Icon(name.into()), x, 2032.0, 83.0, 83.0, own);
        let words = |text: &str, x, wide, own| part(What::Words(text.into()), x, 2022.0, wide, 104.0, own);
        let parts = [
            words("Back", 3575.0, 114.0, 3),
            icon("INPUTHC_0x156f7119", 3691.0, 3),
            words("Apply", 3335.0, 133.0, 4),
            icon("INPUTHC_0x6db8c62f", 3470.0, 4),
            words("Show Game ~INPUT_FRONTEND_RS~    Restore All", 2614.0, 614.0, 5),
            icon("INPUTHC_0x7c0162c0|PromptStyle=1", 3230.0, 5),
        ];
        let at = |x| under(&prompts(&parts), [x, 2076.0]).and_then(|p| button(&p.name));
        assert_eq!([2700.0, 2887.0, 3000.0, 3199.0, 3279.0].map(at), [RIGHT_STICK, RIGHT_STICK, Y, Y, Y].map(Some));
        assert_eq!([3350.0, 3520.0, 3600.0, 3716.0].map(at), [X, X, B, B].map(Some));
    }

    #[test]
    fn a_text_without_an_icon_is_no_prompt() {
        for text in ["Restore All", "50 ~ 60", "~r~Red~s~ words", "~"] {
            assert_eq!(prompts(&[words(text, 100.0, 300.0, &[1])]), [], "{text}");
        }
    }

    #[test]
    fn words_looked_up_without_the_switch_are_not_kept() {
        words_looked_up();
        assert!(ASKED.lock().unwrap().is_empty());
    }

    #[test]
    fn a_text_is_read_to_its_end_and_nothing_where_there_is_none() {
        let long = [b'a'; 400];
        assert_eq!(text_at(long.as_ptr() as u64).len(), 200 - (long.as_ptr() as usize & 7));
        assert_eq!(text_at(c" INPUT_FRONTEND_X".as_ptr() as u64 + 1), "INPUT_FRONTEND_X");
        assert_eq!([0, 0x8000, 0x7fff_ffff_0000].map(text_at), ["", "", ""]);
    }
}
