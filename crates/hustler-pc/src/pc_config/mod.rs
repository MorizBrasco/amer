//! PC Config: the player's settings in the game's own Settings screen, opened by an entry of its own below Settings in the pause menu
//! (`bbc_mods::pause_entries`, after fxceless's bbc-mods), in short tabs. F10 keeps everything.
//!
//! `LARP_NATIVE_PC_CONFIG=1`, off by default.
//!
//! Every row is an option of [`settings`], or one of `bindings.ini` ([`controls`]): the same value, the same file, the same names as in F10. What
//! stands where is [`rows`]; a row nothing goes by yet is greyed and says which job it waits for. A change waits for *Apply* in the footer, so
//! several have the engine make its pictures anew once, not at each notch of a slider. The game's thread for its interface only notes a change; a
//! thread of our own writes it.
mod rows;

use std::collections::BTreeMap;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use bbc_mods::native_screen;
use bbc_mods::switches::{self, HostRow, HostScreen, HostSection, HostTab};
use larp_game::settings::When;

use crate::panels::controls;
use crate::settings;
use rows::{Row, TABS};

/// The footer's text of *Restore All* with the prompt for the game behind the menu before it: the title draws the button of an input it is
/// given by name in a text, in the look of what is in use (the right stick, or the key bound to it).
const SHOW_GAME: &std::ffi::CStr = c"Show Game ~INPUT_FRONTEND_RS~    Restore All";

/// What a row is about: an option of `settings.ini`, or one of `bindings.ini`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Of {
    Settings(&'static str),
    Controls(&'static str),
}

/// A row as it is now.
#[derive(Clone, Debug, PartialEq)]
struct Now {
    label: String,
    about: String,
    values: Vec<String>,
    current: usize,
    default: usize,
    /// The value that means on, of an option that is only on or off.
    on: Option<usize>,
    /// Why it cannot be changed, if so.
    locked: Option<String>,
    /// A change counts from the next start on.
    restart: bool,
    /// The engine makes its pictures anew for a change.
    anew: bool,
}

/// A row nothing goes by yet.
fn waits(label: &str, about: &str, job: &str) -> Now {
    let why = if job.is_empty() { "Not available in this version yet".into() } else { format!("Not available in this version yet (it comes with {job})") };
    Now {
        label: label.into(),
        about: about.into(),
        values: vec!["not available yet".into()],
        current: 0,
        default: 0,
        on: None,
        locked: Some(why),
        restart: false,
        anew: false,
    }
}

/// A row of the table, by what the settings have for it (and whether that does anything here).
fn now(row: &Row, has: Option<&(settings::Shown, bool)>) -> Now {
    let Some((o, works)) = has else { return waits(row.label, row.about, row.job) };
    if !works {
        return waits(o.def.label, o.def.about, row.job);
    }
    let usual = if o.usual.is_empty() { "default".to_owned() } else { format!("default ({})", o.usual) };
    let all = std::iter::once(usual).chain(o.def.choices.iter().map(|c| c.text.to_owned())).collect();
    let (values, current, locked) = match &o.fixed {
        Some((value, by)) => (vec![value.clone()], 0, Some(format!("Fixed by {by} for this start"))),
        None => (all, o.pick.map_or(0, |pick| pick + 1), None),
    };
    Now {
        label: o.def.label.into(),
        about: o.def.about.into(),
        values,
        current,
        default: 0,
        on: None,
        locked,
        restart: matches!(o.def.when, When::Start(_)),
        anew: o.def.when == When::Reset,
    }
}

fn control(c: controls::Now) -> (Of, Now) {
    let on = (c.values == ["off", "on"]).then_some(1);
    let now = Now {
        label: c.label.into(),
        about: c.about.into(),
        values: c.values,
        current: c.at,
        default: c.usual,
        on,
        locked: None,
        restart: c.restart,
        anew: false,
    };
    (Of::Controls(c.key), now)
}

/// Every row there is, in the table's order and then those of keyboard and mouse: a row's number is its place here.
fn all() -> Vec<(Of, Now)> {
    let table: Vec<&'static Row> = TABS.iter().flat_map(|t| t.sections).flat_map(|s| s.rows).collect();
    let keys: Vec<&str> = table.iter().map(|r| r.key).collect();
    let has = settings::named_shown(&keys);
    let of_table = table.iter().zip(&has).map(|(r, has)| (Of::Settings(r.key), now(r, has.as_ref())));
    of_table.chain(controls::now().into_iter().map(control)).collect()
}

#[derive(Default)]
struct Work {
    /// The rows as last read.
    rows: Vec<(Of, Now)>,
    /// Values chosen and waiting for *Apply*.
    staged: BTreeMap<usize, usize>,
    /// What was refused last, and why, until the next change.
    refused: BTreeMap<usize, String>,
    apply: bool,
    /// The screen was built, and its thread is at work until it closes.
    session: Option<Instant>,
    thread: bool,
}

static WORK: Mutex<Work> = Mutex::new(Work {
    rows: Vec::new(),
    staged: BTreeMap::new(),
    refused: BTreeMap::new(),
    apply: false,
    session: None,
    thread: false,
});
static WAKE: Condvar = Condvar::new();

fn work() -> MutexGuard<'static, Work> {
    WORK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The row as the game's screen shows it: what was chosen, else what is set.
fn host_row(id: usize, w: &Work) -> Option<HostRow> {
    let (_, r) = w.rows.get(id)?;
    let staged = w.staged.get(&id).copied();
    let current = staged.unwrap_or(r.current).min(r.values.len().saturating_sub(1));
    let mut label = r.label.clone();
    if r.on.is_none() {
        label = format!("{label}: {}", r.values.get(current).map_or("", String::as_str));
    }
    if staged.is_some() {
        label.push_str(" *");
    }
    let mut note = if let Some(why) = &r.locked {
        format!("{why}. ")
    } else if let Some(why) = w.refused.get(&id) {
        format!("Not saved: {why}. ")
    } else if staged.is_some() {
        "Waiting for Apply, at the bottom of the screen. ".to_owned()
    } else {
        String::new()
    };
    if r.restart {
        note.push_str("Needs a restart: changes take effect the next time you start the game. ");
    } else if staged.is_some() && r.anew {
        note.push_str("The picture stops for a moment then. ");
    }
    Some(HostRow {
        id,
        label,
        help: note + &r.about,
        values: r.values.clone(),
        current,
        on: r.on,
        default: r.default,
        enabled: r.locked.is_none(),
    })
}

fn tabs() -> Vec<HostTab> {
    let mut w = work();
    w.rows = all();
    if w.session.is_none() {
        w.session = Some(Instant::now());
        start(&mut w);
        WAKE.notify_all();
    }
    let in_table: usize = TABS.iter().flat_map(|t| t.sections).map(|s| s.rows.len()).sum();
    let mut next = 0;
    let mut out = Vec::new();
    for tab in TABS {
        let mut sections = Vec::new();
        if tab.controls {
            let rows: Vec<HostRow> = (in_table..w.rows.len()).filter_map(|id| host_row(id, &w)).collect();
            if !rows.is_empty() {
                sections.push(HostSection { title: "Mouse and keyboard".into(), rows });
            }
        }
        for section in tab.sections {
            let rows = (next..next + section.rows.len()).filter_map(|id| host_row(id, &w)).collect();
            next += section.rows.len();
            sections.push(HostSection { title: section.title.into(), rows });
        }
        out.push(HostTab { title: tab.title.into(), sections, kbm: &[], hdr: &[] });
    }
    out
}

/// Notes a change (the game's thread for its interface).
fn set(id: usize, value: usize) {
    let mut w = work();
    if let Some(current) = w.rows.get(id).map(|(_, r)| r.current) {
        w.refused.remove(&id);
        if value == current {
            w.staged.remove(&id);
        } else {
            w.staged.insert(id, value);
        }
    }
    WAKE.notify_all();
}

/// *Apply* pressed (the same thread).
fn apply() {
    let mut w = work();
    w.apply = !w.staged.is_empty();
    WAKE.notify_all();
}

fn waiting() -> bool {
    !work().staged.is_empty()
}

/// The rows not at their default as shown, that can be changed: which, what is set, the default.
fn off_default(w: &Work) -> Vec<(usize, usize, usize)> {
    let open = w.rows.iter().enumerate().filter(|(_, (_, r))| r.locked.is_none()).map(|(id, (_, r))| (id, r.current, r.default));
    open.filter(|&(id, now, default)| w.staged.get(&id).copied().unwrap_or(now) != default).collect()
}

fn modified() -> bool {
    !off_default(&work()).is_empty()
}

/// *Restore All*: every row of every tab chosen at its default, waiting for *Apply* as any change.
fn restore_all() {
    stage_defaults(&mut work());
    WAKE.notify_all();
}

fn stage_defaults(w: &mut Work) {
    for (id, now, default) in off_default(w) {
        if now == default {
            w.staged.remove(&id);
        } else {
            w.staged.insert(id, default);
        }
    }
}

/// The changes to save now; what waits for *Apply* is dropped once the screen is closed.
fn due(w: &mut Work, open: bool) -> Vec<(usize, usize)> {
    let list = if std::mem::take(&mut w.apply) { std::mem::take(&mut w.staged).into_iter().collect() } else { Vec::new() };
    if !open {
        w.staged.clear();
        w.refused.clear();
    }
    list
}

fn start(w: &mut Work) {
    if !w.thread {
        w.thread = std::thread::Builder::new().name("pc-config".into()).spawn(run).is_ok();
    }
}

fn run() {
    loop {
        let mut w = work();
        while w.session.is_none() {
            w = WAKE.wait(w).unwrap_or_else(PoisonError::into_inner);
        }
        drop(w);
        let mut seen = false;
        loop {
            let now = Instant::now();
            // The screen is ours a moment after its rows are first asked for.
            seen |= native_screen::host_screen_open();
            let mut w = work();
            let open = native_screen::host_screen_open() || !seen && w.session.is_some_and(|t| now.duration_since(t) < Duration::from_secs(2));
            let list = due(&mut w, open);
            if !open {
                w.session = None;
            }
            drop(w);
            if !list.is_empty() {
                save(&list);
                native_screen::refresh();
            }
            if !open {
                break;
            }
            let w = work();
            drop(WAKE.wait_timeout(w, Duration::from_millis(100)));
        }
    }
}

fn save(list: &[(usize, usize)]) {
    let named: Vec<(usize, Of, usize)> = list.iter().filter_map(|&(id, v)| Some((id, work().rows.get(id)?.0, v))).collect();
    let options: Vec<_> = named.iter().filter_map(|&(_, of, v)| if let Of::Settings(key) = of { Some((key, v.checked_sub(1))) } else { None }).collect();
    let mut refused: BTreeMap<Of, String> = settings::choose_together(&options).into_iter().map(|(key, why)| (Of::Settings(key), why)).collect();
    for &(_, of, v) in &named {
        if let Of::Controls(key) = of
            && let Err(why) = controls::set(key, v)
        {
            refused.insert(of, why);
        }
    }
    tracing::info!(changed = ?named.iter().map(|n| (n.1, n.2)).collect::<Vec<_>>(), ?refused, "PC Config: saved from the game's Settings screen");
    let fresh = all();
    let mut w = work();
    w.rows = fresh;
    for (id, of, _) in named {
        if let Some(why) = refused.get(&of) {
            w.refused.insert(id, why.clone());
        }
    }
}

/// Whether the screen is offered.
fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_NATIVE_PC_CONFIG").is_ok_and(|v| v.trim() == "1"))
}

/// Puts the entry into the game's pause menu, if it is asked for. Every place in the program is compared first; one that is not as expected leaves the
/// menu as it was, which the log says.
///
/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
pub unsafe fn install(base: usize) {
    if enabled() {
        switches::register_pc_config(HostScreen { tabs, set, apply, waiting, restore_all, modified });
        // Y is Apply and X held Restore All; the title has them the other way round.
        larp_core::pad::set_face_swap(native_screen::host_screen_open);
        hustler_input::seethrough::offer(native_screen::host_screen_open, || native_screen::set_restore_all_text(SHOW_GAME));
        // A bar of the title's own Settings goes where the mouse holds it.
        native_screen::set_pull(|| hustler_input::pulled().map(|p| native_screen::Pull { row: p.row, to: p.to, since: p.since }));
        bbc_mods::pause_entries::on_text_lookup(hustler_input::words_looked_up);
        bbc_mods::pause_entries::install(base);
    }
}

#[cfg(test)]
mod tests {
    use larp_game::settings::SETTINGS;

    use super::*;

    /// Rows a tab may have, so none is a long list.
    const MOST_ROWS: usize = 13;

    fn table() -> Vec<&'static Row> {
        TABS.iter().flat_map(|t| t.sections).flat_map(|s| s.rows).collect()
    }

    fn row() -> Now {
        Now {
            label: "V-Sync".into(),
            about: "About.".into(),
            values: vec!["default".into(), "off".into(), "on".into()],
            current: 1,
            default: 0,
            on: None,
            locked: None,
            restart: false,
            anew: false,
        }
    }

    fn with(rows: Vec<Now>) -> Work {
        Work { rows: rows.into_iter().map(|r| (Of::Settings("x"), r)).collect(), ..Work::default() }
    }

    #[test]
    fn no_row_is_there_twice_and_each_says_what_it_is() {
        let all = table();
        for (i, r) in all.iter().enumerate() {
            assert!(!all[i + 1..].iter().any(|o| o.key == r.key), "{} twice", r.key);
            let known = SETTINGS.iter().any(|s| s.key == r.key);
            assert!(known || !(r.label.is_empty() || r.about.is_empty() || r.job.is_empty()), "{}: the settings do not know it, and the row does not say what it is", r.key);
        }
    }

    #[test]
    fn no_tab_is_a_long_list() {
        for t in TABS {
            let own = if t.controls { controls::now().len() } else { 0 };
            let rows = own + t.sections.iter().map(|s| s.rows.len()).sum::<usize>();
            assert!((1..=MOST_ROWS).contains(&rows), "{}: {rows} rows", t.title);
        }
    }

    #[test]
    fn a_row_is_greyed_until_something_goes_by_its_option() {
        let of = |key: &str| table().into_iter().find(|r| r.key == key).unwrap();
        // The settings do not know it: what the table says of it.
        let r = now(of("frame_cap"), None);
        assert_eq!((r.label.as_str(), r.values.len()), ("Shown frames cap", 1));
        assert!(r.locked.unwrap().contains("RB.PACING"));
        // They do, and nothing goes by it yet; then something does.
        let def = SETTINGS.iter().find(|s| s.key == "hdr").unwrap();
        let shown = || settings::Shown { def, usual: "off".into(), pick: Some(1), fixed: None };
        let r = now(of("hdr"), Some(&(shown(), false)));
        assert!(r.label == def.label && r.locked.unwrap().contains("HR.HDR"));
        let r = now(of("hdr"), Some(&(shown(), true)));
        assert_eq!((r.locked, r.current, r.values), (None, 2, vec!["default (off)".into(), "off".into(), "on".into()]));
        // An environment variable says it.
        let r = now(of("hdr"), Some(&(settings::Shown { fixed: Some(("on".into(), "LARP_HDR")), ..shown() }, true)));
        assert!(r.values == ["on"] && r.locked.unwrap().contains("LARP_HDR"));
    }

    #[test]
    fn a_row_shows_what_was_chosen() {
        let mut w = with(vec![row(), Now { restart: true, ..row() }, waits("HDR", "About.", "HR.HDR")]);
        assert_eq!(host_row(0, &w).unwrap().label, "V-Sync: off");
        w.staged.insert(0, 2);
        w.staged.insert(1, 2);
        let r = host_row(0, &w).unwrap();
        assert_eq!((r.label.as_str(), r.current, r.enabled), ("V-Sync: on *", 2, true));
        assert!(!r.help.contains("restart"));
        let help = host_row(1, &w).unwrap().help;
        assert!(help.starts_with("Waiting for Apply") && help.contains("Needs a restart: "));
        let r = host_row(2, &w).unwrap();
        assert!(!r.enabled && r.label == "HDR: not available yet" && r.help.starts_with("Not available in this version yet (it comes with HR.HDR). "));
    }

    #[test]
    fn restore_all_chooses_the_defaults_but_leaves_locked_rows() {
        let mut w = with(vec![row(), Now { locked: Some("held".into()), ..row() }, Now { current: 0, ..row() }]);
        w.staged.insert(2, 1);
        assert_eq!(off_default(&w).len(), 2);
        stage_defaults(&mut w);
        assert_eq!(w.staged, BTreeMap::from([(0, 0)]));
        assert!(off_default(&w).is_empty());
    }

    #[test]
    fn a_change_waits_for_apply_and_is_dropped_when_the_screen_closes() {
        let mut w = Work::default();
        w.staged.insert(4, 1);
        assert!(due(&mut w, true).is_empty());
        w.apply = true;
        assert_eq!(due(&mut w, true), [(4, 1)]);
        assert!(w.staged.is_empty() && !w.apply);
        w.staged.insert(4, 1);
        assert!(due(&mut w, false).is_empty() && w.staged.is_empty());
        // Applied, then closed before it was taken: still saved.
        w.staged.insert(4, 1);
        w.apply = true;
        assert_eq!(due(&mut w, false), [(4, 1)]);
    }
}
