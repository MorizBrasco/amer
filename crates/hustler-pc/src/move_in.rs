//! A player of the program before this one (Scarlett's branch `prior-base`) moves in: saves, what the game keeps beside them, `settings.ini` and
//! `bindings.ini`, in one step and with a way back (docs/PC_SYSTEM.md, "Moving in"; job RB.MIGRATE; own work).
//!
//! Nothing in the old folder is ever written to: going back to that version is starting it. Here all of it is made beside what there is first; then
//! what there was goes into a folder of its own (`before-move-<n>`) and the new takes its place. [`back`] turns that round, and what was played
//! meanwhile goes into a folder of its own as well (`after-move-<n>`). Neither deletes a save.
use std::io::{Error, ErrorKind, Result as Io};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use hustler_input::mnk::earlier as bindings;
use larp_core::patience::Patience;
use larp_core::text;

use crate::{settings, system, title};

/// What moves, in this order.
const PARTS: [&str; 4] = ["saves", "storage", "settings.ini", "bindings.ini"];
/// Says in a `before-move-<n>` what was replaced: for each part a line with its name and `had` or `new`.
const NOTE: &str = "moved.txt";
/// Where everything is made first.
const MADE: &str = "moving-in";
/// How long a virus scanner or a backup may be at a file.
const PATIENCE: Duration = Duration::from_secs(5);

/// Why nothing was done.
#[derive(Debug, PartialEq)]
pub enum No {
    /// There are saves here already: the player has to say that others may take their place.
    Ask(String),
    Because(String),
}

impl From<String> for No {
    fn from(why: String) -> No {
        No::Because(why)
    }
}

/// Where what moves is, in this version.
struct Here {
    /// The player's folder, with the saves and the settings.
    player: PathBuf,
    /// The folder of this version, with `bin` in it.
    program: PathBuf,
}

impl Here {
    fn new(program: &Path, data: &Path) -> Here {
        Here { player: data.join(id()), program: program.to_owned() }
    }

    fn place(&self, part: &str) -> PathBuf {
        if part == "bindings.ini" { self.program.join(part) } else { self.player.join(part) }
    }

    /// Nobody plays with it, and nobody begins to until this process ends.
    fn alone(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.player).map_err(|e| at(&self.player, e))?;
        match system::alone(&self.player) {
            Ok(true) => Ok(()),
            _ => Err("the game is running: end it first".into()),
        }
    }

    /// The numbers of the moves there were.
    fn moves(&self, name: &str) -> Vec<u32> {
        let entries = std::fs::read_dir(&self.player).into_iter().flatten().flatten();
        entries.filter_map(|e| e.file_name().to_str()?.strip_prefix(name)?.parse().ok()).collect()
    }

    /// Puts back what stands in the note of move `n`. What is in its place goes to `aside`. (Where a move was cut off, the rest is still in its
    /// place.)
    fn put_back(&self, n: u32, aside: &Path) -> Io<()> {
        let kept = self.player.join(format!("before-move-{n}"));
        for line in std::fs::read_to_string(kept.join(NOTE))?.lines() {
            let Some((what, part)) = line.split_once(' ').filter(|(_, part)| PARTS.contains(part)) else { continue };
            let (old, place) = (kept.join(part), self.place(part));
            if what == "had" && !there(&old)? {
                continue;
            }
            if there(&place)? {
                std::fs::create_dir_all(aside)?;
                shift(&place, &aside.join(part))?;
            }
            if what == "had" {
                shift(&old, &place)?;
            }
        }
        std::fs::remove_file(kept.join(NOTE))?;
        // (Empty now; if somebody put something into it, it stays.)
        let _ = std::fs::remove_dir(&kept);
        Ok(())
    }
}

/// The name of the game's folder among a player's data.
fn id() -> String {
    format!("{:08X}", title::ID)
}

fn at(path: &Path, e: Error) -> String {
    format!("{}: {e}", shown(path))
}

/// A path as the player knows it. (Windows gives a whole one with a mark in front.)
fn shown(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\").map_or(text.clone(), str::to_owned)
}

fn there(path: &Path) -> Io<bool> {
    path.try_exists()
}

/// Moves a file or a folder. (`bindings.ini` may be on another disk than the saves.)
fn shift(from: &Path, to: &Path) -> Io<()> {
    match Patience::of(PATIENCE).with(|| std::fs::rename(from, to)) {
        Err(e) if e.kind() == ErrorKind::CrossesDevices && from.is_file() => {
            // (Never a part of it under its own name: that would be taken for the whole.)
            let new = to.with_extension("copied");
            std::fs::copy(from, &new)?;
            std::fs::rename(&new, to)?;
            std::fs::remove_file(from)
        }
        done => done,
    }
}

/// A file's path in its folder, how long it is and when it was written.
type File = (PathBuf, u64, SystemTime);

/// All files below a folder.
fn files(root: &Path) -> Io<Vec<File>> {
    let (mut found, mut folders) = (Vec::new(), vec![PathBuf::new()]);
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(root.join(&folder))? {
            let entry = entry?;
            let (name, meta) = (folder.join(entry.file_name()), entry.metadata()?);
            if meta.is_dir() {
                folders.push(name);
            } else {
                found.push((name, meta.len(), meta.modified()?));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Copies all files below a folder, and looks whether they are what they were. (Empty folders say nothing to the game.)
fn copy(from: &Path, to: &Path) -> Result<(), String> {
    let list = |of: &Path| files(of).map_err(|e| at(of, e));
    std::fs::create_dir_all(to).map_err(|e| at(to, e))?;
    let all = list(from)?;
    for (name, ..) in &all {
        let (old, new) = (from.join(name), to.join(name));
        std::fs::create_dir_all(new.parent().unwrap_or(to)).map_err(|e| at(&new, e))?;
        Patience::of(PATIENCE).with(|| std::fs::copy(&old, &new)).map_err(|e| at(&old, e))?;
    }
    same(&all, &list(from)?, &list(to)?).then_some(()).ok_or_else(|| format!("{} changed while it was copied: end the game of the version before first", shown(from)))
}

/// Whether nothing changed while files were copied, and all of them are there in their full length. (The copies may bear another time.)
fn same(before: &[File], after: &[File], copied: &[File]) -> bool {
    before == after && before.iter().map(|f| (&f.0, f.1)).eq(copied.iter().map(|f| (&f.0, f.1)))
}

/// How many saves the player sees, and when the last one was made.
fn saves(folder: &Path) -> Io<(usize, Option<SystemTime>)> {
    if !there(folder)? {
        return Ok((0, None));
    }
    // (<user>/<configuration>/<slot>~<hash>/v<n>/<part>; the player's are SARC0000 and so on, the others the game's own.)
    let mut slots = std::collections::BTreeSet::new();
    let mut last = None;
    for (name, _, written) in files(folder)? {
        let slot = name.iter().take(3).collect::<PathBuf>();
        if slot.file_name().is_some_and(|slot| slot.to_string_lossy().starts_with("SARC")) {
            slots.insert(slot);
            last = last.max(Some(written));
        }
    }
    Ok((slots.len(), last))
}

fn described((many, last): (usize, Option<SystemTime>)) -> String {
    let age = last.and_then(|last| last.elapsed().ok()).map(|age| age.as_secs() / 60);
    let ago = match age {
        Some(minutes @ ..120) => format!(", the last one {minutes} min old"),
        Some(minutes @ ..2880) => format!(", the last one {} h old", minutes / 60),
        Some(minutes) => format!(", the last one {} days old", minutes / 1440),
        None => String::new(),
    };
    format!("{many} {}{ago}", if many == 1 { "save" } else { "saves" })
}

/// The folder of the version before, whichever part of it the player named.
fn earlier(named: &Path) -> Result<PathBuf, String> {
    let full = std::fs::canonicalize(named).map_err(|e| at(named, e))?;
    let found = full.ancestors().take(3).find(|folder| folder.join("data").join(id()).is_dir());
    found.map(Path::to_owned).ok_or_else(|| format!("there is no data\\{} in {}: that is not the folder of the version before", id(), named.display()))
}

fn text_of(path: &Path) -> Result<Option<String>, String> {
    match Patience::of(PATIENCE).with(|| text::read(path)) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(at(path, e)),
    }
}

/// Everything of the player's in the folder `old` comes into this version, which is in `program` and has its data in `data`. `replace`: also where there
/// are saves already. What was done, line by line.
pub fn from(old: &Path, program: &Path, data: &Path, replace: bool) -> Result<Vec<String>, No> {
    let here = Here::new(program, data);
    here.alone()?;
    bring(old, &here, replace)
}

fn bring(old: &Path, here: &Here, replace: bool) -> Result<Vec<String>, No> {
    let old = earlier(old)?;
    let theirs = old.join("data").join(id());
    if std::fs::canonicalize(&here.player).is_ok_and(|ours| ours == theirs) {
        return Err(No::Because("that is the folder of this version".into()));
    }
    let said = |path: &Path, e| No::Because(at(path, e));
    let (come, are) = (theirs.join("saves"), here.place("saves"));
    let come = saves(&come).map_err(|e| said(&come, e))?;
    let are = saves(&are).map_err(|e| said(&are, e))?;
    if are.0 > 0 && !replace {
        return Err(No::Ask(format!("Here there is already: {}. In the other folder: {}.", described(are), described(come))));
    }

    let made = here.player.join(MADE);
    let clear = || match std::fs::remove_dir_all(&made) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(at(&made, e)),
        _ => Ok(()),
    };
    // (One that was cut off.)
    clear()?;
    let lines = make(&old, &theirs, &made).and_then(|mut lines| {
        let n = take_their_places(here, &made)?;
        lines.insert(0, format!("Moved in: {}.", described(come)));
        lines.push(format!("What was here before is in {}.", shown(&here.player.join(format!("before-move-{n}")))));
        Ok(lines)
    });
    // (What is left of it is copies.)
    let _ = clear();
    Ok(lines?)
}

/// Makes what is to be here in the folder `made`.
fn make(old: &Path, theirs: &Path, made: &Path) -> Result<Vec<String>, String> {
    std::fs::create_dir(made).map_err(|e| at(made, e))?;
    for part in ["saves", "storage"] {
        let from = theirs.join(part);
        if from.is_dir() {
            copy(&from, &made.join(part))?;
        }
    }
    let mut lines = Vec::new();
    if !old.join("bin").join("launch.ps1").is_file() {
        lines.push("The settings and keys stay those of this version: that folder has none of Scarlett's.".into());
        return Ok(lines);
    }
    let write = |part: &str, text: &str| {
        let to = made.join(part);
        std::fs::write(&to, text).map_err(|e| at(&to, e))
    };
    let settings = settings::earlier::carry_over(text_of(&theirs.join("settings.ini"))?.as_deref(), text_of(&old.join("options.ini"))?.as_deref());
    if let Some(text) = &settings.text {
        write("settings.ini", text)?;
    }
    lines.extend(settings.said.into_iter().map(|line| format!("settings.ini: {line}")));
    let beside = bindings::Beside {
        speed_itself: !old.join("settings-backup").join("sensitivity-multiplier.done").is_file(),
        camera: settings.camera.as_deref(),
        prompts: settings.prompts.as_deref(),
    };
    if let Some((text, said)) = bindings::carry_over(text_of(&old.join("bindings.ini"))?.as_deref(), &beside) {
        write("bindings.ini", &text)?;
        lines.extend(said.into_iter().map(|line| format!("bindings.ini: {line}")));
    }
    Ok(lines)
}

/// What is in `made` takes the places of what is here, and that goes into a new `before-move-<n>`. All of it or nothing. Which number it is.
fn take_their_places(here: &Here, made: &Path) -> Result<u32, String> {
    let parts: Vec<_> = PARTS.into_iter().filter(|part| made.join(part).exists()).collect();
    if parts.is_empty() {
        return Err("there is nothing in that folder to bring along".into());
    }
    let n = here.moves("before-move-").into_iter().chain(here.moves("after-move-")).max().unwrap_or(0) + 1;
    let kept = here.player.join(format!("before-move-{n}"));
    let begin = || {
        std::fs::create_dir(&kept)?;
        let mut note = String::new();
        for part in &parts {
            note += &format!("{} {part}\r\n", if there(&here.place(part))? { "had" } else { "new" });
        }
        let mut file = std::fs::File::create_new(kept.join(NOTE))?;
        std::io::Write::write_all(&mut file, note.as_bytes())?;
        file.sync_all()
    };
    begin().map_err(|e| at(&kept, e))?;
    let swap = |part: &str| {
        let place = here.place(part);
        if there(&place)? {
            shift(&place, &kept.join(part))?;
        }
        shift(&made.join(part), &place)
    };
    for part in parts {
        if let Err(e) = swap(part) {
            let why = at(&here.place(part), e);
            return Err(match here.put_back(n, &made.join("again")) {
                Ok(()) => format!("{why}. Everything is as it was."),
                Err(e) => format!("{why}. Not all of what was here could be put back ({e}): it is in {}.", shown(&kept)),
            });
        }
    }
    Ok(n)
}

/// The last move is undone: what was here before it is here again.
pub fn back(program: &Path, data: &Path) -> Result<Vec<String>, No> {
    let here = Here::new(program, data);
    here.alone()?;
    undo(&here)
}

fn undo(here: &Here) -> Result<Vec<String>, No> {
    let done = |n: &u32| here.player.join(format!("before-move-{n}")).join(NOTE).is_file();
    let n = here.moves("before-move-").into_iter().filter(done).max().ok_or("nobody moved in here, so there is nothing to undo".to_owned())?;
    let aside = here.player.join(format!("after-move-{n}"));
    here.put_back(n, &aside).map_err(|e| format!("not all of it is put back, try again: {e}"))?;
    Ok(vec!["Everything is as it was before the move.".into(), format!("What was here until now, with all that was played since, is in {}.", shown(&aside))])
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!("hustler-move-{name}-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed)));
            std::fs::create_dir(&path).unwrap();
            Folder(std::fs::canonicalize(path).unwrap())
        }

        /// (Windows takes no `/` in a path that is already whole.)
        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name.replace('/', "\\"))
        }

        fn write(&self, name: &str, text: &str) {
            let path = self.path(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        /// Every file below it, and what it says.
        fn all(&self) -> Vec<(String, String)> {
            let name = |path: &Path| path.to_str().unwrap().replace('\\', "/");
            files(&self.0).unwrap().iter().map(|(path, ..)| (name(path), std::fs::read_to_string(self.0.join(path)).unwrap())).collect()
        }

        fn says(&self, name: &str) -> String {
            std::fs::read_to_string(self.path(name)).unwrap()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const USER: &str = "saves/0009000000000001/00000000-0000-0000-0000-00007952987a";
    const PLAYER: &str = "data/7952987A";

    fn old() -> Folder {
        let old = Folder::new("old");
        old.write("bin/launch.ps1", "");
        old.write("settings-backup/sensitivity-multiplier.done", "");
        old.write("bindings.ini", "# Scheme = default\nSensitivity = 2.000\nA = Space, Enter\nX = F\nINPUT_RELOAD = T\n");
        old.write("options.ini", "depth_of_field = off\n");
        old.write(&format!("{PLAYER}/{USER}/SARC0000~0123456789abcdef/v7/0"), "the old story");
        old.write(&format!("{PLAYER}/{USER}/SARC0001~0123456789abcdee/v1/0"), "another");
        old.write(&format!("{PLAYER}/{USER}/SettingsProfileSettings~0123456789abcded/v1/0"), "the game's own");
        old.write(&format!("{PLAYER}/storage/a/b"), "stored");
        old.write(&format!("{PLAYER}/settings.ini"), "[picture]\nlod_scale = 1.37\nborderless = off\nvehicle_camera = off\n");
        old.write(&format!("{PLAYER}/crashes.log"), "not for others");
        old
    }

    fn here(new: &Folder) -> Here {
        Here::new(&new.0, &new.0.join("data"))
    }

    #[test]
    fn everything_comes_along_and_the_old_folder_stays_as_it_is() {
        let (old, new) = (old(), Folder::new("empty"));
        let before = old.all();
        std::fs::create_dir_all(new.path(PLAYER)).unwrap();
        // (Any folder of the old version will do.)
        let lines = bring(&old.0.join("data"), &here(&new), false).unwrap();
        assert!(lines[0].starts_with("Moved in: 2 saves, the last one 0 min old"), "{lines:?}");
        assert_eq!(old.all(), before);
        for name in [format!("{USER}/SARC0000~0123456789abcdef/v7/0"), format!("{USER}/SettingsProfileSettings~0123456789abcded/v1/0"), "storage/a/b".into()] {
            assert_eq!(new.says(&format!("{PLAYER}/{name}")), old.says(&format!("{PLAYER}/{name}")));
        }
        let settings = new.says(&format!("{PLAYER}/settings.ini"));
        assert!(["lod_scale = 1.5", "display_mode = windowed", "depth_of_field = off"].iter().all(|line| settings.contains(line)), "{settings}");
        let keys = new.says("bindings.ini");
        let has = |line: &str| keys.lines().any(|l| l == line);
        assert!(["Sensitivity = 0.09", "AimSensitivity = 0.003", "X = F, T", "VehicleAutoCenter = off"].into_iter().all(has), "{keys}");
        assert!(!new.path(PLAYER).join("crashes.log").exists() && !new.path(PLAYER).join(MADE).exists());
        // And back: there was nothing.
        undo(&here(&new)).unwrap();
        assert!(new.all().iter().all(|(name, _)| name.starts_with("data/7952987A/after-move-1/")), "{:?}", new.all());
        assert!(matches!(undo(&here(&new)), Err(No::Because(_))));
    }

    #[test]
    fn the_way_back_keeps_what_was_here_and_what_was_played_since() {
        let (old, new) = (old(), Folder::new("played"));
        let story = format!("{PLAYER}/{USER}/SARC0000~0123456789abcdef/v1/0");
        new.write(&story, "the new story");
        new.write(&format!("{PLAYER}/settings.ini"), "frame_rate = 60\n");
        new.write("bindings.ini", "A = Space\n");
        let before = new.all();
        // Others take the place of saves only if the player says so.
        let asked = bring(&old.0, &here(&new), false);
        assert!(matches!(&asked, Err(No::Ask(why)) if why.contains("already: 1 save,") && why.contains("folder: 2 saves,")), "{asked:?}");
        assert_eq!(new.all(), before);

        let first = bring(&old.0, &here(&new), true).unwrap();
        assert!(first.last().unwrap().ends_with("before-move-1."), "{first:?}");
        assert!(!new.path(&story).exists(), "not one slot of two stories");
        let played = format!("{PLAYER}/{USER}/SARC0000~0123456789abcdef/v8/0");
        new.write(&played, "it goes on");
        undo(&here(&new)).unwrap();
        let mut now = new.all();
        now.retain(|(name, _)| !name.contains("/after-move-1/"));
        assert_eq!(now, before);
        assert_eq!(new.says(&played.replace("7952987A/saves", "7952987A/after-move-1/saves")), "it goes on");
        // Another time has another number, so that nothing kept is written over.
        assert!(bring(&old.0, &here(&new), true).unwrap().last().unwrap().ends_with("before-move-2."));
    }

    #[test]
    fn a_game_that_still_writes_is_noticed() {
        let old = old();
        let list = || files(&old.0).unwrap();
        let all = list();
        assert!(same(&all, &list(), &all));
        // One copy that ends early, one save more, one that says something else in as many letters.
        let mut short = all.clone();
        short[0].1 += 1;
        assert!(!same(&all, &all, &short) && !same(&all, &all, &all[1..]));
        std::thread::sleep(Duration::from_millis(50));
        old.write(&format!("{PLAYER}/storage/a/b"), "STORED");
        assert!(!same(&all, &list(), &all));
    }

    #[test]
    fn a_move_that_fails_changes_nothing() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let (old, new) = (old(), Folder::new("fails"));
        new.write(&format!("{PLAYER}/{USER}/SARC0000~0123456789abcdef/v1/0"), "the new story");
        new.write("bindings.ini", "A = Space\n");
        let before = new.all();
        // The keys come last, and somebody has the file for himself: what has changed places by then goes back.
        let held = std::fs::File::options().read(true).share_mode(0).open(new.0.join("bindings.ini")).unwrap();
        let why = bring(&old.0, &here(&new), true);
        drop(held);
        assert!(matches!(&why, Err(No::Because(why)) if why.ends_with("Everything is as it was.")), "{why:?}");
        assert_eq!(new.all(), before);
    }

    #[test]
    fn one_that_was_cut_off_can_be_undone() {
        let new = Folder::new("cut");
        new.write(&format!("{PLAYER}/before-move-1/{NOTE}"), "had saves\r\nnew storage\r\nhad settings.ini\r\nnew bindings.ini\r\n");
        // The saves had gone and nothing was in their place yet; the rest was still to come.
        new.write(&format!("{PLAYER}/before-move-1/{USER}/SARC0000~0123456789abcdef/v1/0"), "the story");
        new.write(&format!("{PLAYER}/settings.ini"), "frame_rate = 60\n");
        undo(&here(&new)).unwrap();
        let names: Vec<_> = new.all().into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, [format!("{PLAYER}/{USER}/SARC0000~0123456789abcdef/v1/0"), format!("{PLAYER}/settings.ini")]);
    }

    #[test]
    fn a_folder_that_is_not_the_old_versions_is_refused() {
        let (old, new) = (old(), Folder::new("refused"));
        let why = |from: &Path, here: &Here| match bring(from, here, false) {
            Err(No::Because(why)) => why,
            other => panic!("{other:?}"),
        };
        assert!(why(&new.0, &here(&new)).contains("not the folder of the version before"));
        assert!(why(&new.0.join("nowhere"), &here(&new)).contains("nowhere"));
        assert!(why(&old.0, &here(&old)).contains("folder of this version"));
        // Another program's folder has the same saves, and its settings and keys mean something else.
        std::fs::remove_file(old.path("bin/launch.ps1")).unwrap();
        std::fs::create_dir_all(new.path(PLAYER)).unwrap();
        assert!(bring(&old.0, &here(&new), false).unwrap()[1].contains("stay those of this version"));
        assert!(!new.0.join("bindings.ini").exists() && !new.path(PLAYER).join("settings.ini").exists());
    }
}
