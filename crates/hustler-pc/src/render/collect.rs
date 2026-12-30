//! The first start (`docs/PC_RENDER.md`, "The first start").
//!
//! What is compiled before play comes from a list of what the engine creates ([`super::met`]), and nobody has one but the engine itself: it names three
//! quarters of it in its first seconds, and the rest when it loads the world. So a first start opens the game once for that alone, in a process of its own
//! ([`before_all`]). The player goes through the menu as in any new game. As soon as the engine has named everything, that process ends itself
//! ([`until_all_is_named`]), everything is compiled ([`super::prepare`]), and then the game opens to be played. What was chosen in the menu is kept: it has the
//! player's own folder.
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

use super::met::Met;
use super::start::{Places, folder, known};
use super::{created, frames, prepare};
use crate::panels::waiting::{self, Wish};
use crate::title;

/// For the process that is there for the list.
const COLLECTS: &str = "HUSTLER_COLLECTS";
/// Says that the list is whole, and for which build of the game.
const WHOLE: &str = "collected.txt";
/// The same of a list made with the smaller console's settings, with which the engine creates fewer.
const WHOLE_SMALL: &str = "collected-series-s.txt";
/// The engine creates some 60,000 before its menu and some 84,000 with a world.
const MANY: u64 = 70_000;
/// Nothing new for so long: that was all of it. (It creates those of the world within three seconds.)
const QUIET: Duration = Duration::from_secs(4);
const LOOK: Duration = Duration::from_millis(250);
/// By then the game's own window is over the one that was there before it.
const COVERED: Duration = Duration::from_secs(8);

/// This process is there for the list alone.
pub fn only_collects() -> bool {
    static IS: OnceLock<bool> = OnceLock::new();
    *IS.get_or_init(|| std::env::var_os(COLLECTS).is_some())
}

/// What the engine creates has just been collected, and the player waits.
static JUST: AtomicBool = AtomicBool::new(false);
pub(super) fn just_collected() -> bool {
    JUST.load(Relaxed)
}

/// Everything is named, and this process is about to end: nobody has to wait for a pipeline any more.
static NAMED: AtomicBool = AtomicBool::new(false);
pub(super) fn all_is_named() -> bool {
    NAMED.load(Relaxed)
}

/// What is to come of this start.
#[derive(Debug, PartialEq, Eq)]
pub enum Then {
    GoesOn,
    /// The player closed a window: that was it for now.
    Ends,
}

/// Whether the lists know all the engine creates. The larger console's list does for both; the smaller one's says nothing about the larger one, however
/// long it is.
fn is_whole(folder: &Path, lists: &[PathBuf], small: bool) -> bool {
    let said = |name| std::fs::read_to_string(folder.join(name)).is_ok_and(|of| of.trim() == title::BUILD);
    if said(WHOLE) || said(WHOLE_SMALL) {
        return small || said(WHOLE);
    }
    lists.iter().filter_map(|list| Some(created::count(&std::fs::read(list).ok()?))).any(|n| n >= MANY)
}

/// Before anything of the game's is there: on a first start it opens once, so that the engine says what is to be compiled.
pub fn before_all(places: &Places) -> Then {
    let Some(folder) = folder(places).filter(|_| prepare::looks()) else { return Then::GoesOn };
    let small = crate::start::small();
    if is_whole(&folder, &known(places), small) {
        return Then::GoesOn;
    }
    tracing::info!("PC renderer: nobody knows yet what the engine creates here: the game opens once to say so, and is prepared behind that");
    if waiting::open_first() {
        while waiting::wish() == Wish::Wait {
            std::thread::sleep(Duration::from_millis(50));
        }
        if waiting::wish() == Wish::End {
            waiting::over();
            return Then::Ends;
        }
        waiting::begins();
    }
    let ended = std::env::current_exe().and_then(|program| Command::new(program).args(std::env::args_os().skip(1)).env(COLLECTS, "1").spawn()).and_then(until_it_ends);
    waiting::over();
    let whole = is_whole(&folder, &[], small);
    JUST.store(whole, Relaxed);
    match ended {
        _ if whole => tracing::info!("PC renderer: the engine has said what it creates"),
        // (It was closed in the menu.)
        Ok(true) => return Then::Ends,
        Ok(false) => tracing::warn!("PC renderer: the game broke off before the engine had said all it creates; the next start asks again"),
        Err(why) => tracing::warn!("PC renderer: the game could not be opened to say what the engine creates: {why}"),
    }
    Then::GoesOn
}

/// Whether it ended in order.
fn until_it_ends(mut game: Child) -> std::io::Result<bool> {
    // SAFETY: a plain call: that process may come to the front.
    unsafe { AllowSetForegroundWindow(game.id()) };
    let mut began = Some(Instant::now());
    loop {
        if let Some(ended) = game.try_wait()? {
            return Ok(ended.success());
        }
        if began.is_some_and(|b| b.elapsed() >= COVERED) {
            began = None;
            waiting::over();
        }
        std::thread::sleep(LOOK);
    }
}

/// When nothing new has come for a while, that was all: behind the world's, or once there is a world.
#[derive(Default)]
struct Named {
    created: u64,
    since: Option<Instant>,
}

impl Named {
    /// `world`: it is drawn.
    fn all(&mut self, created: u64, world: bool, now: Instant) -> bool {
        if created != self.created || self.since.is_none() {
            (self.created, self.since) = (created, Some(now));
        }
        (created >= MANY || world && created > 0) && self.since.is_some_and(|since| now - since >= QUIET)
    }
}

/// In the process that is there for the list: ends it when the list is whole and on disk.
pub(super) fn until_all_is_named(met: &Met, folder: &Path) {
    let mut named = Named::default();
    loop {
        std::thread::sleep(LOOK);
        let all = named.all(met.created(), frames::world_drawn(), Instant::now());
        if met.created() >= MANY {
            NAMED.store(true, Relaxed);
        }
        if all && met.is_written() {
            break;
        }
    }
    if let Err(why) = std::fs::write(folder.join(if crate::start::small() { WHOLE_SMALL } else { WHOLE }), title::BUILD) {
        tracing::warn!("PC renderer: {}: {why}", folder.display());
    }
    tracing::info!("PC renderer: that is all the engine creates: {}", met.line());
    crate::system::end("everything is known that is to be prepared; it opens again behind that");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worlds_are_waited_for_and_then_a_silence() {
        let (mut named, began) = (Named::default(), Instant::now());
        let mut at = |created, world, seconds| named.all(created, world, began + Duration::from_secs(seconds));
        // The menu may stand there for as long as somebody likes.
        assert!(!at(60_699, false, 3) && !at(60_699, false, 900));
        assert!(!at(84_184, false, 901) && !at(84_184, false, 904));
        assert!(!at(84_190, false, 905) && !at(84_190, false, 908));
        assert!(at(84_190, false, 909));
        // Another console's settings, with fewer of them.
        let (mut named, began) = (Named::default(), Instant::now());
        assert!(!named.all(50_000, true, began));
        assert!(named.all(50_000, true, began + QUIET));
        assert!(!Named::default().all(0, true, began));
    }

    #[test]
    fn a_list_is_whole_by_its_length_or_by_what_was_written_down() {
        let folder = std::env::temp_dir().join(format!("hustler-collect-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let list = folder.join("created.bin");
        let of = |n: usize| [&created::TAG[..], &[1, 0, 0, 0, 0].repeat(n)].concat();
        let whole = |list: &PathBuf| [false, true].map(|small| is_whole(&folder, std::slice::from_ref(list), small));
        assert_eq!(whole(&list), [false; 2]);
        std::fs::write(&list, of(60_699)).unwrap();
        assert_eq!(whole(&list), [false; 2]);
        std::fs::write(&list, of(84_000)).unwrap();
        assert_eq!(whole(&list), [true; 2]);
        // Made with the smaller console's settings: the larger one's are still to come, however many there are.
        std::fs::write(folder.join(WHOLE_SMALL), title::BUILD).unwrap();
        assert_eq!(whole(&list), [false, true]);
        std::fs::remove_file(&list).unwrap();
        assert_eq!(whole(&list), [false, true]);
        std::fs::remove_file(folder.join(WHOLE_SMALL)).unwrap();
        std::fs::write(folder.join(WHOLE), "another build").unwrap();
        assert_eq!(whole(&list), [false; 2]);
        std::fs::write(folder.join(WHOLE), title::BUILD).unwrap();
        assert_eq!(whole(&list), [true; 2]);
        std::fs::write(folder.join(WHOLE_SMALL), title::BUILD).unwrap();
        assert_eq!(whole(&list), [true; 2]);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
