// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The player's settings on a panel: where the choice stands, what a key does to it, and how it looks. What comes of a change is not done here:
//! every key is answered with what is to be done ([`Act`]).
use std::time::{Duration, Instant};

use super::page::*;

/// How many lines there are for settings; with more of them the page moves along.
const LINES: usize = 14;
/// A value stands for so long before it counts: whoever goes through many of them means the last one.
const RESTS: Duration = Duration::from_millis(450);

#[derive(Clone, PartialEq, Debug)]
pub(super) enum Is {
    /// One of several, and which. The first is what it is if the player says nothing.
    One { of: Vec<String>, at: usize },
    /// A key, or a button of the mouse.
    Key(String),
    /// It does something when it is told to.
    Does,
    /// An environment variable says it.
    Fixed { value: String, by: &'static str },
}

#[derive(Clone, PartialEq, Debug)]
pub(super) struct Item {
    pub(super) key: &'static str,
    pub(super) label: &'static str,
    pub(super) about: String,
    /// What there is to say of when a change counts; nothing: at once.
    pub(super) when: Option<&'static str>,
    pub(super) is: Is,
}

/// One of the menu's pages.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct Leaf {
    pub(super) name: &'static str,
    pub(super) items: Vec<Item>,
}

/// What the player wants of the menu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Do {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Back,
    LeafBefore,
    LeafAfter,
}

/// What comes of it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Act {
    /// A setting gets another value: which one of [`Is::One`].
    Set { key: &'static str, to: usize },
    /// A control gets a key; none: it has none any more.
    Bind { key: &'static str, to: Option<u8> },
    /// An [`Is::Does`] was told to.
    Told(&'static str),
    /// The next key is for a control, whatever it is; or not any more.
    Listen(bool),
    Close,
}

const ESCAPE: u8 = 0x1b;
const DELETE: u8 = 0x2e;

pub(super) struct Menu {
    leaves: Vec<Leaf>,
    leaf: usize,
    /// For each leaf: the item the player is at, and the first one that is seen.
    places: Vec<(usize, usize)>,
    /// The item the player is at has got another value, and nobody knows of it yet: since when.
    changed: Option<Instant>,
    listening: bool,
    /// What there is to say of the last change, and whether it went wrong.
    said: Option<(String, bool)>,
}

impl Menu {
    pub(super) fn new(leaves: Vec<Leaf>) -> Menu {
        let places = vec![(0, 0); leaves.len()];
        Menu { leaves, leaf: 0, places, changed: None, listening: false, said: None }
    }

    /// The settings as they are by now. The player stays where they are.
    pub(super) fn renew(&mut self, leaves: Vec<Leaf>) {
        self.places.resize(leaves.len(), (0, 0));
        self.leaves = leaves;
        self.leaf = self.leaf.min(self.leaves.len().saturating_sub(1));
        for (leaf, place) in self.leaves.iter().zip(&mut self.places) {
            place.0 = place.0.min(leaf.items.len().saturating_sub(1));
        }
        self.changed = None;
    }

    /// How it went with a change.
    pub(super) fn went(&mut self, key: &str, how: Result<(), String>) {
        let label = self.leaves.iter().flat_map(|leaf| &leaf.items).find(|item| item.key == key).map_or("", |item| item.label);
        let here = self.item().filter(|item| item.key == key).map(|item| item.when.unwrap_or_default());
        self.said = match (how, here) {
            (Err(why), _) => Some((format!("{label}: {why}"), true)),
            (Ok(()), Some(when)) if !when.is_empty() => Some((format!("Saved · {when}"), false)),
            (Ok(()), Some(_)) => Some(("Saved".into(), false)),
            // (The player has gone on already.)
            (Ok(()), None) => return,
        };
    }

    /// Something is wrong that the player should know of.
    pub(super) fn tells(&mut self, wrong: String) {
        self.said = Some((wrong, true));
    }

    /// The next key is for a control.
    pub(super) fn listens(&self) -> bool {
        self.listening
    }

    fn item(&mut self) -> Option<&mut Item> {
        let at = self.places.get(self.leaf)?.0;
        self.leaves.get_mut(self.leaf)?.items.get_mut(at)
    }

    /// The value that nobody knows of yet, if it has stood long enough.
    pub(super) fn due(&mut self, now: Instant) -> Option<Act> {
        self.changed.filter(|&since| now.saturating_duration_since(since) >= RESTS)?;
        self.settle()
    }

    /// ... or at once.
    pub(super) fn settle(&mut self) -> Option<Act> {
        self.changed.take()?;
        let item = self.item()?;
        if let Is::One { at, .. } = item.is { Some(Act::Set { key: item.key, to: at }) } else { None }
    }

    pub(super) fn act(&mut self, what: Do, now: Instant) -> Vec<Act> {
        let mut acts = Vec::new();
        if !matches!(what, Do::Left | Do::Right | Do::Enter) {
            acts.extend(self.settle());
        }
        self.said = None;
        match what {
            Do::Up | Do::Down => self.go(what == Do::Down),
            Do::LeafBefore | Do::LeafAfter => {
                let n = self.leaves.len().max(1);
                self.leaf = (self.leaf + if what == Do::LeafAfter { 1 } else { n - 1 }) % n;
            }
            Do::Back => acts.push(Act::Close),
            Do::Left | Do::Right | Do::Enter => acts.extend(self.turn(what, now)),
        }
        acts
    }

    fn go(&mut self, down: bool) {
        let (Some(leaf), Some((at, top))) = (self.leaves.get(self.leaf), self.places.get_mut(self.leaf)) else { return };
        let n = leaf.items.len().max(1);
        *at = (*at + if down { 1 } else { n - 1 }) % n;
        *top = (*top).clamp((*at + 1).saturating_sub(LINES), *at);
    }

    /// Something is done to the item the player is at.
    fn turn(&mut self, what: Do, now: Instant) -> Option<Act> {
        let item = self.item()?;
        let key = item.key;
        match &mut item.is {
            Is::One { of, at } => {
                let n = of.len().max(1);
                *at = (*at + if what == Do::Left { n - 1 } else { 1 }) % n;
                self.changed = Some(now);
                None
            }
            Is::Key(_) if what == Do::Enter => {
                self.listening = true;
                Some(Act::Listen(true))
            }
            Is::Does if what == Do::Enter => Some(Act::Told(key)),
            Is::Fixed { .. } => {
                self.said = Some(("Managed by launch profile.".into(), true));
                None
            }
            Is::Key(_) | Is::Does => None,
        }
    }

    /// The key that was waited for: a key's or a mouse button's number.
    pub(super) fn heard(&mut self, vk: u8) -> Vec<Act> {
        self.listening = false;
        let mut acts = vec![Act::Listen(false)];
        match (self.item().map(|item| item.key), vk) {
            (_, ESCAPE) => self.said = Some(("Cancelled.".into(), false)),
            (Some(key), DELETE) => acts.push(Act::Bind { key, to: None }),
            (Some(key), vk) => acts.push(Act::Bind { key, to: Some(vk) }),
            (None, _) => {}
        }
        acts
    }

    pub(super) fn page(&self) -> Page {
        self.page_with_vram(None)
    }

    pub(super) fn page_with_vram(&self, vram: Option<[u64; 2]>) -> Page {
        const WIDTH: f32 = 74.0;
        const LEFT_W: f32 = 46.5;
        const RIGHT_X: f32 = LEFT_W + 0.08;
        const RIGHT_W: f32 = WIDTH - RIGHT_X;
        const MARGIN: f32 = 1.45;
        const HIGH: f32 = 2.05;
        const BODY_H: f32 = LINES as f32 * HIGH + 0.9;

        let mut p = Page::wide(WIDTH);

        // 1. Unified AAA 2-row Header bar (1:1 with Classic F10: SETTINGS title + full-width [Q] ... [E] tab bar)
        let y_head = p.more(4.55);
        p.fill([0.0, y_head], [WIDTH, 4.55], HEAD);
        p.fill([0.0, y_head], [0.30, 4.55], ACCENT);
        p.words([MARGIN + 0.25, y_head + 0.22], [18.0, 2.05], "SETTINGS", How::of(TEXT).em(1.55).heading());

        // Spacious horizontal tab strip with [Q] and [E] badges (matching Classic look.rs)
        let ty = y_head + 2.38;
        let th = 1.95;
        p.fill([MARGIN + 0.2, ty + 0.35], [1.45, 1.15], CHOSEN);
        p.words([MARGIN + 0.2, ty + 0.35], [1.45, 1.15], "Q", How::of(TEXT).em(0.76).heading().at(Side::Middle));
        p.fill([WIDTH - MARGIN - 1.65, ty + 0.35], [1.45, 1.15], CHOSEN);
        p.words([WIDTH - MARGIN - 1.65, ty + 0.35], [1.45, 1.15], "E", How::of(TEXT).em(0.76).heading().at(Side::Middle));

        let tab_x0 = MARGIN + 2.4;
        let tab_room = WIDTH - 2.0 * tab_x0;
        let n_tabs = self.leaves.len().max(1);
        let slot_w = tab_room / n_tabs as f32;
        for (i, leaf) in self.leaves.iter().enumerate() {
            let label = leaf.name.to_ascii_uppercase();
            let tx = tab_x0 + i as f32 * slot_w;
            let this = i == self.leaf;
            let how = How::of(if this { TEXT } else { MUTED }).em(0.98).heading().at(Side::Middle);
            p.words([tx, ty], [slot_w, th], label, how);
            if this {
                let uw = (slot_w * 0.62).clamp(3.2, slot_w - 0.6);
                p.fill([tx + (slot_w - uw) * 0.5, y_head + 4.35], [uw, 0.20], ACCENT);
            }
        }
        p.rule(0.0);

        // 2. Main 2-column body (Left settings list | Right VRAM + Inspector)
        let y_body = p.more(BODY_H);
        p.fill([RIGHT_X, y_body], [RIGHT_W, BODY_H], HEAD);
        p.fill([LEFT_W, y_body], [0.08, BODY_H], LINE);

        let (items, (at, top)) = match (self.leaves.get(self.leaf), self.places.get(self.leaf)) {
            (Some(leaf), Some(&place)) => (&leaf.items[..], place),
            _ => (&[][..], (0, 0)),
        };

        let list_y0 = y_body + 0.45;
        for line in 0..LINES {
            let y = list_y0 + line as f32 * HIGH;
            let Some(item) = items.get(top + line) else { continue };
            let this = top + line == at;
            if this {
                p.fill([0.65, y + 0.08], [LEFT_W - 1.35, HIGH - 0.16], CHOSEN);
                p.fill([0.65, y + 0.08], [0.26, HIGH - 0.16], ACCENT);
            } else if line + 1 < LINES {
                p.fill([MARGIN, y + HIGH - 0.05], [LEFT_W - 2.0 * MARGIN, 0.05], LINE);
            }
            let label_how = How::of(if this { TEXT } else { QUIET }).em(0.96);
            p.words([MARGIN + 0.2, y], [24.0, HIGH], item.label, if this { label_how.bold() } else { label_how });

            // AAA value rendering: Pill switch for on/off, Keycap for Key, ‹ VALUE › + pips for choices
            let val_x = 25.8;
            let val_w = LEFT_W - val_x - MARGIN - 0.4;
            match &item.is {
                _ if this && self.listening => {
                    p.fill([val_x + 1.4, y + 0.28], [val_w - 1.4, HIGH - 0.56], CHOSEN);
                    p.words([val_x, y], [val_w, HIGH], "PRESS KEY...", How::of(WARN).em(0.88).bold().at(Side::Right));
                }
                Is::One { of, at: cur } => {
                    let raw = of.get(*cur).map(|s| s.as_str()).unwrap_or("");
                    let lower = raw.to_ascii_lowercase();
                    let is_toggle = matches!(lower.as_str(), "on" | "off" | "enabled" | "disabled");
                    if is_toggle {
                        let on = matches!(lower.as_str(), "on" | "enabled");
                        let pill_w = 4.6;
                        let pill_h = 1.12;
                        let px = val_x + val_w - pill_w;
                        let py = y + (HIGH - pill_h) * 0.5;
                        p.fill([px, py], [pill_w, pill_h], if on { ACCENT } else { LINE });
                        p.words([px, py], [pill_w, pill_h], if on { "ON" } else { "OFF" }, How::of(if on { TEXT } else { QUIET }).em(0.82).bold().at(Side::Middle));
                    } else {
                        let disp = if raw.starts_with("default (") && raw.ends_with(')') {
                            raw[9..raw.len() - 1].to_owned()
                        } else {
                            raw.to_owned()
                        };
                        let text_col = if this { TEXT } else if *cur == 0 { QUIET } else { VALUE };
                        if this {
                            p.words([val_x, y], [1.2, HIGH], "\u{2039}", How::of(ACCENT).em(1.25).bold());
                            p.words([val_x + val_w - 1.2, y], [1.2, HIGH], "\u{203a}", How::of(ACCENT).em(1.25).bold().at(Side::Right));
                            p.words([val_x + 1.2, y], [val_w - 2.4, HIGH - 0.25], disp, How::of(text_col).em(0.94).bold().at(Side::Middle));
                            // Segmented step pips underneath value
                            let n = of.len().clamp(1, 10);
                            let pip_gap = 0.22;
                            let pip_w = ((val_w - 3.6 - pip_gap * (n.saturating_sub(1)) as f32) / n as f32).clamp(0.45, 1.45);
                            let total_w = pip_w * n as f32 + pip_gap * (n.saturating_sub(1)) as f32;
                            let px0 = val_x + (val_w - total_w) * 0.5;
                            let py = y + HIGH - 0.24;
                            let active_pip = (*cur * n) / of.len().max(1);
                            for idx in 0..n {
                                p.fill([px0 + idx as f32 * (pip_w + pip_gap), py], [pip_w, 0.12], if idx == active_pip { ACCENT } else { EDGE });
                            }
                        } else {
                            p.words([val_x, y], [val_w, HIGH], disp, How::of(text_col).em(0.94).at(Side::Right));
                        }
                    }
                }
                Is::Key(key) => {
                    let cap_w = (key.chars().count() as f32 * 0.65 + 1.8).clamp(3.6, val_w);
                    let cap_h = 1.24;
                    let cx = val_x + val_w - cap_w;
                    let cy = y + (HIGH - cap_h) * 0.5;
                    p.fill([cx, cy], [cap_w, cap_h], if this { ACCENT } else { EDGE });
                    p.fill([cx + 0.08, cy + 0.08], [cap_w - 0.16, cap_h - 0.16], CHOSEN);
                    p.words([cx, cy], [cap_w, cap_h], key.clone(), How::of(TEXT).em(0.86).bold().at(Side::Middle));
                }
                Is::Does => {
                    let bw = 5.4;
                    let bh = 1.2;
                    let bx = val_x + val_w - bw;
                    let by = y + (HIGH - bh) * 0.5;
                    p.fill([bx, by], [bw, bh], if this { ACCENT } else { LINE });
                    p.words([bx, by], [bw, bh], "APPLY", How::of(if this { TEXT } else { QUIET }).em(0.80).bold().at(Side::Middle));
                }
                Is::Fixed { value, .. } => {
                    p.words([val_x, y], [val_w, HIGH], value.clone(), How::of(MUTED).em(0.92).at(Side::Right));
                }
            }
        }

        // Scroll thumb on right edge of left column
        if items.len() > LINES {
            let track_h = LINES as f32 * HIGH;
            let n = items.len() as f32;
            p.fill([LEFT_W - 0.34, list_y0], [0.12, track_h], LINE);
            p.fill([LEFT_W - 0.34, list_y0 + track_h * top as f32 / n], [0.12, (track_h * LINES as f32 / n).max(1.2)], ACCENT);
        }

        // 3. Right Inspector Pane: Live VRAM Bar + Concise AAA Description & Status Badge
        let ix = RIGHT_X + 1.3;
        let iw = RIGHT_W - 2.6;
        let mut iy = y_body + 1.0;

        if let Some([used, budget]) = vram {
            let used_gb = used as f64 / f64::from(1u32 << 30);
            let bud_gb = budget.max(1) as f64 / f64::from(1u32 << 30);
            let part = (used as f32 / budget.max(1) as f32).clamp(0.0, 1.0);
            let vcol = if part > 0.94 { BAD } else if part > 0.80 { WARN } else { GOOD };
            p.fill([ix, iy], [iw, 4.15], CHOSEN);
            p.fill([ix, iy], [iw, 0.08], EDGE);
            p.words([ix + 0.7, iy + 0.45], [iw - 1.4, 1.1], "VRAM BUDGET", How::of(MUTED).em(0.84).heading());
            p.words([ix + 0.7, iy + 0.45], [iw - 1.4, 1.1], format!("{used_gb:.1} / {bud_gb:.1} GB"), How::of(vcol).em(0.88).bold().at(Side::Right));
            p.fill([ix + 0.7, iy + 1.95], [iw - 1.4, 0.42], GROUND);
            p.fill([ix + 0.7, iy + 1.95], [(iw - 1.4) * part, 0.42], vcol);
            let status = if part > 0.94 { "OVER BUDGET" } else if part > 0.80 { "TIGHT" } else { "OPTIMAL" };
            p.words([ix + 0.7, iy + 2.68], [iw - 1.4, 1.0], status, How::of(vcol).em(0.80).heading());
            iy += 5.1;
        }

        let item = items.get(at);
        if let Some(it) = item {
            p.words([ix, iy], [iw, 1.85], it.label.to_ascii_uppercase(), How::of(TEXT).em(1.30).heading());
            iy += 2.0;
            p.fill([ix, iy], [2.8, 0.16], ACCENT);
            iy += 0.65;

            // Crisp single-word/short status badge
            let (badge_txt, badge_col) = match (&it.is, it.when) {
                (Is::Fixed { .. }, _) => ("LOCKED", BAD),
                (_, Some(w)) if w.contains("restart") || w.contains("Restart") || w.contains("start") => ("RESTART REQUIRED", WARN),
                (_, Some(_)) => ("RELOADS SCENE", WARN),
                _ => ("LIVE", GOOD),
            };
            let bw = (badge_txt.chars().count() as f32 * 0.54 + 1.4).min(iw);
            p.fill([ix, iy], [bw, 1.24], CHOSEN);
            p.words([ix, iy], [bw, 1.24], badge_txt, How::of(badge_col).em(0.82).heading().at(Side::Middle));
            iy += 1.85;

            let desc_h = (y_body + BODY_H - iy - 3.0).max(4.0);
            p.words([ix, iy], [iw, desc_h], concise_about(&it.about), How::of(QUIET).em(0.92).wrap());

            if let Some((text, wrong)) = &self.said {
                let sy = y_body + BODY_H - 2.3;
                p.fill([ix, sy], [iw, 1.65], CHOSEN);
                p.fill([ix, sy], [0.20, 1.65], if *wrong { BAD } else { GOOD });
                p.words([ix + 0.6, sy], [iw - 0.9, 1.65], text.clone(), How::of(if *wrong { BAD } else { GOOD }).em(0.84).bold());
            } else if matches!(it.is, Is::Fixed { .. }) {
                let sy = y_body + BODY_H - 2.3;
                p.words([ix, sy], [iw, 1.65], "Managed by launch profile.", How::of(WARN).em(0.84));
            }
        }

        // 4. Footer Bar: Clean AAA key prompts + item index
        p.rule(0.0);
        let y_foot = p.more(2.15);
        p.fill([0.0, y_foot], [WIDTH, 2.15], HEAD);
        let keys = match item.map(|i| &i.is) {
            _ if self.listening => "[ESC] Cancel     [DEL] Unbind",
            Some(Is::Key(_)) => "[\u{2191}\u{2193}] Navigate     [ENTER] Rebind     [Q / E] Tab     [ESC] Close",
            Some(Is::Does) => "[\u{2191}\u{2193}] Navigate     [ENTER] Apply     [Q / E] Tab     [ESC] Close",
            _ => "[\u{2191}\u{2193}] Navigate     [\u{2190}\u{2192}] Adjust     [Q / E] Tab     [ESC] Close",
        };
        p.words([MARGIN, y_foot], [WIDTH - 10.0, 2.15], keys, How::of(MUTED).em(0.86));
        if !items.is_empty() {
            p.words([WIDTH - 10.0, y_foot], [10.0 - MARGIN, 2.15], format!("{} / {}", at + 1, items.len()), How::of(QUIET).em(0.86).bold().at(Side::Right));
        }
        p
    }
}

/// Keeps F10 descriptions crisp and AAA-grade (max 2 short sentences, zero launcher/dev chatter).
fn concise_about(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() <= 135 {
        return trimmed.to_owned();
    }
    if let Some(pos) = trimmed.find(". ") {
        let first = &trimmed[..=pos];
        if first.len() >= 28 {
            return first.to_owned();
        }
        if let Some(pos2) = trimmed[pos + 2..].find(". ") {
            return trimmed[..=pos + 2 + pos2].to_owned();
        }
    }
    trimmed.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(key: &'static str, is: Is) -> Item {
        Item { key, label: key, about: format!("about {key}"), when: None, is }
    }

    fn one(key: &'static str, n: usize) -> Item {
        item(key, Is::One { of: (0..n).map(|i| format!("{key}{i}")).collect(), at: 0 })
    }

    fn menu() -> Menu {
        let keys = vec![item("Jump", Is::Key("Space".into())), item("back", Is::Does), item("set", Is::Fixed { value: "on".into(), by: "LARP_SET" })];
        let many: Vec<Item> = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p"].into_iter().map(|k| one(k, 3)).collect();
        Menu::new(vec![Leaf { name: "Picture", items: many }, Leaf { name: "Keys", items: keys }])
    }

    #[test]
    fn a_value_counts_once_it_stands_or_the_player_goes_on() {
        let (mut m, t) = (menu(), Instant::now());
        let later = |ms| t + Duration::from_millis(ms);
        assert_eq!(m.act(Do::Right, t), []);
        assert_eq!(m.act(Do::Right, later(200)), []);
        assert!(m.changed.is_some() && m.page().text().contains(&"a2"));
        assert_eq!(m.due(later(400)), None, "not that long since the last key");
        assert_eq!(m.due(later(700)), Some(Act::Set { key: "a", to: 2 }));
        assert_eq!((m.due(later(9000)), m.changed.is_some()), (None, false));
        // Round and round; and whoever goes on has made up their mind.
        assert_eq!(m.act(Do::Right, later(1000)), []);
        assert_eq!(m.act(Do::Left, later(1100)), []);
        assert_eq!(m.act(Do::Down, later(1200)), [Act::Set { key: "a", to: 2 }]);
        assert_eq!(m.act(Do::Left, later(1300)), []);
        assert_eq!(m.act(Do::Back, later(1400)), [Act::Set { key: "b", to: 2 }, Act::Close]);
        assert_eq!(m.act(Do::LeafAfter, later(1500)), []);
    }

    #[test]
    fn the_page_moves_along_with_the_player() {
        let (mut m, t) = (menu(), Instant::now());
        let seen = |m: &Menu| {
            m.page()
                .marks
                .into_iter()
                .filter_map(|mk| match mk {
                    Mark::Words { at, text, .. } if at[0] < 38.0 && at[1] > 4.5 && text.len() == 1 && text.is_ascii() => Some(text),
                    _ => None,
                })
                .collect::<String>()
        };
        assert_eq!(seen(&m), "abcdefghijklmn");
        for _ in 0..14 {
            m.act(Do::Down, t);
        }
        assert_eq!((seen(&m).as_str(), m.item().unwrap().key), ("bcdefghijklmno", "o"));
        m.act(Do::Down, t);
        m.act(Do::Down, t);
        assert_eq!((seen(&m).as_str(), m.item().unwrap().key), ("abcdefghijklmn", "a"), "the first follows the last");
        m.act(Do::Up, t);
        assert_eq!((seen(&m).as_str(), m.item().unwrap().key), ("cdefghijklmnop", "p"));
        assert!(m.page().text().contains(&"16 / 16"));
        // Fewer of them: nobody stands beside the page.
        let mut fewer = menu().leaves;
        fewer[0].items.truncate(3);
        m.renew(fewer);
        assert_eq!(m.item().unwrap().key, "c");
        m.renew(Vec::new());
        assert!(m.item().is_none() && m.act(Do::Down, t).is_empty() && m.act(Do::Right, t).is_empty());
        m.page();
    }

    #[test]
    fn a_control_gets_the_next_key() {
        let (mut m, t) = (menu(), Instant::now());
        m.act(Do::LeafAfter, t);
        assert_eq!(m.act(Do::Right, t), [], "only Enter begins that");
        assert_eq!(m.act(Do::Enter, t), [Act::Listen(true)]);
        assert!(m.listens() && m.page().text().contains(&"PRESS KEY..."));
        assert_eq!(m.heard(b'E'), [Act::Listen(false), Act::Bind { key: "Jump", to: Some(b'E') }]);
        assert!(!m.listens());
        m.act(Do::Enter, t);
        assert_eq!(m.heard(DELETE), [Act::Listen(false), Act::Bind { key: "Jump", to: None }]);
        m.act(Do::Enter, t);
        assert_eq!(m.heard(ESCAPE), [Act::Listen(false)]);
        m.act(Do::Down, t);
        assert_eq!(m.act(Do::Enter, t), [Act::Told("back")]);
        // What the environment says stays (no raw LARP_* env names exposed in AAA UI).
        m.act(Do::Down, t);
        assert_eq!(m.act(Do::Right, t), []);
        assert!(m.changed.is_none() && m.page().text().iter().any(|t| t.contains("launch profile")));
        // The one that does something is told by Enter alone, and the last page is followed by the first.
        m.act(Do::Up, t);
        assert_eq!(m.act(Do::Left, t), []);
        m.act(Do::LeafAfter, t);
        assert_eq!(m.item().unwrap().key, "a");
    }

    #[test]
    fn what_went_wrong_is_said_until_the_next_key() {
        let (mut m, t) = (menu(), Instant::now());
        m.leaves[0].items[0].when = Some("Restart required");
        assert!(m.page().text().contains(&"RESTART REQUIRED"));
        m.went("a", Err("the disk is full".into()));
        let page = m.page();
        assert!(page.text().contains(&"a: the disk is full"));
        m.act(Do::Down, t);
        assert!(!m.page().text().contains(&"a: the disk is full"));
        // It went well: that is said where the player is, not of what they have left.
        m.went("a", Ok(()));
        assert!(m.said.is_none());
        m.went("b", Ok(()));
        assert!(m.page().text().contains(&"Saved"));
        m.act(Do::Up, t);
        m.went("a", Ok(()));
        assert!(m.page().text().contains(&"Saved · Restart required"));
    }
}
