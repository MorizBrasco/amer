//! Programs of Fidelity's in the place of the pack's (`docs/FIDELITY.md`, "Programs").
//!
//! The pack ([`super::pack`]) has a finished program for each of the game's. Fidelity changed some of them, to put right what they draw or to draw it
//! better: by rules of its translator for single programs, or by writing them anew by hand ([`written`]). Neither can be done to the pack's. So for
//! these programs ([`list`]) Fidelity's own translator (`larp-shader`) runs here, on the program as the engine hands it over when it makes a pipeline.
//! What comes of it is bound like any other ([`bindings`]).
//!
//! The translator needs the game's own program, and the pack has none of those. The first time one of the list is met it is kept, in a folder of this PC
//! beside the kept pipelines; the next starts, and the step that compiles before play, have it from there. Until one has been met, what is made ahead of
//! its first draw waits ([`Fidelity::awaits`]): it would be made with the pack's program.
//!
//! What cannot be translated or bound, or what the card refuses, stays the pack's, and the log says why. Some work together ([`list::together`]): all of
//! those are Fidelity's, or none. `LARP_PC_RENDER_FIDELITY=0` leaves all of them the pack's, a list of hashes those programs alone.
//!
//! Only a run that Ray Reconstruction may take frames in ([`words::expected`]) has any of this: without it every program is the pack's.
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use larp_shader::emit;

use super::bindings::Bindings;
use super::created;
use super::desc::Stage;
use super::pack::{Code, name};

mod bindings;
pub(super) mod host;
mod kept;
mod list;
#[cfg(test)]
pub(super) mod synthetic;
pub(crate) mod words;
mod written;

/// Which programs stay the pack's ([`left_out`]).
const SWITCH: &str = "LARP_PC_RENDER_FIDELITY";
/// Where the game's own programs of the list are kept, in the folder of the kept pipelines.
const FOLDER: &str = "fidelity";
/// Threads that translate, each with room for programs that nest deeply. (Only what is used of it is taken.)
const THREADS: usize = 4;
const STACK: usize = 64 << 20;
/// A draw waits this long for its program, then it has the pack's for good.
const PATIENCE: Duration = Duration::from_secs(20);

/// A program of ours, ready.
#[derive(Clone)]
pub(super) struct Ours {
    pub code: Code,
    pub bindings: Arc<Bindings>,
}

type Key = (u64, Stage);

/// What is known of a program that is to be ours.
enum Known {
    /// It is translated, or waits for that.
    Asked(Arc<[u8]>),
    /// As it is, and the form that leaves out pixels of each four, for a pixel program. None: it stays the pack's.
    Settled(Option<(Ours, Option<Ours>)>),
}

#[derive(Default)]
struct Books {
    known: BTreeMap<Key, Known>,
    /// Whether the programs of a group are ours, for good from the first question on ([`list::together`]).
    groups: BTreeMap<usize, bool>,
    queue: VecDeque<Key>,
    /// So many are being translated now.
    at_work: usize,
}

/// Which programs are to be ours.
type Wants = Box<dyn Fn(u64, Stage) -> bool + Send + Sync>;

pub(super) struct Fidelity {
    wants: Wants,
    /// Where the game's own programs are kept. None: nowhere.
    folder: Option<PathBuf>,
    books: Mutex<Books>,
    /// Something is in the queue.
    work: Condvar,
    /// Something is settled.
    told: Condvar,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Those a switch leaves to the pack: all (`None`), or some.
fn left_out(switch: Option<&str>) -> Option<HashSet<u64>> {
    let switch = switch.unwrap_or_default().trim();
    if matches!(switch, "0" | "off") {
        return None;
    }
    Some(switch.split(',').filter_map(|h| u64::from_str_radix(h.trim(), 16).ok()).collect())
}

/// Whether the switch leaves a program as the pack has it, and with it what else is done for that program.
pub(super) fn leaves(hash: u64) -> bool {
    static LEFT_OUT: OnceLock<Option<HashSet<u64>>> = OnceLock::new();
    LEFT_OUT.get_or_init(|| left_out(std::env::var(SWITCH).ok().as_deref())).as_ref().is_none_or(|left| left.contains(&hash))
}

/// Starts translating those of the list this PC has met before. `folder`: where what the renderer keeps lies.
/// None where all are to stay the pack's.
pub(super) fn start(folder: Option<&Path>) -> Option<Arc<Fidelity>> {
    let rr_active = words::expected();
    let has_ext = list::has_external();
    if !rr_active && !has_ext {
        return None;
    }
    let without = left_out(std::env::var(SWITCH).ok().as_deref())?;
    let folder = folder.map(|f| f.join(FOLDER));
    let wants = move |hash, stage| {
        !without.contains(&hash) && if rr_active { list::has(hash, stage) } else { list::has_external_hash(hash, stage) }
    };
    let all = Arc::new(Fidelity::new(folder, Box::new(wants)));
    all.met_before();
    for i in 0..THREADS {
        let its = Arc::downgrade(&all);
        let work = move || {
            while let Some(all) = its.upgrade() {
                all.work_on_one();
            }
        };
        let thread = std::thread::Builder::new().name(format!("fidelity {i}")).stack_size(STACK).spawn(work);
        if let Err(e) = thread {
            tracing::warn!("PC renderer: no thread for Fidelity's programs: {e}");
            if i == 0 {
                return None;
            }
        }
    }
    Some(all)
}

/// Names what these programs come of: the translator, those written by hand, the switch, and which of the game's have been met. When it is another, a
/// pipeline that was finished may not be any more. (Behind [`host::tell`].)
pub(super) fn state(folder: &Path) -> Vec<u8> {
    if !words::expected() && !list::has_external() {
        return Vec::new();
    }
    state_with(folder)
}

/// The same in a run with them.
fn state_with(folder: &Path) -> Vec<u8> {
    let mut all = blake3::Hasher::new();
    for source in larp_shader::sources() {
        all.update(source.as_bytes());
    }
    list::feed(&mut |bytes| {
        all.update(bytes);
    });
    for switch in larp_shader::SWITCHES.iter().chain(&[SWITCH]) {
        all.update(switch.as_bytes()).update(std::env::var(switch).unwrap_or_default().as_bytes());
    }
    // (The rules for single programs are not among the translator's sources: each program's are asked for by its code.)
    let met = std::fs::read_dir(folder.join(FOLDER)).into_iter().flatten().flatten().filter_map(|f| {
        let key = of_file(f.file_name().to_str()?)?;
        Some((key, emit::rules_for(&std::fs::read(f.path()).ok()?)))
    });
    let mut met: Vec<(Key, [u8; 32])> = met.collect();
    met.sort_unstable();
    for ((hash, stage), rules) in met {
        let refused = folder.join(FOLDER).join(file(hash, stage)).with_extension("refused").exists();
        all.update(&hash.to_le_bytes()).update(name(stage).as_bytes()).update(&rules).update(&[u8::from(refused)]);
    }
    all.finalize().as_bytes().to_vec()
}

fn file(hash: u64, stage: Stage) -> String {
    format!("{hash:016x}.{}.bin", name(stage))
}

fn of_file(name: &str) -> Option<Key> {
    let (hash, stage) = name.strip_suffix(".bin")?.split_once('.')?;
    let stage = [Stage::Vertex, Stage::Pixel, Stage::Compute, Stage::Mesh].into_iter().find(|&s| self::name(s) == stage)?;
    Some((u64::from_str_radix(hash, 16).ok()?, stage))
}

impl Fidelity {
    fn new(folder: Option<PathBuf>, wants: Wants) -> Fidelity {
        Fidelity { wants, folder, books: Mutex::default(), work: Condvar::new(), told: Condvar::new() }
    }

    /// One that has this program and keeps nothing, for tests of what is made with it.
    #[cfg(test)]
    pub(super) fn having(hash: u64, stage: Stage, ours: Ours) -> Fidelity {
        let all = Self::new(None, Box::new(move |h, s| (h, s) == (hash, stage)));
        lock(&all.books).known.insert((hash, stage), Known::Settled(Some((ours.clone(), Some(ours)))));
        all
    }

    /// Asks for those kept in the folder. (A file whose bytes are not what its name says is of no use.)
    fn met_before(&self) {
        let Some(files) = self.folder.as_deref().and_then(|f| std::fs::read_dir(f).ok()) else { return };
        for f in files.flatten() {
            let Some((hash, stage)) = f.file_name().to_str().and_then(of_file).filter(|&(hash, stage)| (self.wants)(hash, stage)) else { continue };
            match std::fs::read(f.path()) {
                Ok(code) if created::hash(&code) == hash => drop(self.ask(hash, stage, code.into())),
                _ => drop(std::fs::remove_file(f.path())),
            }
        }
    }

    fn ask(&self, hash: u64, stage: Stage, code: Arc<[u8]>) -> bool {
        let mut books = lock(&self.books);
        if books.known.contains_key(&(hash, stage)) {
            return false;
        }
        books.known.insert((hash, stage), Known::Asked(code));
        books.queue.push_back((hash, stage));
        drop(books);
        self.work.notify_one();
        true
    }

    /// The engine makes a pipeline with this program; `code`: the program as it has it.
    pub(super) fn meet(&self, hash: u64, stage: Stage, code: &[u8]) {
        if !(self.wants)(hash, stage) {
            return;
        }
        if lock(&self.books).known.contains_key(&(hash, stage)) || !self.ask(hash, stage, code.into()) {
            return;
        }
        let Some(folder) = &self.folder else { return };
        // (First under another name: a file cut short would have to be found out.)
        let (path, first) = (folder.join(file(hash, stage)), folder.join(format!("{hash:016x}.new")));
        let written = std::fs::create_dir_all(folder).and_then(|()| std::fs::write(&first, code)).and_then(|()| std::fs::rename(&first, &path));
        if let Err(e) = written {
            tracing::debug!("PC renderer: {}: {e}; the next start meets it anew", path.display());
        }
    }

    /// Whether a program is to be ours and is not there yet: whoever has time asks again later.
    pub(super) fn awaits(&self, hash: u64, stage: Stage) -> bool {
        let stage = if stage == Stage::Quad { Stage::Pixel } else { stage };
        if !(self.wants)(hash, stage) {
            return false;
        }
        let books = lock(&self.books);
        let asked = |key: &Key| matches!(books.known.get(key), Some(Known::Asked(_)));
        let others = match list::together(hash, stage) {
            Some((n, _)) if books.groups.get(&n) == Some(&false) => return false,
            Some((_, group)) => group,
            None => &[],
        };
        !matches!(books.known.get(&(hash, stage)), Some(Known::Settled(_))) || others.iter().any(asked)
    }

    /// Waits for one that is being translated, until `until` at the most.
    fn wait<'a>(&'a self, mut books: MutexGuard<'a, Books>, key: Key, until: Instant) -> MutexGuard<'a, Books> {
        let waits = |b: &mut Books| matches!(b.known.get(&key), Some(Known::Asked(_)));
        if waits(&mut books) {
            // (Before all the others, if it is not begun yet.)
            if let Some(at) = books.queue.iter().position(|k| *k == key) {
                books.queue.remove(at);
                books.queue.push_front(key);
            }
            books = self.told.wait_timeout_while(books, until.saturating_duration_since(Instant::now()), waits).unwrap_or_else(PoisonError::into_inner).0;
            if waits(&mut books) {
                tracing::warn!("PC renderer: {} program {:016x} is not translated after {:.0} s; the pack's is used", name(key.1), key.0, PATIENCE.as_secs_f64());
            }
        }
        books
    }

    /// Whether a group is ours. Whoever asks first decides it for the rest of the run: by then most of them are met, and one that is met later and does
    /// not come is not to be expected (what each needs is in the program, and the next start knows it).
    fn group<'a>(&'a self, mut books: MutexGuard<'a, Books>, (n, group): (usize, &[Key]), until: Instant) -> (MutexGuard<'a, Books>, bool) {
        if !books.groups.contains_key(&n) {
            for &key in group {
                books = self.wait(books, key, until);
            }
        }
        if let Some(&ours) = books.groups.get(&n) {
            return (books, ours);
        }
        let not = group.iter().find(|key| !(self.wants)(key.0, key.1) || matches!(books.known.get(key), Some(Known::Asked(_) | Known::Settled(None))));
        if let Some((hash, _)) = not {
            tracing::warn!("PC renderer: {hash:016x} stays the pack's, and so do the {} programs it works with", group.len() - 1);
        }
        books.groups.insert(n, not.is_none());
        (books, not.is_none())
    }

    /// Ours in the place of a program. None: it is the pack's. Waits for one that is being translated; one that was never met is not waited for.
    pub(super) fn program(&self, hash: u64, stage: Stage) -> Option<Ours> {
        let of = if stage == Stage::Quad { Stage::Pixel } else { stage };
        let (mut books, until) = (lock(&self.books), Instant::now() + PATIENCE);
        if let Some(group) = list::together(hash, of).filter(|_| books.known.contains_key(&(hash, of))) {
            let ours;
            (books, ours) = self.group(books, group, until);
            if !ours {
                return None;
            }
        }
        books = self.wait(books, (hash, of), until);
        match books.known.get(&(hash, of)) {
            Some(Known::Settled(Some((ours, quad)))) => if stage == Stage::Quad { quad.clone() } else { Some(ours.clone()) },
            _ => None,
        }
    }

    /// The card took no pipeline with a program of ours, and one with the pack's. It is the pack's from now on, and in later runs.
    pub(super) fn refused(&self, hash: u64, stage: Stage) {
        let of = if stage == Stage::Quad { Stage::Pixel } else { stage };
        let mut books = lock(&self.books);
        match books.known.get_mut(&(hash, of)) {
            Some(Known::Settled(made)) if made.is_some() => *made = None,
            _ => return,
        }
        drop(books);
        // (What the next run would have of it has another name then, which it looks for first.)
        if let Some(made) = self.folder.as_ref().map(|f| f.join(file(hash, of)).with_extension("made"))
            && let Err(e) = std::fs::rename(&made, made.with_extension("refused"))
        {
            tracing::debug!("PC renderer: {}: {e}; the next start tries it again", made.display());
        }
    }

    /// Waits until everything met so far is translated, or for as long as `most`.
    pub(super) fn settle(&self, most: Duration) {
        let books = lock(&self.books);
        drop(self.told.wait_timeout_while(books, most, |b| !b.queue.is_empty() || b.at_work > 0));
    }

    /// The work of a thread: one program, or a short wait for one.
    fn work_on_one(&self) {
        let books = lock(&self.books);
        // (Not for ever: a thread ends when nobody else has this any more.)
        let mut books = self.work.wait_timeout_while(books, Duration::from_secs(1), |b| b.queue.is_empty()).unwrap_or_else(PoisonError::into_inner).0;
        let Some((hash, stage)) = books.queue.pop_front() else { return };
        let Some(Known::Asked(code)) = books.known.get(&(hash, stage)) else { return };
        let code = code.clone();
        books.at_work += 1;
        drop(books);
        let began = Instant::now();
        let made = catch_unwind(AssertUnwindSafe(|| self.made(hash, stage, &code))).unwrap_or_else(|_| Err("the translator gave up".to_owned()));
        let made = match made {
            Ok(made) => {
                tracing::debug!("PC renderer: {} program {hash:016x} is Fidelity's ({:.0} ms)", name(stage), began.elapsed().as_secs_f64() * 1000.0);
                Some(made)
            }
            Err(why) => {
                tracing::warn!("PC renderer: {} program {hash:016x} stays the pack's: {why}", name(stage));
                None
            }
        };
        let mut books = lock(&self.books);
        books.at_work -= 1;
        if made.is_none() && list::together(hash, stage).is_some_and(|(n, _)| books.groups.get(&n) == Some(&true)) {
            tracing::warn!("PC renderer: {hash:016x} works with programs that are Fidelity's already; from the next start on they stay the pack's too");
        }
        books.known.insert((hash, stage), Known::Settled(made));
        drop(books);
        self.told.notify_all();
    }

    /// Ours as an earlier run made it, or made now and kept.
    fn made(&self, hash: u64, stage: Stage, code: &[u8]) -> Result<(Ours, Option<Ours>), String> {
        let Some(file) = self.folder.as_ref().map(|f| f.join(file(hash, stage)).with_extension("made")) else {
            let made = made_of(hash, stage, code)?;
            return host::takes(stage, &made.0).map(|()| made);
        };
        let key = kept::key(hash, stage, code);
        if kept::is_of(&file.with_extension("refused"), &key) {
            return Err("the card took no pipeline with Fidelity's in an earlier run".to_owned());
        }
        if let Some(made) = kept::read(&file, stage, &key) {
            return Ok(made);
        }
        let made = made_of(hash, stage, code)?;
        host::takes(stage, &made.0)?;
        if let Err(e) = std::fs::create_dir_all(file.parent().unwrap_or(&file)).and_then(|()| kept::write(&file, &key, &made)) {
            tracing::debug!("PC renderer: {}: {e}; the next start makes it anew", file.display());
        }
        Ok(made)
    }

    /// How many are ours, and how many of those that were to be are the pack's, in words.
    pub(super) fn line(&self) -> String {
        let books = lock(&self.books);
        let given_up = |&(hash, stage): &Key| list::together(hash, stage).is_some_and(|(n, _)| books.groups.get(&n) == Some(&false));
        let settled: Vec<bool> = books.known.iter().filter_map(|(key, k)| if let Known::Settled(made) = k { Some(made.is_some() && !given_up(key)) } else { None }).collect();
        let ours = settled.iter().filter(|ours| **ours).count();
        let others = settled.len() - ours;
        format!("{ours} programs are Fidelity's, {others} more could not be, {} are being translated", books.known.len() - ours - others)
    }
}

/// Our program for the game's own in `container`, and for a pixel program its form with the quad mask.
fn made_of(hash: u64, stage: Stage, container: &[u8]) -> Result<(Ours, Option<Ours>), String> {
    if let Some(written) = list::written(hash, stage) {
        let mut bindings = written::bindings(container, written)?;
        bindings::say(&mut bindings, hash, true);
        fits(&bindings, stage)?;
        // (There is no form with the quad mask: the few draws that want one have the pack's.)
        return Ok((Ours { code: Code::made(written.code), bindings: bindings.into() }, None));
    }
    let ours = |host: emit::HostShader| -> Result<Ours, String> {
        let mut bindings = bindings::of(&host, None)?;
        bindings::say(&mut bindings, hash, false);
        fits(&bindings, stage)?;
        Ok(Ours { code: Code::made(host.dxil), bindings: bindings.into() })
    };
    let whole = ours(emit::translate(container).map_err(|e| e.to_string())?)?;
    let quad = if stage == Stage::Pixel { Some(ours(emit::translate_quad_masked(container).map_err(|e| e.to_string())?)?) } else { None };
    Ok((whole, quad))
}

fn fits(bindings: &Bindings, stage: Stage) -> Result<(), String> {
    if bindings.stage == stage { Ok(()) } else { Err(format!("a {} program where a {} program is wanted", name(bindings.stage), name(stage))) }
}

#[cfg(test)]
mod tests {
    use super::super::desc::Pipeline;
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join("hustler_pc_render_test").join(format!("fidelity-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        folder
    }

    #[test]
    fn a_switch_leaves_programs_to_the_pack() {
        assert_eq!(left_out(None), Some(HashSet::new()));
        assert_eq!(left_out(Some(" 0 ")), None);
        assert_eq!(left_out(Some("00000000000000ff, 9a33a94e28209a2f")), Some(HashSet::from([0xff, 0x9a33_a94e_2820_9a2f])));
        assert_eq!(left_out(Some("1")), Some(HashSet::from([1])));
    }

    #[test]
    fn the_name_of_a_kept_program_says_which_it_is() {
        for stage in [Stage::Vertex, Stage::Pixel, Stage::Compute, Stage::Mesh] {
            assert_eq!(of_file(&file(0x12ab, stage)), Some((0x12ab, stage)));
        }
        assert_eq!(of_file("00000000000012ab.new"), None);
        assert_eq!(of_file("00000000000012ab.quad mask pixel.bin"), None);
    }

    /// A program that was met is asked for once, kept, and asked for again in the next run; one that does not translate stays the pack's.
    #[test]
    fn what_was_met_is_known_in_the_next_run() {
        let folder = folder("met");
        let code = b"no container".to_vec();
        let hash = created::hash(&code);
        let wants = move || -> Wants { Box::new(move |h, s| (h, s) == (hash, Stage::Compute)) };
        let first = Fidelity::new(Some(folder.clone()), wants());
        first.met_before();
        assert!(first.awaits(hash, Stage::Compute) && !first.awaits(hash, Stage::Pixel) && !first.awaits(7, Stage::Compute));
        // (Never met: nothing to wait for.)
        assert!(first.program(hash, Stage::Compute).is_none());
        first.meet(7, Stage::Compute, &code);
        first.meet(hash, Stage::Compute, &code);
        first.meet(hash, Stage::Compute, &code);
        assert_eq!(lock(&first.books).queue, [(hash, Stage::Compute)]);
        first.work_on_one();
        first.settle(Duration::from_secs(9));
        assert!(!first.awaits(hash, Stage::Compute) && first.program(hash, Stage::Compute).is_none());
        assert!(first.line().starts_with("0 programs are Fidelity's, 1 more"), "{}", first.line());

        std::fs::write(folder.join(file(hash, Stage::Compute)).with_file_name(file(hash ^ 1, Stage::Compute)), b"another").unwrap();
        let second = Fidelity::new(Some(folder.clone()), Box::new(|_, _| true));
        second.met_before();
        assert_eq!(lock(&second.books).queue, [(hash, Stage::Compute)]);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1, "what is not what its name says goes");
        let none = Fidelity::new(Some(folder.clone()), Box::new(|_, _| false));
        none.met_before();
        assert!(lock(&none.books).queue.is_empty());
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// Who draws with a program while it is translated has it as soon as it is there, and it goes before the others.
    #[test]
    fn a_draw_waits_for_its_program() {
        let all = Arc::new(Fidelity::new(None, Box::new(|_, _| true)));
        all.meet(1, Stage::Pixel, b"one");
        all.meet(2, Stage::Pixel, b"two");
        let waits = {
            let all = all.clone();
            std::thread::spawn(move || all.program(2, Stage::Quad).is_none())
        };
        while lock(&all.books).queue.front() != Some(&(2, Stage::Pixel)) {
            std::thread::sleep(Duration::from_millis(1));
        }
        all.work_on_one();
        assert!(waits.join().unwrap());
        assert!(all.awaits(1, Stage::Pixel) && !all.awaits(2, Stage::Pixel));
    }

    /// Programs that work together are ours together or not at all, whichever is asked for first.
    #[test]
    fn programs_that_work_together_are_ours_together_or_not_at_all() {
        let (counts, lists) = ((0x6735_3810_417f_6c19, Stage::Compute), (0x4e9b_58cc_637d_9272, Stage::Compute));
        let ours = made_of(1, Stage::Compute, &synthetic::container(&[0xbf81_0000], 1, 0, [8, 8, 1])).unwrap();
        let there = || Known::Settled(Some(ours.clone()));
        let with = |known: Vec<(Key, Known)>, but: u64| {
            let all = Fidelity::new(None, Box::new(move |hash, stage| hash != but && list::has(hash, stage)));
            lock(&all.books).known.extend(known);
            all
        };
        let has = |all: &Fidelity, (hash, stage): Key| all.program(hash, stage).is_some();

        let both = with(vec![(counts, there()), (lists, there())], 0);
        assert!(!both.awaits(counts.0, counts.1) && has(&both, counts) && has(&both, lists));
        assert!(both.line().starts_with("2 programs are Fidelity's, 0 more"), "{}", both.line());

        for (first, second) in [(counts, lists), (lists, counts)] {
            let one = with(vec![(counts, Known::Settled(None)), (lists, there())], 0);
            assert!(!has(&one, first) && !has(&one, second) && !one.awaits(first.0, first.1));
            assert!(one.line().starts_with("0 programs are Fidelity's, 2 more"), "{}", one.line());
        }
        // The switch leaves one of them to the pack.
        let switched = with(vec![(counts, there())], lists.0);
        assert!(!has(&switched, counts));
        // One that is translated yet is waited for by whoever has time. One that was not met is not, and what it becomes later changes nothing any more.
        let asked = with(vec![(counts, there()), (lists, Known::Asked(b"".as_slice().into()))], 0);
        assert!(asked.awaits(counts.0, counts.1));
        let late = with(vec![(counts, there())], 0);
        assert!(!late.awaits(counts.0, counts.1) && has(&late, counts) && !has(&late, lists));
        lock(&late.books).known.insert(lists, Known::Settled(None));
        assert!(has(&late, counts) && !has(&late, lists));
        // Others go on as they were.
        let alone = with(vec![(counts, Known::Settled(None)), ((0x34fb_51b8_a031_2e82, Stage::Compute), there())], 0);
        assert!(has(&alone, (0x34fb_51b8_a031_2e82, Stage::Compute)));
    }

    /// A pixel program with a sample that not every pixel of four takes: the four go there together, in both of its forms.
    #[test]
    fn a_sample_that_some_pixels_of_four_take_is_made_with_all_four() {
        let code = synthetic::left_pixels_of_each_four();
        emit::quad_branches_taken();
        let (whole, quad) = made_of(1, Stage::Pixel, &code).unwrap();
        assert_eq!(emit::quad_branches_taken(), 2);
        let quad = quad.unwrap();
        assert!(whole.bindings.by_words && whole.bindings.stage == Stage::Pixel && whole.bindings.static_samplers.len() == 1);
        assert!(quad.bindings.words.iter().any(|w| w.1 == super::super::plan::Source::QuadMask));
    }

    /// A run without Ray Reconstruction has none of it: the pack is as it was, and so is the name of what was finished.
    #[test]
    fn without_ray_reconstruction_there_is_nothing_of_it() {
        let folder = folder("without");
        assert!(!words::expected() && start(Some(&folder)).is_none() && state(&folder).is_empty());
        assert!(super::super::pack::tests::pack("without", &[]).with_fidelity(Some(&folder)).fidelity().is_none() && !folder.exists());
    }

    /// A program that is to be ours, from the engine's hands to a pipeline's: translated, bound, and in its place.
    #[test]
    fn a_program_of_ours_is_translated() {
        // (s_endpgm: it does nothing, but it does that on the card.)
        let code = synthetic::container(&[0xbf81_0000], 1, 0, [8, 8, 1]);
        let hash = created::hash(&code);
        let folder = folder("ours");
        let pack = super::super::pack::tests::pack("ours", &[]).with(Fidelity::new(Some(folder.join(FOLDER)), Box::new(|_, _| true)));
        let of = Pipeline { compute: Some(hash), mesh: None, vertex: None, pixel: None, graphics: None };
        assert!(pack.awaits(&of) && pack.program(hash, Stage::Compute).is_err());
        let all = pack.fidelity().unwrap();
        all.meet(hash, Stage::Compute, &code);
        all.work_on_one();
        let p = pack.program(hash, Stage::Compute).unwrap();
        assert!(p.fidelity && p.code.starts_with(b"DXBC") && !pack.awaits(&of));
        assert_eq!((p.bindings.stage, p.bindings.by_words), (Stage::Compute, true));
        assert!(pack.finished(hash, Stage::Compute).is_err());
        // The same program gives the same code each time: what the driver made of it is found again.
        let again = made_of(hash, Stage::Compute, &code).unwrap().0;
        assert_eq!(*again.code, *p.code);
        // It was kept, and is what the next run finds.
        let kept = kept::read(&folder.join(FOLDER).join(file(hash, Stage::Compute)).with_extension("made"), Stage::Compute, &kept::key(hash, Stage::Compute, &code)).unwrap().0;
        assert!(*kept.code == *p.code && kept.bindings == p.bindings);
        assert_eq!(state_with(&folder), state_with(&folder));
        // The card takes no pipeline with it: it is not ours any more, in the next run either.
        let before = state_with(&folder);
        (0..2).for_each(|_| all.refused(hash, Stage::Compute));
        assert!(pack.program(hash, Stage::Compute).is_err() && !pack.awaits(&of) && state_with(&folder) != before);
        let next = Fidelity::new(Some(folder.join(FOLDER)), Box::new(|_, _| true));
        next.met_before();
        next.work_on_one();
        assert!(next.program(hash, Stage::Compute).is_none() && !next.awaits(hash, Stage::Compute));
        let _ = std::fs::remove_dir_all(&folder);
    }
}
