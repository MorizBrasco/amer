//! The "Mod Settings" screen's contents: every mod's live on/off switches, registered by the
//! mods themselves at start. A switch acts at once (the mod's own `set`) and the choices are kept
//! in `mods.ini`, read back at the next start. The file is `BBC_MODS_INI` if set, else
//! `mods.ini` in the folder above the launcher's executable.
//!
//! From fxceless's bbc-mods (GPL-3.0-or-later), changed; see `lib.rs`.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, OnceLock};

/// One switch of a mod.
#[derive(Clone, Copy)]
pub struct Switch {
    /// The mod's name: its tab on the screen.
    pub group: &'static str,
    /// Unique key, also its `mods.ini` key (e.g. `free_combat.on`).
    pub key: &'static str,
    pub label: &'static str,
    /// One line of help.
    pub help: &'static str,
    /// The switch's value now.
    pub get: fn() -> bool,
    /// Turns it on or off; the mod reacts at once.
    pub set: fn(bool),
}

/// C-ABI callback variant for external plugin DLLs (`mods/*.dll`).
#[derive(Clone, Copy)]
pub enum SwitchKind {
    Rust { get: fn() -> bool, set: fn(bool) },
    C { get: extern "C" fn() -> bool, set: extern "C" fn(bool) },
}

#[derive(Clone, Copy)]
pub struct SwitchEntry {
    pub group: &'static str,
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: SwitchKind,
    /// A row's changing part, shown after its label ("Reload: R"); a pressed row's ([`register_button`]).
    pub detail: Option<fn() -> String>,
}

impl SwitchEntry {
    pub fn get(self) -> bool {
        match self.kind {
            SwitchKind::Rust { get, .. } => get(),
            SwitchKind::C { get, .. } => get(),
        }
    }

    pub fn set(self, v: bool) {
        match self.kind {
            SwitchKind::Rust { set, .. } => set(v),
            SwitchKind::C { set, .. } => set(v),
        }
    }
}

static SWITCHES: Mutex<Vec<SwitchEntry>> = Mutex::new(Vec::new());

/// One multi-value row of a mod (a selector: Left / Right step through `values`). The mod keeps its own value (it is
/// not written to `mods.ini`); the screen reads `values` and `get` each time it is built, so the list may change.
#[derive(Clone, Copy)]
pub struct Choice {
    /// The mod's name: its tab on the screen (shared with its switches, if any).
    pub group: &'static str,
    /// Unique key.
    pub key: &'static str,
    pub label: &'static str,
    /// One line of help.
    pub help: &'static str,
    /// The values shown, in order.
    pub values: fn() -> Vec<String>,
    /// The index of the value now.
    pub get: fn() -> usize,
    /// Sets the value by index; the mod reacts at once.
    pub set: fn(usize),
}

pub type CValuesPush = extern "C" fn(ctx: *mut c_void, ptr: *const u8, len: usize);
pub type CValuesFn = extern "C" fn(ctx: *mut c_void, push: CValuesPush);

#[derive(Clone, Copy)]
pub enum ChoiceKind {
    Rust {
        values: fn() -> Vec<String>,
        get: fn() -> usize,
        set: fn(usize),
    },
    C {
        values: CValuesFn,
        get: extern "C" fn() -> usize,
        set: extern "C" fn(usize),
    },
}

#[derive(Clone, Copy)]
pub struct ChoiceEntry {
    pub group: &'static str,
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: ChoiceKind,
}

impl ChoiceEntry {
    pub fn values(self) -> Vec<String> {
        match self.kind {
            ChoiceKind::Rust { values, .. } => values(),
            ChoiceKind::C { values, .. } => {
                extern "C" fn push_str(ctx: *mut c_void, ptr: *const u8, len: usize) {
                    if ctx.is_null() || ptr.is_null() {
                        return;
                    }
                    // SAFETY: `ctx` is `&mut Vec<String>` created below; `ptr..ptr+len` is UTF-8 from the plugin.
                    let out = unsafe { &mut *(ctx as *mut Vec<String>) };
                    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
                    if let Ok(s) = std::str::from_utf8(bytes) {
                        out.push(s.to_owned());
                    }
                }
                let mut out: Vec<String> = Vec::new();
                values((&mut out as *mut Vec<String>).cast(), push_str);
                out
            }
        }
    }

    pub fn get(self) -> usize {
        match self.kind {
            ChoiceKind::Rust { get, .. } => get(),
            ChoiceKind::C { get, .. } => get(),
        }
    }

    pub fn set(self, idx: usize) {
        match self.kind {
            ChoiceKind::Rust { set, .. } => set(idx),
            ChoiceKind::C { set, .. } => set(idx),
        }
    }
}

static CHOICES: Mutex<Vec<ChoiceEntry>> = Mutex::new(Vec::new());
/// The groups (tabs) in the order their first switch or choice was registered.
static ORDER: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

fn note_group(group: &'static str) {
    let mut order = ORDER.lock().unwrap_or_else(|e| e.into_inner());
    if !order.contains(&group) {
        order.push(group);
    }
}

/// Registers a mod's multi-value row (call from the mod's install).
pub fn register_choice(choice: Choice) {
    register_choice_entry(ChoiceEntry {
        group: choice.group,
        key: choice.key,
        label: choice.label,
        help: choice.help,
        kind: ChoiceKind::Rust { values: choice.values, get: choice.get, set: choice.set },
    });
}

/// Registers a C-ABI multi-value row from an external plugin DLL.
pub fn register_c_choice(
    group: &'static str,
    key: &'static str,
    label: &'static str,
    help: &'static str,
    values: CValuesFn,
    get: extern "C" fn() -> usize,
    set: extern "C" fn(usize),
) {
    register_choice_entry(ChoiceEntry {
        group,
        key,
        label,
        help,
        kind: ChoiceKind::C { values, get, set },
    });
}

fn register_choice_entry(entry: ChoiceEntry) {
    note_group(entry.group);
    let mut list = CHOICES.lock().unwrap_or_else(|e| e.into_inner());
    if !list.iter().any(|c| c.key == entry.key) {
        list.push(entry);
    }
}

/// Every Mod Settings tab: (group, its switches, its choices), groups in registration order.
pub fn tabs() -> Vec<(&'static str, Vec<SwitchEntry>, Vec<ChoiceEntry>)> {
    all_tabs().into_iter().filter(|t| !t.0.starts_with('@')).collect()
}

/// The Keyboard & Mouse screen's tabs (their names without [`KBM_TAB`]).
pub fn kbm_tabs() -> Vec<(&'static str, Vec<SwitchEntry>, Vec<ChoiceEntry>)> {
    all_tabs().into_iter().filter_map(|(g, s, c)| g.strip_prefix(KBM_TAB).map(|n| (n, s, c))).collect()
}

/// The HDR Calibration screen's tabs (their names without [`HDR_TAB`]).
pub fn hdr_tabs() -> Vec<(&'static str, Vec<SwitchEntry>, Vec<ChoiceEntry>)> {
    all_tabs().into_iter().filter_map(|(g, s, c)| g.strip_prefix(HDR_TAB).map(|n| (n, s, c))).collect()
}

fn all_tabs() -> Vec<(&'static str, Vec<SwitchEntry>, Vec<ChoiceEntry>)> {
    let order = ORDER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let switches = switches().clone();
    let choices = CHOICES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    order
        .into_iter()
        .map(|g| {
            (
                g,
                switches.iter().filter(|s| s.group == g).copied().collect(),
                choices.iter().filter(|c| c.group == g).copied().collect(),
            )
        })
        .collect()
}

/// Sets a choice by key; false for an unknown key or index.
pub fn set_choice(key: &str, index: usize) -> bool {
    let found = CHOICES.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|c| c.key == key).copied();
    let Some(c) = found else {
        return false;
    };
    if index >= c.values().len() {
        return false;
    }
    if c.get() != index {
        c.set(index);
        tracing::info!("mod settings: {key} = {index}");
    }
    true
}

fn switches() -> std::sync::MutexGuard<'static, Vec<SwitchEntry>> {
    SWITCHES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Registers a mod's switch (call from the mod's install), applying its `mods.ini` value if any.
pub fn register(switch: Switch) {
    register_entry(SwitchEntry {
        group: switch.group,
        key: switch.key,
        label: switch.label,
        help: switch.help,
        kind: SwitchKind::Rust { get: switch.get, set: switch.set },
        detail: None,
    });
}

/// Registers a C-ABI switch from an external plugin DLL, applying its `mods.ini` value if any.
pub fn register_c_switch(
    group: &'static str,
    key: &'static str,
    label: &'static str,
    help: &'static str,
    get: extern "C" fn() -> bool,
    set: extern "C" fn(bool),
) {
    register_entry(SwitchEntry {
        group,
        key,
        label,
        help,
        kind: SwitchKind::C { get, set },
        detail: None,
    });
}

/// Registers a row that is pressed, not switched (a binding to change): its label with `detail()` after
/// it; pressing it calls `press()`. Not kept in `mods.ini`.
pub fn register_button(group: &'static str, key: &'static str, label: &'static str, help: &'static str, detail: fn() -> String, press: fn()) {
    fn off() -> bool {
        false
    }
    fn nothing(_: bool) {}
    BUTTONS.lock().unwrap_or_else(|e| e.into_inner()).push((key, press));
    note_group(group);
    let mut list = switches();
    if !list.iter().any(|s| s.key == key) {
        list.push(SwitchEntry { group, key, label, help, kind: SwitchKind::Rust { get: off, set: nothing }, detail: Some(detail) });
    }
}

/// The press of a pressed row by its key.
pub(crate) fn press_for(key: &str) -> Option<fn()> {
    BUTTONS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(k, _)| *k == key).map(|(_, p)| *p)
}

static BUTTONS: Mutex<Vec<(&'static str, fn())>> = Mutex::new(Vec::new());

/// A group named with this in front is a tab of the Keyboard & Mouse screen (the pause menu's own
/// entry, `pause_entries`), not of Mod Settings. The rest of the name is the tab's.
pub const KBM_TAB: &str = "@kbm:";
/// The group prefix of the HDR Calibration screen's tabs (`@hdr:Peak`): not on Mod Settings.
pub const HDR_TAB: &str = "@hdr:";

fn register_entry(entry: SwitchEntry) {
    note_group(entry.group);
    if !entry.group.starts_with('@')
        && let Some(on) = saved_value(entry.key)
    {
        entry.set(on);
    }
    let mut list = switches();
    if !list.iter().any(|s| s.key == entry.key) {
        list.push(entry);
    }
    start_saver();
}

/// One row of a screen the host fills itself ([`HostScreen`]): one of its own settings, not a mod's.
#[derive(Clone, Debug)]
pub struct HostRow {
    /// The host's own number for it, given back to [`HostScreen::set`].
    pub id: usize,
    /// The text shown, its value included ("V-Sync: On").
    pub label: String,
    pub help: String,
    /// The values in order.
    pub values: Vec<String>,
    pub current: usize,
    /// Of a two-value row shown as a switch: the value that means on. `None`: a slider.
    pub on: Option<usize>,
    /// The value *Restore Default* sets.
    pub default: usize,
    /// Greyed out when false.
    pub enabled: bool,
}

pub struct HostSection {
    pub title: String,
    pub rows: Vec<HostRow>,
}

pub struct HostTab {
    pub title: String,
    pub sections: Vec<HostSection>,
    /// Tabs of the Keyboard & Mouse screen shown as sections below these, saved as they are there.
    pub kbm: &'static [&'static str],
    /// Rows of the HDR Calibration screen shown as sections below these: a title and the rows' keys, in order.
    /// There are none while HDR is off in this run.
    pub hdr: &'static [(&'static str, &'static [&'static str])],
}

/// A Settings screen with a pause entry of its own whose rows come from the host each time it is built.
#[derive(Clone, Copy)]
pub struct HostScreen {
    pub tabs: fn() -> Vec<HostTab>,
    /// Row `id` set to its value's index. Called on the title's UI thread: must not wait.
    pub set: fn(id: usize, value: usize),
    /// *Apply* in the footer (where the title has *Restore Default*), and whether anything waits for it. On the
    /// title's UI thread too, as the two below.
    pub apply: fn(),
    pub waiting: fn() -> bool,
    /// *Restore All*, held and confirmed as in the title's own settings, and whether a row is not at its default.
    pub restore_all: fn(),
    pub modified: fn() -> bool,
}

/// PC Config. Registered before the pause entries are installed.
static PC_CONFIG: OnceLock<HostScreen> = OnceLock::new();

pub fn register_pc_config(screen: HostScreen) {
    let _ = PC_CONFIG.set(screen);
}

pub(crate) fn pc_config() -> Option<HostScreen> {
    PC_CONFIG.get().copied()
}

/// The switches, grouped by mod in registration order: (mod name, its switches).
pub fn groups() -> Vec<(&'static str, Vec<SwitchEntry>)> {
    let mut out: Vec<(&'static str, Vec<SwitchEntry>)> = Vec::new();
    for s in switches().iter().filter(|s| !s.group.starts_with('@')) {
        match out.iter_mut().find(|(g, _)| *g == s.group) {
            Some((_, v)) => v.push(*s),
            None => out.push((s.group, vec![*s])),
        }
    }
    out
}

/// Sets a switch by key; false for an unknown key. Cheap: the file is written later, off this thread.
pub fn set(key: &str, on: bool) -> bool {
    // A pressed row: its press (it never stays on).
    if let Some(press) = press_for(key) {
        if on {
            press();
        }
        return true;
    }
    let found = switches().iter().find(|s| s.key == key).copied();
    let Some(s) = found else {
        return false;
    };
    if s.get() != on {
        s.set(on);
        tracing::info!("mod settings: {key} = {}", if on { "on" } else { "off" });
        wake_saver();
    }
    true
}

fn ini_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("BBC_MODS_INI").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.parent()?.join("mods.ini"))
}

fn saved_value(key: &str) -> Option<bool> {
    let text = std::fs::read_to_string(ini_path()?).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            let v = v.trim();
            return Some(v == "1" || v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("true"));
        }
    }
    None
}

fn text() -> String {
    let mut out = String::from("; Mod Settings (pause menu > Mod Settings). 1 = on, 0 = off. Written by the game.\n");
    let mut written = std::collections::HashSet::new();
    for (group, list) in groups() {
        out.push_str(&format!("\n; {group}\n"));
        for s in list {
            out.push_str(&format!("{} = {}\n", s.key, u8::from(s.get())));
            written.insert(s.key);
        }
    }
    // larp frontier: the keys of mods not loaded this run (the launcher turns mods on in this file) are kept.
    if let Some(old) = ini_path().and_then(|p| std::fs::read_to_string(p).ok()) {
        let kept: Vec<&str> = old
            .lines()
            .filter(|l| !l.trim_start().starts_with(';') && !l.trim_start().starts_with('#'))
            .filter(|l| l.split_once('=').is_some_and(|(k, _)| !written.contains(k.trim())))
            .collect();
        if !kept.is_empty() {
            out.push_str("\n; Mods not loaded this run\n");
            for l in kept {
                out.push_str(l.trim());
                out.push('\n');
            }
        }
    }
    out
}

struct Saver {
    dirty: Mutex<bool>,
    wake: Condvar,
}

static SAVER: OnceLock<&'static Saver> = OnceLock::new();

fn start_saver() {
    SAVER.get_or_init(|| {
        let saver: &'static Saver = Box::leak(Box::new(Saver { dirty: Mutex::new(false), wake: Condvar::new() }));
        let _ = std::thread::Builder::new().name("bbc-mods-save".into()).spawn(move || {
            loop {
                let mut dirty = saver.dirty.lock().unwrap_or_else(|e| e.into_inner());
                while !*dirty {
                    dirty = saver.wake.wait(dirty).unwrap_or_else(|e| e.into_inner());
                }
                *dirty = false;
                drop(dirty);
                // A burst of changes is written once.
                std::thread::sleep(std::time::Duration::from_millis(300));
                if let Some(path) = ini_path() {
                    match std::fs::write(&path, text()) {
                        Ok(()) => tracing::info!("mod settings: saved {}", path.display()),
                        Err(e) => tracing::warn!("mod settings: {} not saved: {e}", path.display()),
                    }
                }
            }
        });
        saver
    });
}

fn wake_saver() {
    if let Some(saver) = SAVER.get() {
        // try_lock: the UI thread never waits on the saver.
        if let Ok(mut d) = saver.dirty.try_lock() {
            *d = true;
            saver.wake.notify_one();
        } else {
            let _ = std::thread::Builder::new().name("bbc-mods-mark".into()).spawn(|| {
                if let Some(s) = SAVER.get() {
                    *s.dirty.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    s.wake.notify_one();
                }
            });
        }
    }
}
