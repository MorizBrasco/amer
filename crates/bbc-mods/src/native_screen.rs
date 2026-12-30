//! The executable's own Settings screen (the one its "Settings" entry opens) filled with the
//! mods' switches and choices, for the "Mod Settings" pause entry (`crate::pause_entries` requests
//! it, then lets the executable open its Settings screen).
//!
//! Rows are the executable's own slider (a list of values) and toggle (off/on) items, built with
//! its own vtable methods; their layouts and the screen-filling sequence were measured from the
//! executable.
//!
//! From fxceless's bbc-mods (GPL-3.0-or-later), changed; see `lib.rs`.

use std::cell::UnsafeCell;
use std::ffi::{CStr, c_char, c_void};
use std::mem::offset_of;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::switches;

// `settings screen` detours: prologues verified against the supported executable (0 RIP-relative).
pub(crate) const RVA_FILL_TABS: usize = 0x023A_5590;
pub(crate) const PROLOGUE_FILL_TABS: &[u8] = &[
    0x56, 0x57, 0x48, 0x83, 0xEC, 0x58, 0x48, 0x89, 0xCE, 0x48, 0x81, 0xC1, 0xD8, 0x0E, 0x00, 0x00,
];
pub(crate) const RVA_FILL_ROWS: usize = 0x0239_D470;
pub(crate) const PROLOGUE_FILL_ROWS: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xEC, 0xB8,
    0x01, 0x00, 0x00,
];
pub(crate) const RVA_SCREEN_UPDATE: usize = 0x023A_5BF0;
pub(crate) const PROLOGUE_SCREEN_UPDATE: &[u8] = &[
    0x56, 0x48, 0x83, 0xEC, 0x20, 0x80, 0xB9, 0x8C, 0x1B, 0x00, 0x00, 0x01, 0x48, 0x89, 0xCE,
];
/// The footer's Restore All (the screen): sets every modified row of the tab to its default, then writes the
/// title's own settings. It is held, and asks first.
pub(crate) const RVA_RESTORE_ALL: usize = 0x023A_6F10;
pub(crate) const PROLOGUE_RESTORE_ALL: &[u8] = &[
    0x56, 0x48, 0x83, 0xEC, 0x50, 0x48, 0x89, 0xCE, 0x48, 0x8D, 0x4C, 0x24, 0x28, 0x4C, 0x8D, 0x44, 0x24, 0x30,
];
/// The footer's Restore Default (the screen): the same for the row in focus. On a host's screen it is that
/// screen's Apply.
pub(crate) const RVA_RESTORE_DEFAULT: usize = 0x023A_70B0;
pub(crate) const PROLOGUE_RESTORE_DEFAULT: &[u8] = &[
    0x56, 0x57, 0x48, 0x83, 0xEC, 0x58, 0x48, 0x8D, 0x44, 0x24, 0x28, 0x4C, 0x8D, 0x44, 0x24, 0x38,
];
/// The setter of the screen's bound bools.
const RVA_SET_SCREEN_BOOL: usize = 0x00B8_4C10;
/// In the screen: whether Restore Default can be pressed, and Restore All.
const OFF_CAN_RESTORE_DEFAULT: usize = 0x1B80;
const OFF_CAN_RESTORE_ALL: usize = 0x1B81;

pub(crate) const SLOT_SETTINGS_APP_EXIT: u32 = 0x061B_3240; // the settings app exit slot
pub(crate) const EXP_SETTINGS_APP_EXIT: usize = 0x0235_0EC0;

const RVA_CLEAR_CATEGORIES: usize = 0x0599_9FC0;
const RVA_GET_BINDING_CTX: usize = 0x0078_7A40;
const RVA_BIND_CATEGORIES: usize = 0x0038_AB60;
const HASH_SETTINGS_SCREEN_TITLE: u32 = 0x7021_D371;
const BINDING_CATEGORIES_KEY: u32 = 0xB565_DA65;
/// The title's own Display tab's category hashes (`the tab-filling function`, 0x023A_5647): its icon, its
/// label ("Display") and its kind. `the add-category function`'s arguments after the id are (icon, label,
/// kind), kept at +0x34, +0x38 and +0x3C of the category; our tabs take Display's icon and kind and their own
/// label (passed as the icon before 2026-12-10, so every tab of ours read "Display").
const DISPLAY_TAB_ICON: u32 = 0x17D8_2A47;
const TAB_KIND: u32 = 0xE4DF_46D5;

/// Mod Settings' tab of each mod: mods that change the world share "World Settings", each a section of it
/// under its own name; the rest are a tab each.
fn tab_of(group: &str) -> &str {
    match group {
        "Classic Mode" | "Gameplay" => "World Settings",
        g => g,
    }
}

// Our text hashes: `0xBEBE_0000 | slot` (slot = hash & 0x7FF; bit 0x800 flips to make the
// screen fetch a changed text again). Slot 0x07 is the sidebar label (`pause_entries`).
const HASH_PREFIX_MASK: u32 = 0xFFFF_F000;
const HASH_PREFIX: u32 = 0xBEBE_0000;
const HASH_GEN_BIT: u32 = 0x0800;
const HASH_SLOT_MASK: u32 = 0x07FF;
const HASH_TITLE_MODS: u32 = 0xBEBE_0009;
const FIRST_DYNAMIC_SLOT: u32 = 0x0010;

/// Our row items (trailing metadata `kind`).
const KIND_ROW: u32 = 7;

pub(crate) const SCREEN_NONE: u32 = 0;
pub(crate) const SCREEN_MODS: u32 = 2;
/// The Keyboard & Mouse screen (`switches::kbm_tabs`), opened by its own pause menu entry.
pub(crate) const SCREEN_KBM: u32 = 3;
/// The HDR Calibration screen (`switches::hdr_tabs`), opened by its own pause menu entry.
pub(crate) const SCREEN_HDR: u32 = 4;
/// PC Config (`switches::HostScreen`), with its own pause menu entry.
pub(crate) const SCREEN_PC_CONFIG: u32 = 5;

/// Before the help of the HDR Calibration rows a host shows.
const HDR_NOTE: &str = "Changes the picture at once and is saved, without Apply. ";

fn host_screen(kind: u32) -> Option<switches::HostScreen> {
    match kind {
        SCREEN_PC_CONFIG => switches::pc_config(),
        _ => None,
    }
}

/// Whether the HDR Calibration screen is the one shown now (its test pattern shows with it).
pub fn hdr_screen_open() -> bool {
    ACTIVE_SCREEN.load(Ordering::Acquire) == SCREEN_HDR
}

/// PC Config is the Settings screen shown now.
pub fn host_screen_open() -> bool {
    ACTIVE_SCREEN.load(Ordering::Acquire) == SCREEN_PC_CONFIG
}

pub(crate) static ORIG_FILL_TABS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ORIG_FILL_ROWS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ORIG_SCREEN_UPDATE: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ORIG_RESTORE_ALL: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ORIG_RESTORE_DEFAULT: AtomicUsize = AtomicUsize::new(0);
pub(crate) static ORIG_SETTINGS_APP_EXIT: AtomicUsize = AtomicUsize::new(0);
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

static UI_GEN: AtomicU32 = AtomicU32::new(1);
static SUPPRESS_TOGGLE_CALLBACK: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);

/// The screen the next `tab filling` builds (set by `pause_menu` at the launch) and when.
static PENDING_SCREEN: AtomicU32 = AtomicU32::new(SCREEN_NONE);
static PENDING_MS: AtomicU64 = AtomicU64::new(0);
/// The screen the open Settings app shows, and which `settings screen` it is.
static ACTIVE_SCREEN: AtomicU32 = AtomicU32::new(SCREEN_NONE);
static ACTIVE_MENU: AtomicUsize = AtomicUsize::new(0);
static CLOCK: OnceLock<std::time::Instant> = OnceLock::new();

fn now_ms() -> u64 {
    CLOCK.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Asks the next Settings screen to be ours (`SCREEN_MODS`).
pub(crate) fn request(screen: u32) {
    PENDING_SCREEN.store(screen, Ordering::Release);
    PENDING_MS.store(now_ms().max(1), Ordering::Release);
}

fn take_pending() -> u32 {
    let screen = PENDING_SCREEN.swap(SCREEN_NONE, Ordering::AcqRel);
    let at = PENDING_MS.swap(0, Ordering::AcqRel);
    if screen != SCREEN_NONE && now_ms().saturating_sub(at) <= 3_000 { screen } else { SCREEN_NONE }
}

/// Our labels for `the text lookup` (called by `pause_entries`'s hook): every `0xBEBE_0xxx` hash
/// but the sidebar label, and the Settings screen's title while ours is shown.
pub(crate) fn text_for(hash: u32) -> Option<*const c_char> {
    if (hash & HASH_PREFIX_MASK) == HASH_PREFIX {
        return Some(get_text(hash));
    }
    if hash == HASH_SETTINGS_SCREEN_TITLE && ACTIVE_SCREEN.load(Ordering::Acquire) == SCREEN_MODS {
        return Some(get_text(HASH_TITLE_MODS));
    }
    if hash == HASH_SETTINGS_SCREEN_TITLE && ACTIVE_SCREEN.load(Ordering::Acquire) == SCREEN_KBM {
        return Some(c"KEYBOARD & MOUSE".as_ptr());
    }
    if hash == HASH_SETTINGS_SCREEN_TITLE && ACTIVE_SCREEN.load(Ordering::Acquire) == SCREEN_HDR {
        return Some(c"HDR CALIBRATION".as_ptr());
    }
    if hash == HASH_SETTINGS_SCREEN_TITLE && ACTIVE_SCREEN.load(Ordering::Acquire) == SCREEN_PC_CONFIG {
        return Some(c"PC CONFIG".as_ptr());
    }
    None
}

/// The footer's *Restore Default* and *Restore All*.
const HASH_RESTORE_DEFAULT: u32 = 0x9D29_1409;
const HASH_RESTORE_ALL: u32 = 0xE3F7_6E0C;
/// What the footer shows for *Restore All* on PC Config and HDR Calibration, if the host has a prompt to add there.
static RESTORE_ALL_TEXT: AtomicPtr<c_char> = AtomicPtr::new(std::ptr::null_mut());

/// Sets the footer's text for *Restore All* on PC Config and HDR Calibration. Not *Back*: the pause menu has one
/// too, and looks it up while the screen it returns from is still open, so a prompt there stayed behind in it.
pub fn set_restore_all_text(text: &'static CStr) {
    RESTORE_ALL_TEXT.store(text.as_ptr().cast_mut(), Ordering::Release);
}

/// Our text for a footer text of the title's.
pub(crate) fn footer_text(hash: u32) -> Option<*const c_char> {
    let host = host_screen_open();
    if host && hash == HASH_RESTORE_DEFAULT {
        return Some(c"Apply".as_ptr());
    }
    let all = RESTORE_ALL_TEXT.load(Ordering::Acquire);
    (hash == HASH_RESTORE_ALL && !all.is_null() && (host || hdr_screen_open())).then_some(all.cast_const())
}

fn static_text(hash: u32) -> Option<*const c_char> {
    match hash & !HASH_GEN_BIT {
        HASH_TITLE_MODS => Some(c"MOD SETTINGS".as_ptr()),
        _ => None,
    }
}

// ---------------------------------------------------------------- the screen's rows

/// Where a row's value lives.
#[derive(Clone)]
enum Source {
    /// A mod's switch, by its key.
    Mod(&'static str),
    /// A mod's multi-value row, by its key.
    ModChoice(&'static str),
    /// A row of a host's screen, by the host's number.
    Host(usize),
}

#[derive(Clone)]
struct Row {
    source: Source,
    values: Vec<String>,
    current: usize,
    switch: bool,
    /// For a switch: which value means on.
    on_index: usize,
    /// The value *Restore Default* sets.
    default: usize,
    enabled: bool,
    label_slot: u32,
    desc_slot: u32,
}

struct ScreenSection {
    title_slot: u32,
    rows: Vec<usize>,
}

struct ScreenTab {
    cat_id: u32,
    sections: Vec<ScreenSection>,
}

#[derive(Default)]
struct Screen {
    kind: u32,
    tabs: Vec<ScreenTab>,
    rows: Vec<Row>,
}

static SCREEN: Mutex<Option<Screen>> = Mutex::new(None);

fn screen_lock() -> std::sync::MutexGuard<'static, Option<Screen>> {
    SCREEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The rows of a group of the mods' switches and choices, `note` before each help text.
fn mod_rows(
    screen: &mut Screen,
    slot: &mut impl FnMut(&str) -> u32,
    list: Vec<switches::SwitchEntry>,
    choices: Vec<switches::ChoiceEntry>,
    note: &str,
) -> Vec<usize> {
    let mut rows = Vec::new();
    for c in choices {
        let values = c.values();
        if values.is_empty() {
            continue;
        }
        let current = c.get().min(values.len() - 1);
        // The value now is shown in the label ("Lucia plays as: Vicki").
        let label_slot = slot(&format!("{}: {}", c.label, values[current]));
        let desc_slot = slot(&format!("{note}{}", c.help));
        rows.push(screen.rows.len());
        screen.rows.push(Row {
            source: Source::ModChoice(c.key),
            on_index: 0,
            default: 0,
            current,
            values,
            switch: false,
            enabled: true,
            label_slot,
            desc_slot,
        });
    }
    for t in list {
        let on = t.get();
        let label_slot = match t.detail {
            Some(detail) => slot(&format!("{}: {}", t.label, detail())),
            None => slot(t.label),
        };
        let desc_slot = slot(&format!("{note}{}", t.help));
        rows.push(screen.rows.len());
        screen.rows.push(Row {
            source: Source::Mod(t.key),
            on_index: 1,
            default: 0,
            values: vec!["Off".to_owned(), "On".to_owned()],
            current: usize::from(on),
            switch: true,
            enabled: true,
            label_slot,
            desc_slot,
        });
    }
    rows
}

/// Builds the screen's tabs and rows and writes every text into the text table. Slots are given
/// in order, so a rebuild of the same screen keeps them.
fn build(kind: u32) -> Screen {
    let mut next = FIRST_DYNAMIC_SLOT;
    let mut slot = |text: &str| {
        let s = next.min(HASH_SLOT_MASK);
        next += 1;
        set_text(s, text);
        s
    };
    let mut screen = Screen { kind, ..Default::default() };
    if let Some(host) = host_screen(kind) {
        for tab in (host.tabs)() {
            let cat_id = HASH_PREFIX | slot(&tab.title);
            let mut sections = Vec::new();
            for sec in tab.sections {
                let title_slot = slot(&sec.title.to_uppercase());
                let mut rows = Vec::new();
                for r in sec.rows {
                    if r.values.is_empty() {
                        continue;
                    }
                    let label_slot = slot(&r.label);
                    let desc_slot = slot(&r.help);
                    rows.push(screen.rows.len());
                    screen.rows.push(Row {
                        source: Source::Host(r.id),
                        on_index: r.on.unwrap_or(0),
                        default: r.default,
                        current: r.current.min(r.values.len() - 1),
                        switch: r.on.is_some() && r.values.len() == 2,
                        values: r.values,
                        enabled: r.enabled,
                        label_slot,
                        desc_slot,
                    });
                }
                if !rows.is_empty() {
                    sections.push(ScreenSection { title_slot, rows });
                }
            }
            for (name, list, choices) in switches::kbm_tabs().into_iter().filter(|t| tab.kbm.contains(&t.0)) {
                let title_slot = slot(&name.to_uppercase());
                let rows = mod_rows(&mut screen, &mut slot, list, choices, "Saved at once, without Apply. ");
                if !rows.is_empty() {
                    sections.push(ScreenSection { title_slot, rows });
                }
            }
            if !tab.hdr.is_empty() {
                let (mut list, mut choices) = (Vec::new(), Vec::new());
                for (_, l, c) in switches::hdr_tabs() {
                    list.extend(l);
                    choices.extend(c);
                }
                for (title, keys) in tab.hdr {
                    let title_slot = slot(&title.to_uppercase());
                    let l = keys.iter().filter_map(|k| list.iter().find(|x| x.key == *k).copied()).collect();
                    let c = keys.iter().filter_map(|k| choices.iter().find(|x| x.key == *k).copied()).collect();
                    let rows = mod_rows(&mut screen, &mut slot, l, c, HDR_NOTE);
                    if !rows.is_empty() {
                        sections.push(ScreenSection { title_slot, rows });
                    }
                }
            }
            if !sections.is_empty() {
                screen.tabs.push(ScreenTab { cat_id, sections });
            }
        }
    }
    if kind == SCREEN_MODS || kind == SCREEN_KBM || kind == SCREEN_HDR {
        let tabs = match kind {
            SCREEN_MODS => switches::tabs(),
            SCREEN_KBM => switches::kbm_tabs(),
            _ => switches::hdr_tabs(),
        };
        // (tab name, its label slot, its sections) in the order the tabs were registered.
        let mut built: Vec<(String, u32, Vec<ScreenSection>)> = Vec::new();
        for (group, list, choices) in tabs {
            let tab = if kind == SCREEN_MODS { tab_of(group) } else { group };
            if !built.iter().any(|b| b.0 == tab) {
                let label = slot(tab);
                built.push((tab.to_owned(), label, Vec::new()));
            }
            let title_slot = slot(&group.to_uppercase());
            let rows = mod_rows(&mut screen, &mut slot, list, choices, "");
            if let Some(b) = built.iter_mut().find(|b| b.0 == tab) {
                b.2.push(ScreenSection { title_slot, rows });
            }
        }
        for (_, label, sections) in built {
            screen.tabs.push(ScreenTab { cat_id: HASH_PREFIX | label, sections });
        }
    }
    screen
}

/// A row's value now: a slider's index into its values; a switch's 1 (on) or 0 (off).
fn row_current(ix: usize) -> i32 {
    screen_lock().as_ref().and_then(|s| s.rows.get(ix)).map_or(0, |r| {
        if r.switch { i32::from(r.current == r.on_index) } else { r.current as i32 }
    })
}

/// Whether *Restore Default* has something to do on the row: the footer lights it by the row in focus. The mods'
/// switches never said so. On a host's screen it is *Apply*, so every row says whether a change waits.
fn row_modified(ix: usize) -> bool {
    if let Some(host) = host_screen(ACTIVE_SCREEN.load(Ordering::Acquire)) {
        return (host.waiting)();
    }
    screen_lock().as_ref().and_then(|s| s.rows.get(ix)).is_some_and(|r| r.enabled && r.current != r.default && !r.switch)
}

fn row_enabled(ix: usize) -> bool {
    screen_lock().as_ref().and_then(|s| s.rows.get(ix)).is_some_and(|r| r.enabled)
}

fn row_max(ix: usize) -> i32 {
    screen_lock()
        .as_ref()
        .and_then(|s| s.rows.get(ix))
        .map_or(0, |r| r.values.len().saturating_sub(1).min(i32::MAX as usize) as i32)
}

/// The screen shown now, built anew and redrawn (a row's text changed from elsewhere: a binding taken).
pub fn refresh() {
    let kind = ACTIVE_SCREEN.load(Ordering::Acquire);
    if kind == SCREEN_NONE {
        return;
    }
    let fresh = build(kind);
    *screen_lock() = Some(fresh);
    UI_GEN.fetch_add(1, Ordering::Release);
    DIRTY.store(true, Ordering::Release);
}

/// Rows of more values than this go faster the longer a direction is held.
const LONG_ROW: i32 = 50;
/// The title repeats a held direction every 167 ms, the first time after 530 ms.
const HOLD_GAP: std::time::Duration = std::time::Duration::from_millis(230);

/// How far step `n` of a held direction goes on a row of `values` values: single steps first, then fives, then
/// parts of the row, so that the longest take seconds and a tap is still one value.
fn hold_step(n: u32, values: i32) -> i32 {
    match n {
        0..=3 => 1,
        4..=7 => (values / 100).clamp(1, 5),
        8..=13 => (values / 80).clamp(2, 10),
        _ => (values / 25).clamp(2, 40),
    }
}

/// Where a press takes a long row, `to` being the next value as the title has it. Only while PC Config is on.
fn held(ix: usize, to: i32, max: i32) -> i32 {
    /// The row, the direction, when it last moved and how often without a pause.
    static HELD: Mutex<Option<(usize, i32, std::time::Instant, u32)>> = Mutex::new(None);
    let way = to - row_current(ix);
    if max < LONG_ROW || way.abs() != 1 || switches::pc_config().is_none() {
        return to;
    }
    let now = std::time::Instant::now();
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    let n = match *held {
        Some((row, dir, at, n)) if row == ix && dir == way && now - at < HOLD_GAP => n + 1,
        _ => 0,
    };
    *held = Some((ix, way, now, n));
    (to + way * (hold_step(n, max + 1) - 1)).clamp(0, max)
}

/// Sets a row from the screen; rebuilds the texts and asks the screen to redraw.
fn row_set(ix: usize, to: i32) {
    let (source, kind, to) = {
        let guard = screen_lock();
        let Some(s) = guard.as_ref() else { return };
        let Some(r) = s.rows.get(ix) else { return };
        // A switch is set with 1 (on) / 0 (off): its value index is `on_index` or the other one.
        let to = if r.switch { if to != 0 { r.on_index as i32 } else { 1 - r.on_index as i32 } } else { to };
        if !r.enabled || to < 0 || to as usize >= r.values.len() || to as usize == r.current {
            return;
        }
        (r.source.clone(), s.kind, to)
    };
    match source {
        Source::Mod(key) => {
            let _ = switches::set(key, to != 0);
        }
        Source::ModChoice(key) => {
            let _ = switches::set_choice(key, to as usize);
        }
        Source::Host(id) => {
            if let Some(host) = host_screen(kind) {
                (host.set)(id, to as usize);
            }
        }
    }
    let fresh = build(kind);
    *screen_lock() = Some(fresh);
    UI_GEN.fetch_add(1, Ordering::Release);
    DIRTY.store(true, Ordering::Release);
}

fn is_our_category(cat_id: u32) -> bool {
    screen_lock().as_ref().is_some_and(|s| s.tabs.iter().any(|t| t.cat_id == cat_id))
}

const RVA_ADD_CATEGORY: usize = 0x023A_5790;
const RVA_FIND_OR_CREATE_SECTION: usize = 0x0239_E120;
const RVA_VEC_GROW: usize = 0x022B_E480;
const RVA_SORT_AND_COUNT_SECTIONS: usize = 0x0239_E0A0;
const RVA_SET_ROW_COUNT: usize = 0x0230_F020;
const RVA_SET_VISIBLE_ITEM_COUNT: usize = 0x05A0_ECA0;
const RVA_PUSH_BOOL: usize = 0x0239_EEE0;
const RVA_PUSH_I32: usize = 0x023A_38E0;
const RVA_TOGGLE_SYNC_BASE: usize = 0x0239_EEC0;
const RVA_SET_BOOL_FIELD: usize = 0x022D_A9F0;
const RVA_REFRESH_DESCRIPTION: usize = 0x0239_B480;

// Verified vtable method RVAs for base CSettingUIItem, Slider (`0x061C_ACA0`), and Toggle (`0x061C_5F50`).
const RVA_SLIDER_GET_IFACE: usize = 0x023A_34A0;
const RVA_SLIDER_GET_DESC: usize = 0x0238_1C20;
const RVA_SLIDER_ISA: usize = 0x023A_34D0;
const RVA_SLIDER_RTTI_20: usize = 0x023A_3510;
const RVA_SLIDER_RTTI_28: usize = 0x023A_3530;
const RVA_SLIDER_RTTI_30: usize = 0x022F_BBA0;
const RVA_TOGGLE_GET_IFACE: usize = 0x0239_F880;
const RVA_TOGGLE_GET_DESC: usize = 0x0238_1F50;
const RVA_BASE_ISA: usize = 0x0239_EE10;
const RVA_BASE_RTTI_20: usize = 0x0239_EE40;
const RVA_BASE_RTTI_28: usize = 0x0018_AB70;
const RVA_BASE_RTTI_30: usize = 0x0224_D620;
const RVA_NOOP_RET: usize = 0x0000_4380;
const RVA_RET_ZERO: usize = 0x0000_4810;

// vtable1 (`0x061c5df0`) slots +0x08..+0x20.
const RVA_VT1_GET_LABEL: usize = 0x0239_ECA0;
const RVA_VT1_SLOT2: usize = 0x0042_6320;
const RVA_VT1_SLOT3: usize = 0x0001_CEF0;
const RVA_VT1_SLOT4: usize = 0x0239_ECB0;

// vtable2 (`0x061c5e20`) slots +0x08..+0x40.
const RVA_VT2_GET_DESC: usize = 0x0239_EB80;
const RVA_VT2_SLOT2: usize = 0x0222_1120;
const RVA_VT2_GET_SUBDESC: usize = 0x0239_EB90;

// Stock icon & widget type hashes verified from disassembly (`the tab-filling function`).
const WIDGET_SLIDER_INT: u32 = 0xE870_16BD;
const WIDGET_TOGGLE_BOOL: u32 = 0x21FD_55A2;
const TOGGLE_BINDING_TAG: u32 = 0x471B_54F1;

// the UI renderer binding field hashes (verified from CSettingUIItem & Slider parStructure tables).
const HASH_LABEL: u32 = 0xACEC_22BE; // "Name" (+0x1C)
const HASH_DESC: u32 = 0x2A6B_6DFE; // "Description" (+0x20)
const HASH_IS_ENABLED: u32 = 0x769B_5CD3; // "Enabled" (+0x39)
const HASH_IS_MODIFIED: u32 = 0x654F_7DF1; // (+0x3A)
const HASH_SLIDER_VALUE: u32 = 0xF4E5_3011; // "Value" (+0x68)
const HASH_SLIDER_MAX: u32 = 0x2463_6400; // (+0x70)
const HASH_SLIDER_VAL_MINUS_MIN: u32 = 0x3DBC_F2F4; // (+0x78)
const HASH_SLIDER_MAX_MINUS_MIN: u32 = 0x3790_F4F2; // (+0x7C)

// Custom GXT hash namespace (`0xBEBE_0000..=0xBEBE_0FFF`).
// Bit 11 (`0x0800`) is the generation toggle bit: flipping it forces the UI renderer to re-fetch the
// freshly updated string for the same underlying slot (`hash & 0x07FF`).
const TEXT_SLOTS: usize = 2048;
const TEXT_RINGS: usize = 4;
const TEXT_CAP: usize = 256;

struct TextSlot {
    active: AtomicU8,
    bufs: UnsafeCell<[[u8; TEXT_CAP]; TEXT_RINGS]>,
}

impl TextSlot {
    fn new() -> Self {
        Self {
            active: AtomicU8::new(0),
            bufs: UnsafeCell::new([[0u8; TEXT_CAP]; TEXT_RINGS]),
        }
    }
}

struct TextTable {
    slots: Box<[TextSlot]>,
    write_lock: Mutex<()>,
}

// SAFETY: Readers read only `bufs[active]` via `UnsafeCell::get()` after Acquire load; writers
// serialize via `write_lock` and write exclusively into `bufs[(active + 1) % TEXT_RINGS]`
// before Release store.
unsafe impl Sync for TextTable {}

static TEXTS: OnceLock<&'static TextTable> = OnceLock::new();

fn texts() -> &'static TextTable {
    *TEXTS.get_or_init(|| {
        let mut v = Vec::with_capacity(TEXT_SLOTS);
        for _ in 0..TEXT_SLOTS {
            v.push(TextSlot::new());
        }
        Box::leak(Box::new(TextTable {
            slots: v.into_boxed_slice(),
            write_lock: Mutex::new(()),
        }))
    })
}

fn set_text(hash_or_slot: u32, text: &str) {
    let slot_idx = (hash_or_slot & HASH_SLOT_MASK) as usize;
    let tbl = texts();
    let Some(slot) = tbl.slots.get(slot_idx) else {
        return;
    };
    let _guard = tbl.write_lock.lock().unwrap_or_else(|e| e.into_inner());
    let cur = usize::from(slot.active.load(Ordering::Relaxed)) % TEXT_RINGS;
    let next = (cur + 1) % TEXT_RINGS;
    // Truncate cleanly on a UTF-8 character boundary to fit TEXT_CAP - 1 bytes + NUL.
    let mut end = text.len().min(TEXT_CAP - 1);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    // SAFETY: `write_lock` guarantees exclusive writer access to inactive ring slot `next`.
    // Pointer arithmetic avoids creating any `&mut`/`&` reference to the outer 4-ring array.
    unsafe {
        let dst = slot
            .bufs
            .get()
            .cast::<[u8; TEXT_CAP]>()
            .add(next)
            .cast::<u8>();
        std::ptr::copy_nonoverlapping(text.as_ptr(), dst, end);
        dst.add(end).write(0);
    }
    slot.active.store(next as u8, Ordering::Release);
}

fn get_text(hash: u32) -> *const c_char {
    if let Some(static_ptr) = static_text(hash) {
        return static_ptr;
    }
    let slot_idx = (hash & HASH_SLOT_MASK) as usize;
    let tbl = texts();
    let Some(slot) = tbl.slots.get(slot_idx) else {
        return c"".as_ptr();
    };
    let cur = usize::from(slot.active.load(Ordering::Acquire)) % TEXT_RINGS;
    // SAFETY: `bufs[cur]` was fully written + NUL-terminated before Release store to `active`,
    // and the table is leaked for `'static`. Uses raw pointer arithmetic so no outer-array ref is formed.
    unsafe {
        slot.bufs
            .get()
            .cast::<[u8; TEXT_CAP]>()
            .add(cur)
            .cast::<c_char>()
    }
}
// Exact Engine Struct Layouts (`settings screen` Sections & `CSettingUIItem`)
// ============================================================================

#[repr(C)]
struct SectionInfo {
    header_gxt_hash: u32,
    sort_order: u32,
}

#[repr(C)]
struct Section {
    cap: u32,
    count: u32,
    items: *mut *mut c_void,
    header_hash: u32,
    sort_order: u32,
    has_visible: u8,
    _pad: [u8; 7],
}

#[repr(C)]
struct NativeSliderItem {
    vtable0: *const [usize; 10],
    vtable1: *const [usize; 5],
    vtable2: *const [usize; 9],
    sort_order: u32,
    label_hash: u32,
    desc_hash: u32,
    disabled_reason_hash: u32,
    pad_28: u32,
    extra_hash: u32,
    sub_desc_hash: u32,
    widget_type: u32,
    vis_state: u8,
    is_enabled: u8,
    is_modified: u8,
    _pad3b: [u8; 5],
    // Kept zeroed to match stock slider class `0x061C_ACA0` (whose `+0x58 == 0`).
    _reserved40: [u8; 0x20],
    iface_vtable: *const [usize; 2],
    value: i32,
    min: i32,
    max: i32,
    step: i32,
    value_minus_min: i32,
    max_minus_min: i32,
    // Trailing Rust-owned metadata (strictly past the engine's 0x80-byte slider object).
    kind: u32,
    param: u32,
    last_gen: u32,
    env_locked: u8,
    _pad_end: [u8; 3],
}

#[repr(C)]
struct NativeToggleItem {
    vtable0: *const [usize; 10],
    vtable1: *const [usize; 5],
    vtable2: *const [usize; 9],
    sort_order: u32,
    label_hash: u32,
    desc_hash: u32,
    disabled_reason_hash: u32,
    pad_28: u32,
    extra_hash: u32,
    sub_desc_hash: u32,
    widget_type: u32,
    vis_state: u8,
    is_enabled: u8,
    is_modified: u8,
    _pad3b: [u8; 5],
    flags_40: [u8; 8],
    iface_vtable: *const [usize; 2],
    toggle_tag: u32,
    bool_value: u8,
    _pad55: [u8; 3],
    // Trailing Rust-owned metadata (strictly past the engine's 0x58-byte toggle object).
    kind: u32,
    param: u32,
    last_gen: u32,
    env_locked: u8,
    _pad_end: [u8; 3],
}

// Compile-time verification that every single struct offset matches the supported executable.
const _: () = {
    assert!(std::mem::size_of::<SectionInfo>() == 0x08);
    assert!(std::mem::size_of::<Section>() == 0x20);
    assert!(offset_of!(Section, count) == 0x04);
    assert!(offset_of!(Section, items) == 0x08);
    assert!(offset_of!(Section, header_hash) == 0x10);
    assert!(offset_of!(Section, has_visible) == 0x18);

    assert!(offset_of!(NativeSliderItem, vtable0) == 0x00);
    assert!(offset_of!(NativeSliderItem, vtable1) == 0x08);
    assert!(offset_of!(NativeSliderItem, vtable2) == 0x10);
    assert!(offset_of!(NativeSliderItem, sort_order) == 0x18);
    assert!(offset_of!(NativeSliderItem, label_hash) == 0x1C);
    assert!(offset_of!(NativeSliderItem, desc_hash) == 0x20);
    assert!(offset_of!(NativeSliderItem, disabled_reason_hash) == 0x24);
    assert!(offset_of!(NativeSliderItem, sub_desc_hash) == 0x30);
    assert!(offset_of!(NativeSliderItem, widget_type) == 0x34);
    assert!(offset_of!(NativeSliderItem, vis_state) == 0x38);
    assert!(offset_of!(NativeSliderItem, is_enabled) == 0x39);
    assert!(offset_of!(NativeSliderItem, is_modified) == 0x3A);
    assert!(offset_of!(NativeSliderItem, iface_vtable) == 0x60);
    assert!(offset_of!(NativeSliderItem, value) == 0x68);
    assert!(offset_of!(NativeSliderItem, min) == 0x6C);
    assert!(offset_of!(NativeSliderItem, max) == 0x70);
    assert!(offset_of!(NativeSliderItem, step) == 0x74);
    assert!(offset_of!(NativeSliderItem, value_minus_min) == 0x78);
    assert!(offset_of!(NativeSliderItem, max_minus_min) == 0x7C);
    assert!(offset_of!(NativeSliderItem, kind) == 0x80);

    assert!(offset_of!(NativeToggleItem, vtable0) == 0x00);
    assert!(offset_of!(NativeToggleItem, vtable1) == 0x08);
    assert!(offset_of!(NativeToggleItem, vtable2) == 0x10);
    assert!(offset_of!(NativeToggleItem, sort_order) == 0x18);
    assert!(offset_of!(NativeToggleItem, label_hash) == 0x1C);
    assert!(offset_of!(NativeToggleItem, desc_hash) == 0x20);
    assert!(offset_of!(NativeToggleItem, widget_type) == 0x34);
    assert!(offset_of!(NativeToggleItem, vis_state) == 0x38);
    assert!(offset_of!(NativeToggleItem, is_enabled) == 0x39);
    assert!(offset_of!(NativeToggleItem, is_modified) == 0x3A);
    assert!(offset_of!(NativeToggleItem, iface_vtable) == 0x48);
    assert!(offset_of!(NativeToggleItem, toggle_tag) == 0x50);
    assert!(offset_of!(NativeToggleItem, bool_value) == 0x54);
    assert!(offset_of!(NativeToggleItem, kind) == 0x58);
};

// ============================================================================
// Runtime-Initialized Custom Vtables (Rust-Owned Deleting Destructors)
// ============================================================================

struct Vtables {
    slider_vt0: [usize; 10],
    slider_vt1: [usize; 5],
    slider_vt2: [usize; 9],
    slider_iface: [usize; 2],
    toggle_vt0: [usize; 10],
    toggle_vt1: [usize; 5],
    toggle_vt2: [usize; 9],
    toggle_iface: [usize; 2],
}

static VTABLES: OnceLock<Vtables> = OnceLock::new();

fn build_vtables(base: usize) -> Vtables {
    Vtables {
        slider_vt0: [
            slider_dtor as *const () as usize,
            base + RVA_SLIDER_GET_IFACE,
            base + RVA_SLIDER_GET_DESC,
            base + RVA_SLIDER_ISA,
            base + RVA_SLIDER_RTTI_20,
            base + RVA_SLIDER_RTTI_28,
            base + RVA_SLIDER_RTTI_30,
            slider_init as *const () as usize,
            slider_vis as *const () as usize,
            slider_sync as *const () as usize,
        ],
        slider_vt1: [
            slider_dtor_adj8 as *const () as usize,
            base + RVA_VT1_GET_LABEL,
            base + RVA_VT1_SLOT2,
            base + RVA_VT1_SLOT3,
            base + RVA_VT1_SLOT4,
        ],
        slider_vt2: [
            slider_dtor_adj16 as *const () as usize,
            base + RVA_VT2_GET_DESC,
            base + RVA_VT2_SLOT2,
            base + RVA_VT2_GET_SUBDESC,
            base + RVA_VT2_SLOT2,
            base + RVA_RET_ZERO,
            base + RVA_NOOP_RET,
            base + RVA_RET_ZERO,
            base + RVA_NOOP_RET,
        ],
        slider_iface: [
            slider_dtor_adj96 as *const () as usize,
            slider_on_apply as *const () as usize,
        ],
        toggle_vt0: [
            toggle_dtor as *const () as usize,
            base + RVA_TOGGLE_GET_IFACE,
            base + RVA_TOGGLE_GET_DESC,
            base + RVA_BASE_ISA,
            base + RVA_BASE_RTTI_20,
            base + RVA_BASE_RTTI_28,
            base + RVA_BASE_RTTI_30,
            base + RVA_NOOP_RET,
            toggle_vis as *const () as usize,
            toggle_sync as *const () as usize,
        ],
        toggle_vt1: [
            toggle_dtor_adj8 as *const () as usize,
            base + RVA_VT1_GET_LABEL,
            base + RVA_VT1_SLOT2,
            base + RVA_VT1_SLOT3,
            base + RVA_VT1_SLOT4,
        ],
        toggle_vt2: [
            toggle_dtor_adj16 as *const () as usize,
            base + RVA_VT2_GET_DESC,
            base + RVA_VT2_SLOT2,
            base + RVA_VT2_GET_SUBDESC,
            base + RVA_VT2_SLOT2,
            base + RVA_RET_ZERO,
            base + RVA_NOOP_RET,
            base + RVA_RET_ZERO,
            base + RVA_NOOP_RET,
        ],
        toggle_iface: [
            toggle_dtor_adj72 as *const () as usize,
            toggle_on_change as *const () as usize,
        ],
    }
}

// ============================================================================
// Custom Slider Virtual Methods
// ============================================================================

unsafe extern "system" fn slider_dtor(this: *mut NativeSliderItem, flags: u32) -> *mut c_void {
    if !this.is_null() && (flags & 1) != 0 {
        unsafe { drop(Box::from_raw(this)) };
    }
    this.cast()
}

unsafe extern "system" fn slider_dtor_adj8(sub: *mut c_void, flags: u32) -> *mut c_void {
    if sub.is_null() {
        return std::ptr::null_mut();
    }
    let this = unsafe { sub.cast::<u8>().sub(0x08).cast::<NativeSliderItem>() };
    unsafe { slider_dtor(this, flags) }
}

unsafe extern "system" fn slider_dtor_adj16(sub: *mut c_void, flags: u32) -> *mut c_void {
    if sub.is_null() {
        return std::ptr::null_mut();
    }
    let this = unsafe { sub.cast::<u8>().sub(0x10).cast::<NativeSliderItem>() };
    unsafe { slider_dtor(this, flags) }
}

unsafe extern "system" fn slider_dtor_adj96(sub: *mut c_void, flags: u32) -> *mut c_void {
    if sub.is_null() {
        return std::ptr::null_mut();
    }
    let this = unsafe { sub.cast::<u8>().sub(0x60).cast::<NativeSliderItem>() };
    unsafe { slider_dtor(this, flags) }
}

unsafe extern "system" fn slider_init(this: *mut NativeSliderItem) {
    if this.is_null() {
        return;
    }
    unsafe {
        let min = (*this).min;
        let max = (*this).max;
        let val = row_current((*this).param as usize).clamp(min, max);
        (*this).value = val;
        (*this).value_minus_min = val - min;
        (*this).max_minus_min = (max - min).max(1);
        (*this).is_enabled = u8::from((*this).env_locked == 0);
        (*this).is_modified = u8::from(row_modified((*this).param as usize));
    }
}

unsafe fn sync_text_hashes(
    base: usize,
    last_gen: *mut u32,
    label_hash: *mut u32,
    desc_hash: *mut u32,
    binding_path: *mut c_void,
) -> bool {
    let cur_gen = UI_GEN.load(Ordering::Acquire);
    unsafe {
        if *last_gen == cur_gen {
            return false;
        }
        *last_gen = cur_gen;
        let new_label = (*label_hash) ^ HASH_GEN_BIT;
        let new_desc = (*desc_hash) ^ HASH_GEN_BIT;
        if !binding_path.is_null() {
            type PushU32 = unsafe extern "system" fn(*mut u32, u32, *mut c_void, u32);
            let push_u32: PushU32 = std::mem::transmute(base + RVA_PUSH_I32);
            push_u32(label_hash, new_label, binding_path, HASH_LABEL);
            push_u32(desc_hash, new_desc, binding_path, HASH_DESC);
        }
        // Fallback if the UI binding manager is not active yet.
        if *label_hash != new_label {
            *label_hash = new_label;
        }
        if *desc_hash != new_desc {
            *desc_hash = new_desc;
        }
    }
    true
}

/// Pushes an `i32` binding property; when `force` is true, nudges `*field` first if it already
/// equals `desired` so `0x140388560` still notifies `g_binding_mgr` (needed because the widget's
/// reflection setter writes `(*this).value` before `OnApply` without notifying the UI binding).
unsafe fn push_i32_notifying(
    push_i32: unsafe extern "system" fn(*mut i32, i32, *mut c_void, u32),
    field: *mut i32,
    desired: i32,
    binding_path: *mut c_void,
    hash: u32,
    force: bool,
) {
    unsafe {
        if force && *field == desired {
            *field = desired.wrapping_sub(1);
        }
        push_i32(field, desired, binding_path, hash);
        if *field != desired {
            *field = desired;
        }
    }
}

unsafe extern "system" fn slider_vis(this: *mut NativeSliderItem) -> u8 {
    if this.is_null() {
        return 0;
    }
    unsafe {
        let locked = u8::from(!row_enabled((*this).param as usize));
        (*this).env_locked = locked;
        (*this).vis_state = locked;
    }
    1
}

unsafe extern "system" fn slider_sync(this: *mut NativeSliderItem, binding_path: *mut c_void) {
    if this.is_null() {
        return;
    }
    let base = IMAGE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }

    type PushBool = unsafe extern "system" fn(*mut u8, u8, *mut c_void, u32);
    type PushI32 = unsafe extern "system" fn(*mut i32, i32, *mut c_void, u32);
    let push_bool: PushBool = unsafe { std::mem::transmute(base + RVA_PUSH_BOOL) };
    let push_i32: PushI32 = unsafe { std::mem::transmute(base + RVA_PUSH_I32) };

    unsafe {
        let gen_changed = sync_text_hashes(
            base,
            std::ptr::addr_of_mut!((*this).last_gen),
            std::ptr::addr_of_mut!((*this).label_hash),
            std::ptr::addr_of_mut!((*this).desc_hash),
            binding_path,
        );

        let min = (*this).min;
        let max = row_max((*this).param as usize).max(min);
        let val = row_current((*this).param as usize).clamp(min, max);
        let enabled = u8::from((*this).vis_state != 1);
        let modified = u8::from(row_modified((*this).param as usize));

        push_bool(
            std::ptr::addr_of_mut!((*this).is_modified),
            modified,
            binding_path,
            HASH_IS_MODIFIED,
        );
        push_bool(
            std::ptr::addr_of_mut!((*this).is_enabled),
            enabled,
            binding_path,
            HASH_IS_ENABLED,
        );
        push_i32(
            std::ptr::addr_of_mut!((*this).max),
            max,
            binding_path,
            HASH_SLIDER_MAX,
        );
        push_i32_notifying(
            push_i32,
            std::ptr::addr_of_mut!((*this).value),
            val,
            binding_path,
            HASH_SLIDER_VALUE,
            gen_changed,
        );
        push_i32_notifying(
            push_i32,
            std::ptr::addr_of_mut!((*this).value_minus_min),
            val - min,
            binding_path,
            HASH_SLIDER_VAL_MINUS_MIN,
            gen_changed,
        );
        push_i32(
            std::ptr::addr_of_mut!((*this).max_minus_min),
            (max - min).max(1),
            binding_path,
            HASH_SLIDER_MAX_MINUS_MIN,
        );
    }
}

unsafe extern "system" fn slider_on_apply(iface_ptr: *mut c_void) {
    if iface_ptr.is_null() {
        return;
    }
    unsafe {
        let this = iface_ptr.cast::<u8>().sub(0x60).cast::<NativeSliderItem>();
        if (*this).env_locked != 0 || (*this).kind != KIND_ROW {
            return;
        }
        let min = (*this).min;
        let max = (*this).max;
        let val = (*this).value.clamp(min, max);
        // Do not overwrite `value_minus_min` here (matches stock `0x1423a4ad0`): `slider_sync`
        // pushes both `HASH_SLIDER_VALUE` and `HASH_SLIDER_VAL_MINUS_MIN` through `g_binding_mgr`.
        let row = (*this).param as usize;
        row_set(row, held(row, val, max));
    }
}

// ============================================================================
// Custom Toggle / Keybind / Action Virtual Methods
// ============================================================================

unsafe extern "system" fn toggle_dtor(this: *mut NativeToggleItem, flags: u32) -> *mut c_void {
    if !this.is_null() && (flags & 1) != 0 {
        unsafe { drop(Box::from_raw(this)) };
    }
    this.cast()
}

unsafe extern "system" fn toggle_dtor_adj8(sub: *mut c_void, flags: u32) -> *mut c_void {
    if sub.is_null() {
        return std::ptr::null_mut();
    }
    let this = unsafe { sub.cast::<u8>().sub(0x08).cast::<NativeToggleItem>() };
    unsafe { toggle_dtor(this, flags) }
}

unsafe extern "system" fn toggle_dtor_adj16(sub: *mut c_void, flags: u32) -> *mut c_void {
    if sub.is_null() {
        return std::ptr::null_mut();
    }
    let this = unsafe { sub.cast::<u8>().sub(0x10).cast::<NativeToggleItem>() };
    unsafe { toggle_dtor(this, flags) }
}

unsafe extern "system" fn toggle_dtor_adj72(sub: *mut c_void, flags: u32) -> *mut c_void {
    if sub.is_null() {
        return std::ptr::null_mut();
    }
    let this = unsafe { sub.cast::<u8>().sub(0x48).cast::<NativeToggleItem>() };
    unsafe { toggle_dtor(this, flags) }
}

unsafe extern "system" fn toggle_vis(this: *mut NativeToggleItem) -> u8 {
    if this.is_null() {
        return 0;
    }
    unsafe {
        let locked = u8::from(!row_enabled((*this).param as usize));
        (*this).env_locked = locked;
        (*this).vis_state = locked;
    }
    1
}

unsafe fn set_toggle_bool_notifying(this: *mut NativeToggleItem, desired: u8) {
    unsafe {
        if (*this).bool_value == desired {
            return;
        }
        let base = IMAGE_BASE.load(Ordering::Acquire);
        if base == 0 {
            (*this).bool_value = desired;
            return;
        }
        type SetBoolField = unsafe extern "system" fn(*mut u8, u8, u32);
        let set_bool: SetBoolField = std::mem::transmute(base + RVA_SET_BOOL_FIELD);
        // Guard against re-entrant `OnChange` dispatch when syncing programmatically.
        let prev = SUPPRESS_TOGGLE_CALLBACK.swap(true, Ordering::AcqRel);
        set_bool(std::ptr::addr_of_mut!((*this).bool_value), desired, 0);
        SUPPRESS_TOGGLE_CALLBACK.store(prev, Ordering::Release);
    }
}

unsafe extern "system" fn toggle_sync(this: *mut NativeToggleItem, binding_path: *mut c_void) {
    if this.is_null() {
        return;
    }
    let base = IMAGE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }

    type ToggleSyncBase = unsafe extern "system" fn(*mut NativeToggleItem, *mut c_void);
    type PushBool = unsafe extern "system" fn(*mut u8, u8, *mut c_void, u32);
    let sync_base: ToggleSyncBase = unsafe { std::mem::transmute(base + RVA_TOGGLE_SYNC_BASE) };
    let push_bool: PushBool = unsafe { std::mem::transmute(base + RVA_PUSH_BOOL) };

    unsafe {
        sync_text_hashes(
            base,
            std::ptr::addr_of_mut!((*this).last_gen),
            std::ptr::addr_of_mut!((*this).label_hash),
            std::ptr::addr_of_mut!((*this).desc_hash),
            binding_path,
        );

        let desired_bool = u8::from(row_current((*this).param as usize) != 0);
        set_toggle_bool_notifying(this, desired_bool);

        sync_base(this, binding_path);
        push_bool(
            std::ptr::addr_of_mut!((*this).is_modified),
            u8::from(row_modified((*this).param as usize)),
            binding_path,
            HASH_IS_MODIFIED,
        );
    }
}

unsafe extern "system" fn toggle_on_change(
    iface_ptr: *mut c_void,
    _rdx: usize,
    _r8: usize,
    field_ptr: *mut c_void,
) {
    if iface_ptr.is_null() || SUPPRESS_TOGGLE_CALLBACK.load(Ordering::Acquire) {
        return;
    }
    let expected_field = unsafe { iface_ptr.cast::<u8>().add(0x0C).cast::<c_void>() };
    if field_ptr != expected_field {
        return;
    }
    unsafe {
        let this = iface_ptr.cast::<u8>().sub(0x48).cast::<NativeToggleItem>();
        if (*this).env_locked != 0 {
            return;
        }
        let new_val = (*this).bool_value != 0;
        let kind = (*this).kind;
        let param = (*this).param as usize;
        if kind == KIND_ROW {
            row_set(param, i32::from(new_val));
        }
    }
}

// ============================================================================
// Item & Section Builders (Called Inside `row filling`)
// ============================================================================

fn alloc_slider(
    vt: &'static Vtables,
    sort_order: u32,
    row_ix: usize,
    choice_count: usize,
    label_hash: u32,
    desc_hash: u32,
    env_locked: bool,
) -> *mut c_void {
    let max_val = choice_count.saturating_sub(1).min(i32::MAX as usize) as i32;
    let val = row_current(row_ix).clamp(0, max_val);
    let item = Box::new(NativeSliderItem {
        vtable0: &vt.slider_vt0,
        vtable1: &vt.slider_vt1,
        vtable2: &vt.slider_vt2,
        sort_order,
        label_hash,
        desc_hash,
        disabled_reason_hash: 0,
        pad_28: 0,
        extra_hash: 0,
        sub_desc_hash: 0,
        widget_type: WIDGET_SLIDER_INT,
        vis_state: u8::from(env_locked),
        is_enabled: u8::from(!env_locked),
        is_modified: 0,
        _pad3b: [0; 5],
        _reserved40: [0; 0x20],
        iface_vtable: &vt.slider_iface,
        value: val,
        min: 0,
        max: max_val,
        step: 1,
        value_minus_min: val,
        max_minus_min: max_val.max(1),
        kind: KIND_ROW,
        param: row_ix as u32,
        last_gen: UI_GEN.load(Ordering::Acquire),
        env_locked: u8::from(env_locked),
        _pad_end: [0; 3],
    });
    Box::into_raw(item).cast()
}

fn alloc_toggle(
    vt: &'static Vtables,
    sort_order: u32,
    label_hash: u32,
    desc_hash: u32,
    initial_bool: bool,
    kind: u32,
    param: u32,
    env_locked: bool,
) -> *mut c_void {
    let item = Box::new(NativeToggleItem {
        vtable0: &vt.toggle_vt0,
        vtable1: &vt.toggle_vt1,
        vtable2: &vt.toggle_vt2,
        sort_order,
        label_hash,
        desc_hash,
        disabled_reason_hash: 0,
        pad_28: 0,
        extra_hash: 0,
        sub_desc_hash: 0,
        widget_type: WIDGET_TOGGLE_BOOL,
        vis_state: u8::from(env_locked),
        is_enabled: u8::from(!env_locked),
        is_modified: 0,
        _pad3b: [0; 5],
        flags_40: [0; 8],
        iface_vtable: &vt.toggle_iface,
        toggle_tag: TOGGLE_BINDING_TAG,
        bool_value: u8::from(initial_bool),
        _pad55: [0; 3],
        kind,
        param,
        last_gen: UI_GEN.load(Ordering::Acquire),
        env_locked: u8::from(env_locked),
        _pad_end: [0; 3],
    });
    Box::into_raw(item).cast()
}

unsafe fn push_item_to_section(base: usize, section: *mut Section, item: *mut c_void) {
    if section.is_null() || item.is_null() {
        return;
    }
    type VecGrow = unsafe extern "system" fn(*mut Section, u32);
    type InitFn = unsafe extern "system" fn(*mut c_void);
    type VisFn = unsafe extern "system" fn(*mut c_void) -> u8;

    // Use raw pointer reads/writes across `grow(section, new_cap)` so LLVM never assumes
    // `noalias` over `section` while C++ reallocates `section->items` and updates `section->cap`.
    unsafe {
        let count = (*section).count;
        let cap = (*section).cap;
        if count == cap {
            let new_cap = if cap == 0 { 8 } else { cap.saturating_mul(2) };
            let grow: VecGrow = std::mem::transmute(base + RVA_VEC_GROW);
            grow(section, new_cap);
        }
        let items = (*section).items;
        let cur_count = (*section).count;
        let cur_cap = (*section).cap;
        if items.is_null() || cur_count >= cur_cap {
            // Grow failed; destroy the Rust-allocated item immediately so it does not leak.
            let vt0 = *(item as *const *const usize);
            let dtor: unsafe extern "system" fn(*mut c_void, u32) -> *mut c_void =
                std::mem::transmute(*vt0);
            dtor(item, 1);
            return;
        }

        // Call virtual Init (+0x38) and UpdateVisibility (+0x40) matching the engine's own loop.
        let vt0 = *(item as *const *const usize);
        let init_fn: InitFn = std::mem::transmute(*vt0.add(7));
        let vis_fn: VisFn = std::mem::transmute(*vt0.add(8));
        init_fn(item);
        let _ = vis_fn(item);
        items.add(cur_count as usize).write(item);
        (*section).count = cur_count + 1;
    }
}

// ============================================================================
// Detour Handlers (`the text lookup`, `tab filling`, `row filling`, `screen update`)
// ============================================================================



// ---------------------------------------------------------------- the Settings screen's hooks

/// `the tab-filling function`: the title's own tabs unless the launch asked for ours.
pub(crate) unsafe extern "system" fn hook_fill_tabs(this: *mut c_void) {
    type Orig = unsafe extern "system" fn(*mut c_void);
    let orig: Orig = unsafe { std::mem::transmute(ORIG_FILL_TABS.load(Ordering::Acquire)) };
    let base = IMAGE_BASE.load(Ordering::Acquire);
    let pending = take_pending();
    let same_menu = !this.is_null()
        && ACTIVE_SCREEN.load(Ordering::Acquire) != SCREEN_NONE
        && ACTIVE_MENU.load(Ordering::Acquire) == this as usize;
    let kind = if base == 0 || this.is_null() {
        SCREEN_NONE
    } else if pending != SCREEN_NONE {
        pending
    } else if same_menu {
        ACTIVE_SCREEN.load(Ordering::Acquire)
    } else {
        SCREEN_NONE
    };
    if kind == SCREEN_NONE {
        ACTIVE_SCREEN.store(SCREEN_NONE, Ordering::Release);
        ACTIVE_MENU.store(0, Ordering::Release);
        unsafe { orig(this) };
        return;
    }
    let screen = build(kind);
    if screen.tabs.is_empty() {
        ACTIVE_SCREEN.store(SCREEN_NONE, Ordering::Release);
        unsafe { orig(this) };
        return;
    }
    let cats: Vec<u32> = screen.tabs.iter().map(|t| t.cat_id).collect();
    *screen_lock() = Some(screen);
    ACTIVE_SCREEN.store(kind, Ordering::Release);
    ACTIVE_MENU.store(this as usize, Ordering::Release);

    // The stock category container reset + binding (`0x023A_5599..0x023A_55D0`), then our tabs.
    type ClearCategories = unsafe extern "system" fn(*mut c_void);
    type GetBindingCtx = unsafe extern "system" fn() -> *mut c_void;
    type BindCategories = unsafe extern "system" fn(*mut c_void, i32, *mut c_void, *mut c_void, *const u32);
    type AddCategory = unsafe extern "system" fn(*mut c_void, *const u32, u32, u32, u32);
    let clear_categories: ClearCategories = unsafe { std::mem::transmute(base + RVA_CLEAR_CATEGORIES) };
    let get_binding_ctx: GetBindingCtx = unsafe { std::mem::transmute(base + RVA_GET_BINDING_CTX) };
    let bind_categories: BindCategories = unsafe { std::mem::transmute(base + RVA_BIND_CATEGORIES) };
    let add_category: AddCategory = unsafe { std::mem::transmute(base + RVA_ADD_CATEGORY) };
    let binding_key = BINDING_CATEGORIES_KEY;
    unsafe {
        clear_categories((this as usize + 0xED8) as *mut c_void);
        let ctx = get_binding_ctx();
        bind_categories((this as usize + 0x1B6C) as *mut c_void, -1, ctx, (this as usize + 0xE00) as *mut c_void, &binding_key);
        for cat in &cats {
            add_category(this, cat, DISPLAY_TAB_ICON, *cat, TAB_KIND);
        }
    }
    tracing::info!(screen = kind, tabs = cats.len(), "native_screen: our Settings screen opened");
}

/// `the row-filling function`: our tab's rows as the title's own items.
pub(crate) unsafe extern "system" fn hook_fill_rows(page_model: *mut c_void, cat_id_ptr: *const u32) {
    type Orig = unsafe extern "system" fn(*mut c_void, *const u32);
    let orig: Orig = unsafe { std::mem::transmute(ORIG_FILL_ROWS.load(Ordering::Acquire)) };
    if page_model.is_null() || cat_id_ptr.is_null() {
        unsafe { orig(page_model, cat_id_ptr) };
        return;
    }
    let cat_id = unsafe { *cat_id_ptr };
    let base = IMAGE_BASE.load(Ordering::Acquire);
    let (Some(vt), true) = (VTABLES.get(), base != 0 && is_our_category(cat_id)) else {
        unsafe { orig(page_model, cat_id_ptr) };
        return;
    };
    // 1. The previous tab's sections and items go through the title's own `cat == 0` path.
    let zero_cat: u32 = 0;
    unsafe { orig(page_model, &zero_cat) };
    unsafe { ((page_model as usize + 0x22C) as *mut u32).write(cat_id) };

    type FindOrCreateSection = unsafe extern "system" fn(*mut c_void, *const SectionInfo) -> *mut Section;
    type SortAndCountSections = unsafe extern "system" fn(*mut c_void, *mut u32) -> u32;
    type SetRowCount = unsafe extern "system" fn(*mut c_void, u32);
    type SetVisibleItemCount = unsafe extern "system" fn(*mut c_void, u32, u32);
    let find_or_create: FindOrCreateSection = unsafe { std::mem::transmute(base + RVA_FIND_OR_CREATE_SECTION) };
    let sort_and_count: SortAndCountSections = unsafe { std::mem::transmute(base + RVA_SORT_AND_COUNT_SECTIONS) };
    let set_row_count: SetRowCount = unsafe { std::mem::transmute(base + RVA_SET_ROW_COUNT) };
    let set_visible_count: SetVisibleItemCount = unsafe { std::mem::transmute(base + RVA_SET_VISIBLE_ITEM_COUNT) };

    // 2. The tab's sections, in order, each with its rows (built from a copy: no lock held while
    //    the title runs our items' methods).
    let host;
    let plan: Vec<(u32, Vec<(usize, bool, usize, bool, u32, u32)>)> = {
        let guard = screen_lock();
        let Some(s) = guard.as_ref() else { return };
        let Some(tab) = s.tabs.iter().find(|t| t.cat_id == cat_id) else { return };
        host = host_screen(s.kind).is_some();
        tab.sections
            .iter()
            .map(|sec| {
                let rows = sec
                    .rows
                    .iter()
                    .map(|&ix| {
                        let r = &s.rows[ix];
                        (ix, r.switch, r.values.len(), r.enabled, r.label_slot, r.desc_slot)
                    })
                    .collect();
                (sec.title_slot, rows)
            })
            .collect()
    };
    // The title shows the highest sort order first. A host's rows are numbered for that; the mods' tabs keep the
    // order they always had.
    let place = |n: usize, of: usize| if host { of - 1 - n } else { n } as u32;
    let sections = plan.len();
    for (order, (title_slot, rows)) in plan.into_iter().enumerate() {
        let sec = unsafe {
            find_or_create(page_model, &SectionInfo { header_gxt_hash: HASH_PREFIX | title_slot, sort_order: place(order, sections) })
        };
        let of = rows.len();
        for (n, (ix, switch, count, enabled, label_slot, desc_slot)) in rows.into_iter().enumerate() {
            let label = HASH_PREFIX | label_slot;
            let desc = HASH_PREFIX | desc_slot;
            let item = if switch {
                alloc_toggle(vt, place(n, of), label, desc, row_current(ix) != 0, KIND_ROW, ix as u32, !enabled)
            } else {
                alloc_slider(vt, place(n, of), ix, count, label, desc, !enabled)
            };
            unsafe { push_item_to_section(base, sec, item) };
        }
    }

    // 3. Sections, rows and visible items as the title finishes its own tabs.
    let mut visible_items = 0u32;
    let total_rows = unsafe { sort_and_count(page_model, &mut visible_items) };
    let row_count = if total_rows >= 2 { total_rows - 1 } else { total_rows };
    unsafe {
        set_row_count(page_model, row_count);
        set_visible_count((page_model as usize + 0x228) as *mut c_void, visible_items, 0);
    }
    tracing::info!(cat_id = format_args!("{cat_id:#x}"), total_rows, visible_items, "native_screen: tab filled");
}

// ---------------------------------------------------------------- a bar pulled with the mouse

/// The bar of a row that the host's mouse holds: the row's number in the list (headings counted), how far along the bar (0 to 1), and since when.
#[derive(Clone, Copy, Debug)]
pub struct Pull {
    pub row: i32,
    pub to: f32,
    pub since: std::time::Instant,
}

static PULL: OnceLock<fn() -> Option<Pull>> = OnceLock::new();

/// The host's mouse, asked at each update of the Settings screen (once; later calls keep the first).
pub fn set_pull(pull: fn() -> Option<Pull>) {
    let _ = PULL.set(pull);
}

/// The screen's page model; in it how many sections (of 0x20 bytes: a count at +4, the items at +8, shown at +0x18) and where; the screen's row in
/// focus, headings not counted. As the title's own walk to that row has them (0x0239_AD40).
const OFF_PAGE: usize = 0x1008;
const OFF_SECTION_COUNT: usize = 0x21C;
const OFF_SECTIONS: usize = 0x220;
const OFF_FOCUSED_ROW: usize = 0x1B70;
/// What fills an item of the title's sliders (its vtable's slot 7): of whole numbers, of names, of positive numbers, of fractions. All have the value
/// at +0x68, then the least, the greatest and the step.
const INIT_WHOLE: [usize; 3] = [0x023A_4B80, 0x023A_3550, 0x023A_4410];
const INIT_FRACTION: usize = 0x023A_3CF0;

/// Where a value of whole steps is that far along; `None`: it has no ends.
fn whole_at(to: f32, [min, max, step]: [i32; 3]) -> Option<i32> {
    let (min, max, step) = (i64::from(min), i64::from(max), i64::from(step.max(1)));
    let span = max - min;
    if !(1..=1_000_000).contains(&span) {
        return None;
    }
    let steps = (f64::from(to.clamp(0.0, 1.0)) * span as f64 / step as f64).round() as i64;
    i32::try_from((min + steps * step).min(max)).ok()
}

fn fraction_at(to: f32, [min, max, step]: [f32; 3]) -> Option<f32> {
    let span = max - min;
    if !(span > 0.0 && span < 1.0e6) {
        return None;
    }
    let far = to.clamp(0.0, 1.0) * span;
    Some((min + if step > 0.0 { (far / step).round() * step } else { far }).min(max))
}

/// The item in focus, and its row's number with the headings counted.
fn focused_item(screen: usize) -> Option<(usize, i32)> {
    // SAFETY: `rd` reads only what is mapped.
    unsafe {
        let page = screen + OFF_PAGE;
        let (count, sections) = (rd::<u32>(page + OFF_SECTION_COUNT)?, rd::<usize>(page + OFF_SECTIONS)?);
        let focused = rd::<i32>(screen + OFF_FOCUSED_ROW)?;
        let (mut row, mut item_row) = (0, 0);
        for section in (0..count.min(64) as usize).map(|i| sections + i * 0x20) {
            if rd::<u8>(section + 0x18)? != 1 {
                continue;
            }
            row += 1;
            let (items, first) = (rd::<u32>(section + 4)?, rd::<usize>(section + 8)?);
            for item in (0..items.min(256) as usize).map(|i| rd::<usize>(first + i * 8)) {
                let item = item?;
                // (2: it is not shown.)
                if rd::<u8>(item + 0x38)? == 2 {
                    continue;
                }
                if item_row == focused {
                    return Some((item, row));
                }
                (row, item_row) = (row + 1, item_row + 1);
            }
        }
    }
    None
}

/// Sets the slider in focus to where the mouse holds its bar, as the title does for the pad's left and right: the value into the item, then the item's
/// own function that takes it over (which keeps it in the settings and tells who has to know).
unsafe fn pull_bar(base: usize, screen: usize) {
    let Some(pull) = PULL.get().and_then(|pull| pull()) else { return };
    let Some((item, row)) = focused_item(screen) else { return };
    // The click has selected the row, but the screen knows of it a frame or so later. Should a list count its headings otherwise, the numbers never
    // agree: then the row in focus is taken once it has had the time.
    if row != pull.row && pull.since.elapsed() < std::time::Duration::from_millis(120) {
        return;
    }
    // SAFETY: `rd` reads only what is mapped; what is written are the fields of an item of the title's slider classes (by the function that fills it)
    // that it shows and that is on, and the screen's own marks for "fetch the values again", on the title's UI thread. The function called is that
    // item's own, by its vtable.
    unsafe {
        let in_image = |at: usize| (base..base + 0x0800_0000).contains(&at);
        let init = rd::<usize>(item).filter(|&vt| in_image(vt)).and_then(|vt| rd::<usize>(vt + 7 * 8)).map(|f| f.wrapping_sub(base));
        let take = rd::<usize>(item + 0x60).filter(|&vt| in_image(vt)).and_then(|vt| rd::<usize>(vt + 8)).filter(|&f| in_image(f));
        let (Some(init), Some(take), Some(words)) = (init, take, rd::<[u32; 4]>(item + 0x68)) else { return };
        let [now, ends @ ..] = words;
        let new = if INIT_WHOLE.contains(&init) {
            whole_at(pull.to, ends.map(|w| w as i32)).map(|v| v as u32)
        } else if init == INIT_FRACTION {
            fraction_at(pull.to, ends.map(f32::from_bits)).map(f32::to_bits)
        } else {
            None
        };
        let Some(new) = new.filter(|&new| new != now && rd::<u8>(item + 0x39) == Some(1)) else { return };
        let value = (item + 0x68) as *mut u32;
        value.write(new);
        let take: unsafe extern "system" fn(usize, *const u32, u32, usize) = std::mem::transmute(take);
        take(item + 0x60, &HASH_SLIDER_VALUE, 0, 0);
        // (The old one again: the screen then finds the setting changed, and says so to all that shows it.)
        value.write(now);
        *((screen + OFF_PAGE + 0x230) as *mut u8) = 1;
        *((screen + 0x1B8C) as *mut u8) = 1;
    }
}

/// `the screen update`: after a change, the screen fetches its texts and values again.
pub(crate) unsafe extern "system" fn hook_screen_update(this: *mut c_void) {
    let base = IMAGE_BASE.load(Ordering::Acquire);
    if !this.is_null() && base != 0 {
        // SAFETY: the title's own Settings screen, at its update.
        unsafe { pull_bar(base, this as usize) };
    }
    let mut refresh_desc = false;
    if !this.is_null() && DIRTY.swap(false, Ordering::AcqRel) {
        let page_model = this as usize + 0x1008;
        let current_cat = unsafe { *((page_model + 0x22C) as *const u32) };
        if is_our_category(current_cat) {
            refresh_desc = true;
            // `item refresh (0x239b290)` re-runs `vis` and `sync` on every visible item.
            unsafe {
                *((page_model + 0x230) as *mut u8) = 1;
                *((this as usize + 0x1B8C) as *mut u8) = 1;
            }
        }
    }
    type Orig = unsafe extern "system" fn(*mut c_void);
    let orig: Orig = unsafe { std::mem::transmute(ORIG_SCREEN_UPDATE.load(Ordering::Acquire)) };
    unsafe { orig(this) };
    // `page_model->vtable[4]` clears `page_model + 0x230` before `item_refresh` checks it, so
    // `0x239ac30` skips `refresh_description (0x239b480)` when the row count didn't change.
    if refresh_desc {
        let base = IMAGE_BASE.load(Ordering::Acquire);
        if base != 0 {
            type RefreshDesc = unsafe extern "system" fn(*mut c_void);
            let refresh: RefreshDesc = unsafe { std::mem::transmute(base + RVA_REFRESH_DESCRIPTION) };
            unsafe { refresh(this) };
        }
    }
    // The title lights the two by its own rows; a host's go by what waits and what is not at its default.
    if let Some(host) = host_of(this) {
        let base = IMAGE_BASE.load(Ordering::Acquire);
        // *Restore All* stays lit while it carries a prompt that always works.
        let all = (host.modified)() || !RESTORE_ALL_TEXT.load(Ordering::Acquire).is_null();
        for (at, on) in [(OFF_CAN_RESTORE_DEFAULT, (host.waiting)()), (OFF_CAN_RESTORE_ALL, all)] {
            let (flag, on) = ((this as usize + at) as *mut u8, u8::from(on));
            // SAFETY: the screen's own bound bools, set by the title's own setter on its UI thread.
            if base != 0 && unsafe { *flag } != on {
                type SetBool = unsafe extern "system" fn(*mut u8, u8, u32);
                let set: SetBool = unsafe { std::mem::transmute(base + RVA_SET_SCREEN_BOOL) };
                unsafe { set(flag, on, 0) };
            }
        }
    }
}

/// The screen of a host, if `this` is it.
fn host_of(this: *mut c_void) -> Option<switches::HostScreen> {
    if this.is_null() || ACTIVE_MENU.load(Ordering::Acquire) != this as usize {
        return None;
    }
    host_screen(ACTIVE_SCREEN.load(Ordering::Acquire))
}

/// *Restore All*, held and confirmed. The title's own would reset rows it does not know and write its settings.
pub(crate) unsafe extern "system" fn hook_restore_all(this: *mut c_void) {
    if let Some(host) = host_of(this) {
        tracing::info!("native_screen: Restore All confirmed");
        (host.restore_all)();
        refresh();
        return;
    }
    type Orig = unsafe extern "system" fn(*mut c_void);
    let orig: Orig = unsafe { std::mem::transmute(ORIG_RESTORE_ALL.load(Ordering::Acquire)) };
    unsafe { orig(this) };
}

/// *Restore Default*: a host's *Apply*.
pub(crate) unsafe extern "system" fn hook_restore_default(this: *mut c_void) {
    if let Some(host) = host_of(this) {
        tracing::info!(waiting = (host.waiting)(), "native_screen: Apply pressed");
        (host.apply)();
        return;
    }
    type Orig = unsafe extern "system" fn(*mut c_void);
    let orig: Orig = unsafe { std::mem::transmute(ORIG_RESTORE_DEFAULT.load(Ordering::Acquire)) };
    unsafe { orig(this) };
}

/// `the settings app exit slot`: the Settings app closes; the next one is the title's own.
pub(crate) unsafe extern "system" fn hook_settings_app_exit(app: *mut c_void, a1: usize, a2: usize, a3: usize) -> usize {
    ACTIVE_SCREEN.store(SCREEN_NONE, Ordering::Release);
    ACTIVE_MENU.store(0, Ordering::Release);
    type Orig = unsafe extern "system" fn(*mut c_void, usize, usize, usize) -> usize;
    let orig: Orig = unsafe { std::mem::transmute(ORIG_SETTINGS_APP_EXIT.load(Ordering::Acquire)) };
    unsafe { orig(app, a1, a2, a3) }
}

/// Prepares the items' vtables; the hooks are placed by `pause_entries::install`.
pub(crate) fn init(base: usize) {
    IMAGE_BASE.store(base, Ordering::Release);
    let _ = VTABLES.set(build_vtables(base));
    let _ = CLOCK.set(std::time::Instant::now());
}

fn readable(p: usize, len: usize) -> bool {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery};
    if p < 0x10000 || p.checked_add(len).is_none() {
        return false;
    }
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a query of the address space only.
    let n = unsafe { VirtualQuery(p as *const c_void, &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
    n != 0 && mbi.State == MEM_COMMIT && mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD) == 0
        && p + len <= mbi.BaseAddress as usize + mbi.RegionSize
}

unsafe fn rd<T: Copy>(p: usize) -> Option<T> {
    readable(p, std::mem::size_of::<T>()).then(|| unsafe { (p as *const T).read_unaligned() })
}

#[cfg(test)]
mod tests {
    use super::{fraction_at, hold_step, whole_at};

    #[test]
    fn a_bar_pulled_lands_on_a_step_between_its_ends() {
        assert_eq!([0.0, 0.04, 0.06, 0.5, 1.0, 1.7].map(|to| whole_at(to, [0, 10, 1])), [0, 0, 1, 5, 10, 10].map(Some));
        assert_eq!([0.0, 0.5, 1.0].map(|to| whole_at(to, [-10, 10, 5])), [-10, 0, 10].map(Some));
        assert_eq!(whole_at(1.0, [0, 10, 4]), Some(10), "the last step is a short one");
        assert_eq!(whole_at(0.5, [0, 10, 0]), Some(5), "no step said");
        assert_eq!([whole_at(0.5, [i32::MIN, i32::MAX, 1]), whole_at(0.5, [3, 3, 1])], [None, None], "no ends");
        assert_eq!([0.0, 0.52, 1.0].map(|to| fraction_at(to, [0.0, 1.0, 0.25])), [0.0, 0.5, 1.0].map(Some));
        assert_eq!([fraction_at(0.5, [0.0, 0.0, 0.1]), fraction_at(0.5, [f32::NAN, 1.0, 0.1])], [None, None]);
    }

    #[test]
    fn nothing_is_pulled_on_a_screen_that_is_not_there() {
        assert_eq!(super::focused_item(0x1000), None);
    }

    /// Presses until a held direction has crossed a row of `values` values.
    fn presses(values: i32) -> u32 {
        let (mut at, mut n) = (0, 0);
        while at < values - 1 {
            at += hold_step(n, values);
            n += 1;
        }
        n
    }

    #[test]
    fn a_held_direction_starts_slow_and_crosses_a_long_row_in_seconds() {
        assert!((0..4).all(|n| hold_step(n, 961) == 1));
        // Six a second.
        assert!(presses(961) < 45, "{}", presses(961));
        assert!(presses(273) < 45, "{}", presses(273));
        assert!((0..60).all(|n| hold_step(n, 51) <= 3 && hold_step(n + 1, 961) >= hold_step(n, 961)));
    }
}
