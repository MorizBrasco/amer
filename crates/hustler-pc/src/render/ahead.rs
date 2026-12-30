//! Pipelines made before they are drawn with (`docs/PC_RENDER.md`, "Pipelines before play").
//!
//! The engine creates every pipeline it has while it starts, some 84,000, and draws with a few thousand of them. Which, it says when it
//! draws; then it is late, because a first compile takes a fifth of a second and more. So what is drawn with is written down
//! ([`Drawn`]), and the next start makes that at once, as much of it as may stay ([`super::pipelines::KEPT`]), what was drawn with last first.
//! The rest is a step of its own ([`super::prepare`]), as other games of the PC have it: everything is compiled once and kept on disk
//! ([`super::compiled`]), and from there a pipeline takes some thousandths of a second.
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::hash::Hasher;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use super::compiled::{NAMELESS, Name, name};
use super::created;
use super::desc::Pipeline;
use super::fast::Sum;
use super::pipelines::key;

const FILE: &str = "drawn.bin";
/// In front of the file. Behind it each pipeline: the length of the engine's description (u32), whether it was drawn with the quad mask
/// (u32), a sum of the description (u64), and the description ([`created`]). Between them, in the same form, lists of what was drawn with in the
/// minutes before ([`USED`]).
const TAG: &[u8; 8] = b"HPCDRAW1";
const BEFORE: usize = 16;
/// Where others say whether with the quad mask: this is a list of names, behind [`NAMES`].
const USED: u32 = 2;
/// (No description begins like this: a version of this program that knows no such lists passes over them.)
const NAMES: [u8; 16] = [0xff; 16];
/// With more than this of lists in it the file is written anew at a start: in the order they say, without them.
const LISTS: usize = 256 << 10;

/// A pipeline, and whether in the form that leaves out pixels of each four.
pub(crate) type Wanted = (Pipeline, bool);

/// What a pipeline is called: by all its description says.
pub(super) fn name_of(of: &Pipeline, quad: bool) -> Name {
    name(NAMELESS, &key(of, quad))
}

fn sum(words: &[u8]) -> u64 {
    let mut s = Sum::default();
    s.write(words);
    s.finish()
}

/// What was ever drawn with, in a file.
pub(crate) struct Drawn {
    /// The file, written at its end, and the names of what stands in it. (By what the descriptions say: their bytes differ from run to run.)
    known: Mutex<(File, HashSet<Name>)>,
}

/// What a file says: its pipelines as they were met, with the engine's words for each; how many of them stand before each list of names, and which
/// that names; and how much of the file is whole.
#[derive(Default)]
struct Said<'a> {
    met: Vec<(Wanted, &'a [u8])>,
    lists: Vec<(usize, Vec<usize>)>,
    names: HashMap<Name, usize>,
    whole: usize,
}

impl<'a> Said<'a> {
    fn of(have: &'a [u8]) -> Said<'a> {
        let mut said = Said::default();
        let Some(mut rest) = have.strip_prefix(TAG) else { return said };
        // (The last one may have been cut short: it is written again when it is drawn with.)
        while let Some((words, kind)) = one(rest) {
            rest = &rest[BEFORE + words.len()..];
            if let Some(names) = words.strip_prefix(&NAMES).filter(|_| kind == USED) {
                let known = |n: &[u8]| said.names.get(&Name::from_le_bytes(n.try_into().expect("sixteen bytes"))).copied();
                said.lists.push((said.met.len(), names.as_chunks::<16>().0.iter().filter_map(|n| known(n)).collect()));
            } else if let Ok(of) = created::pipeline(words) {
                let quad = kind != 0;
                said.names.entry(name_of(&of, quad)).or_insert_with(|| {
                    said.met.push(((of, quad), words));
                    said.met.len() - 1
                });
            }
        }
        said.whole = have.len() - rest.len();
        said
    }

    /// The numbers of the pipelines, first what the next run is likely to want: what was drawn with last, which the last list says, and what was met
    /// after it; then what the lists before that say, the later first; and the rest as it was met.
    fn by_use(&self) -> Vec<usize> {
        let all = self.met.len();
        let mut seen = vec![false; all];
        let after = self.lists.last().map_or(all, |l| l.0);
        let listed = self.lists.iter().rev().enumerate().flat_map(|(i, l)| l.1.iter().copied().chain(if i == 0 { after..all } else { 0..0 }));
        listed.chain(0..all).filter(|&i| !std::mem::replace(&mut seen[i], true)).collect()
    }
}

fn record(words: &[u8], kind: u32) -> Vec<u8> {
    let mut record = Vec::with_capacity(BEFORE + words.len());
    record.extend((words.len() as u32).to_le_bytes());
    record.extend(kind.to_le_bytes());
    record.extend(sum(words).to_le_bytes());
    record.extend(words);
    record
}

/// Puts another file in the place of one, or leaves that.
fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let beside = path.with_extension("new");
    let mut file = File::create(&beside)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&beside, path)
}

impl Drawn {
    /// The list of a folder, and what stands in it: first what this run is likely to draw with.
    pub(crate) fn open(folder: &Path) -> Result<(Drawn, Vec<Wanted>), String> {
        let path = folder.join(FILE);
        let of = |e: std::io::Error| format!("{}: {e}", path.display());
        std::fs::create_dir_all(folder).map_err(of)?;
        let mut file = OpenOptions::new().write(true).create(true).truncate(false).open(&path).map_err(of)?;
        let have = std::fs::read(&path).map_err(of)?;
        let said = Said::of(&have);
        let order = said.by_use();
        let mut whole = said.whole;
        if said.lists.iter().map(|l| 16 * l.1.len()).sum::<usize>() > LISTS {
            let anew = order.iter().fold(TAG.to_vec(), |all, &i| [all, record(said.met[i].1, u32::from(said.met[i].0.1))].concat());
            drop(file);
            match replace(&path, &anew) {
                Ok(()) => whole = anew.len(),
                Err(why) => tracing::warn!("PC renderer: {}: {why}; it stays as it is", path.display()),
            }
            file = OpenOptions::new().write(true).open(&path).map_err(of)?;
        }
        file.set_len(whole as u64).and_then(|()| file.seek(SeekFrom::End(0))).map_err(of)?;
        if whole == 0 {
            file.write_all(TAG).map_err(of)?;
        }
        let known = said.names.keys().copied().collect();
        Ok((Drawn { known: Mutex::new((file, known)) }, order.iter().map(|&i| said.met[i].0.clone()).collect()))
    }

    /// Something is drawn with a pipeline. `words`: how the engine described it.
    pub(crate) fn note(&self, of: &Pipeline, quad: bool, words: &[u8]) {
        let name = name_of(of, quad);
        let mut k = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        let (file, known) = &mut *k;
        if !known.insert(name) {
            return;
        }
        // (Not written: the next run meets it anew.)
        let _ = file.write_all(&record(words, u32::from(quad)));
    }

    /// These were drawn with in the last minutes, the latest first: the next start makes them before others.
    pub(crate) fn lately(&self, names: &[Name]) {
        if !names.is_empty() {
            let words: Vec<u8> = NAMES.into_iter().chain(names.iter().flat_map(|n| n.to_le_bytes())).collect();
            let _ = self.known.lock().unwrap_or_else(PoisonError::into_inner).0.write_all(&record(&words, USED));
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.known.lock().unwrap_or_else(PoisonError::into_inner).1.len()
    }
}

/// The description or list the bytes begin with, if it is whole, and what stands beside its length.
fn one(rest: &[u8]) -> Option<(&[u8], u32)> {
    let word = |at: usize| Some(u32::from_le_bytes(rest.get(at..at + 4)?.try_into().ok()?));
    let words = rest.get(BEFORE..BEFORE.checked_add(word(0)? as usize)?)?;
    let want = u64::from_le_bytes(rest[8..BEFORE].try_into().ok()?);
    (sum(words) == want).then_some((words, word(4)?))
}

type Kind = (bool, bool, Vec<i32>, i32);

/// What a pipeline's draws are like: a mesh program or not, a pixel program or not, and the formats they draw into. What fades in and out
/// (the engine does that by the quad mask) goes by this: the world's own passes, not shadows, light or the screen's.
fn kind(p: &Pipeline) -> Option<Kind> {
    let g = p.graphics.as_ref()?;
    let targets = g.targets.RTFormats.iter().take(g.targets.NumRenderTargets as usize).map(|f| f.0).collect();
    Some((p.mesh.is_some(), p.pixel.is_some(), targets, g.depth_format.0))
}

/// The kinds something was drawn of with the quad mask.
fn fading<'a>(drawn: impl IntoIterator<Item = &'a Wanted>) -> BTreeSet<Kind> {
    drawn.into_iter().filter(|(_, quad)| *quad).filter_map(|(p, _)| kind(p)).collect()
}

/// A name for the kinds this PC was seen to fade ([`fading`]), by which [`in_order`] adds forms with the quad mask for all of a kind: another name when
/// the game faded something of a new kind, and the same one however much else was drawn with. Only reads the list.
pub(super) fn fading_in(folder: &Path) -> Name {
    let have = std::fs::read(folder.join(FILE)).unwrap_or_default();
    fading(Said::of(&have).met.iter().map(|(of, _)| of)).iter().fold(NAMELESS, |all, (mesh, pixel, targets, depth)| {
        let words = [i32::from(*mesh), i32::from(*pixel), targets.len() as i32].into_iter().chain(targets.iter().copied()).chain([*depth]);
        name(all, &words.flat_map(i32::to_le_bytes).collect::<Vec<u8>>())
    })
}

/// The pipelines of `all` and `drawn`, those that the game will most likely want first, each with a number for that: what was drawn with (0), what is
/// made of programs something was drawn with, what has one of them, the rest; then, with the quad mask, all of a kind that something was drawn with so.
pub(super) fn in_order(all: Vec<Pipeline>, drawn: Vec<Wanted>) -> Vec<(u8, Wanted)> {
    let programs = |p: &Pipeline| [p.compute, p.mesh, p.vertex, p.pixel].into_iter().flatten().collect::<Vec<u64>>();
    let seen: HashSet<u64> = drawn.iter().flat_map(|(p, _)| programs(p)).collect();
    let mut known: HashSet<Name> = drawn.iter().map(|(p, quad)| name_of(p, *quad)).collect();
    let mut rest: Vec<(u8, Pipeline)> = all
        .into_iter()
        .filter(|p| known.insert(name_of(p, false)))
        .map(|p| {
            let of = programs(&p);
            let among = of.iter().filter(|h| seen.contains(h)).count();
            (if among == of.len() { 1 } else if among > 0 { 2 } else { 3 }, p)
        })
        .collect();
    rest.sort_by_key(|r| r.0);
    let fading = fading(&drawn);
    let whole = drawn.iter().filter(|(_, quad)| !quad).map(|(p, _)| p).chain(rest.iter().map(|(_, p)| p));
    let fades = whole.filter(|p| kind(p).is_some_and(|k| fading.contains(&k)) && known.insert(name_of(p, true)));
    let masked: Vec<_> = fades.map(|p| (4, (p.clone(), true))).collect();
    drawn.into_iter().map(|of| (0, of)).chain(rest.into_iter().map(|(when, p)| (when, (p, false)))).chain(masked).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::compiled::tests::folder;
    use crate::render::pipelines::{KEPT, Pipelines, STAYS};
    use std::time::{Duration, Instant};

    /// A compute pipeline's description, as the engine's are written down; and one of a vertex and a pixel program.
    fn compute(hash: u64) -> Vec<u8> {
        let mut words = vec![1, 5];
        words.extend(hash.to_le_bytes());
        words.push(0);
        words
    }
    fn pair(vertex: u64, pixel: u64) -> Vec<u8> {
        let mut words = vec![2, 0];
        words.extend(vertex.to_le_bytes());
        words.push(1);
        words.extend(pixel.to_le_bytes());
        words.push(1);
        words
    }
    fn of(words: &[u8]) -> Pipeline {
        created::pipeline(words).expect("a description")
    }
    fn hashes(all: &[Wanted]) -> Vec<(u64, u64, bool)> {
        all.iter().map(|(p, quad)| (p.compute.or(p.vertex).unwrap(), p.pixel.unwrap_or(0), *quad)).collect()
    }

    /// What this process has in ordinary memory and on the card, in MiB.
    fn memory(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> (f64, f64) {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory4};
        use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
        use windows::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: plain queries.
        unsafe {
            let mut of = PROCESS_MEMORY_COUNTERS_EX::default();
            let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut of).cast::<PROCESS_MEMORY_COUNTERS>(), size).expect("this process' memory");
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("DXGI");
            let adapter: IDXGIAdapter3 = factory.EnumAdapterByLuid(device.GetAdapterLuid()).expect("the card");
            let mut card = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut card).expect("the card's memory");
            (of.PrivateUsage as f64 / f64::from(1 << 20), card.CurrentUsage as f64 / f64::from(1 << 20))
        }
    }

    /// The pipelines, and what a run drew with. `HUSTLER_TEST_KEPT`: the folder of a run's kept pipelines. Only the list of what it drew with is read
    /// there. The compiled ones are the tests' own, in a folder that stays: a process with another build of Direct3D than the game's would empty the
    /// game's ([`super::super::compiled`]). The first run compiles them, the next has them from disk.
    fn of_a_run(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> (Pipelines, Vec<Wanted>) {
        let of_run = std::path::PathBuf::from(std::env::var("HUSTLER_TEST_KEPT").unwrap_or_else(|_| r"WORK\Larp\cache-h5g\pipelines\pc".into()));
        let folder = std::env::temp_dir().join("hustler-kept-alive");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::copy(of_run.join(FILE), folder.join(FILE)).expect("the list of a run");
        let head = crate::render::compiled::card(device).unwrap();
        let compiled = crate::render::compiled::Compiled::open(&folder, head).unwrap();
        let (_, drawn) = Drawn::open(&folder).unwrap();
        let pack = std::sync::Arc::new(crate::render::pack::Pack::open(&crate::render::pack::tests::real()).unwrap());
        (Pipelines::with(device, pack, 8, Some(compiled)).unwrap(), drawn)
    }

    /// `HUSTLER_TEST_MOST`: so many pipelines, 500 after the other; `HUSTLER_TEST_ALIVE`: so many states stay. (See [`of_a_run`].)
    #[test]
    #[ignore = "needs the pack and the list a run of the game kept"]
    fn what_a_pipeline_costs_that_is_kept_alive() {
        let number = |name: &str, or: usize| std::env::var(name).map_or(or, |v| v.parse().expect("a number"));
        let gpu = crate::render::testgpu::Gpu::get().expect("a card");
        let (pipelines, drawn) = of_a_run(&gpu.device);
        let pipelines = pipelines.at_most(number("HUSTLER_TEST_ALIVE", KEPT));
        let before = memory(&gpu.device);
        println!("{} drawn with, {} may stay; before: {:.0} MiB of ordinary memory, {:.0} on the card", drawn.len(), pipelines.most(), before.0, before.1);
        let mut count = 0;
        for some in drawn[..drawn.len().min(number("HUSTLER_TEST_MOST", 500))].chunks(500) {
            let began = Instant::now();
            let made: Vec<_> = some.iter().map(|(p, quad)| pipelines.get(p, *quad)).collect();
            made.iter().for_each(|m| {
                m.wait(Duration::from_secs(60));
            });
            let took = began.elapsed().as_secs_f64() * 1000.0;
            gpu.run(|list| {
                made.iter().for_each(|m| {
                    pipelines.want(m);
                    m.set(list);
                });
            });
            // (A minute without them.)
            // SAFETY: the list that had them is through.
            (0..=STAYS).for_each(|_| _ = unsafe { pipelines.turn(&|_| true) });
            count += some.len();
            let (now, s) = (memory(&gpu.device), pipelines.stats());
            let there = s.made - s.gone;
            println!(
                "{count:5} made, the last in {took:6.0} ms; {there:5} there: {:.0} MiB of ordinary memory, {:.3} for each; {:.0} on the card",
                now.0 - before.0,
                (now.0 - before.0) / there as f64,
                now.1 - before.1
            );
        }
        let s = pipelines.stats();
        println!("{} made, {} of them from disk, {} failed; {}", s.made, s.from_disk, s.failed, pipelines.kept());
        drop(pipelines);
        let after = memory(&gpu.device);
        println!("gone: {:.0} MiB of ordinary memory, {:.0} on the card", after.0 - before.0, after.1 - before.1);
    }

    /// How well [`in_order`] knows beforehand what a run will draw with: of all that was ever met (`HUSTLER_TEST_KEPT`: the folder of a run) it is told
    /// the first `HUSTLER_TEST_MET`, and has to have the others early.
    #[test]
    #[ignore = "needs the lists a run of the game kept"]
    fn what_is_drawn_with_next_stands_early_in_the_order() {
        let folder = std::path::PathBuf::from(std::env::var("HUSTLER_TEST_KEPT").unwrap_or_else(|_| r"WORK\Larp\cache-h5g\pipelines\pc".into()));
        let file = std::fs::read(folder.join(FILE)).expect("the list of a run");
        let met: Vec<Wanted> = Said::of(&file).met.into_iter().map(|(of, _)| of).collect();
        let mut all = Vec::new();
        for list in [crate::render::pack::tests::real().with_extension("pipelines"), folder.join("created.bin"), folder.join("../created-pipelines.bin")] {
            all.extend(created::pipelines(&list).unwrap_or_default());
        }
        let known = std::env::var("HUSTLER_TEST_MET").map_or(met.len() * 9 / 10, |n| n.parse().expect("a number")).min(met.len());
        let order = in_order(all, met[..known].to_vec());
        let mut kinds = [0usize; 5];
        order.iter().for_each(|(kind, _)| kinds[usize::from(*kind)] += 1);
        let at: HashMap<Name, (usize, u8)> = order.iter().enumerate().map(|(n, (kind, (p, quad)))| (name_of(p, *quad), (n, *kind))).collect();
        let (mut found, mut of_kind, mut nowhere) = (Vec::new(), [0usize; 5], 0);
        for (p, quad) in &met[known..] {
            match at.get(&name_of(p, *quad)) {
                Some(&(n, kind)) => {
                    found.push(n);
                    of_kind[usize::from(kind)] += 1;
                }
                None => nowhere += 1,
            }
        }
        found.sort_unstable();
        println!("{known} known of {}; the order has {}: {kinds:?} by kind", met.len(), order.len());
        println!("{} came later: {of_kind:?} by kind, {nowhere} not in it", met.len() - known);
        for most in [8_000, 12_000, 16_000, 24_000, 32_000, 48_000, 64_000, 100_000] {
            println!("  among the first {most:6}: {}", found.partition_point(|&n| n < most));
        }
    }

    #[test]
    fn what_was_drawn_with_is_known_the_next_time() {
        let at = folder("drawn");
        let (drawn, before) = Drawn::open(&at).expect("a list");
        assert!(before.is_empty() && drawn.len() == 0);
        for (words, quad) in [(compute(7), false), (pair(1, 2), false), (pair(1, 2), true), (compute(7), false)] {
            drawn.note(&of(&words), quad, &words);
        }
        assert_eq!(drawn.len(), 3);
        drop(drawn);
        let all = [(7, 0, false), (1, 2, false), (1, 2, true)];
        let (drawn, before) = Drawn::open(&at).expect("a list");
        assert_eq!(hashes(&before), all);
        // What is known is not written again.
        drawn.note(&of(&compute(7)), false, &compute(7));
        drop(drawn);
        let path = at.join(FILE);
        let len = std::fs::metadata(&path).unwrap().len();
        // Killed while it wrote the last one: the others stay, and what comes goes behind them.
        OpenOptions::new().write(true).open(&path).unwrap().set_len(len - 1).unwrap();
        let (drawn, before) = Drawn::open(&at).expect("a list");
        assert_eq!(hashes(&before), all[..2]);
        drawn.note(&of(&pair(1, 2)), true, &pair(1, 2));
        drop(drawn);
        assert_eq!((hashes(&Drawn::open(&at).expect("a list").1), std::fs::metadata(&path).unwrap().len()), (all.to_vec(), len));
        // Something else under its name begins anew.
        std::fs::write(&path, b"something else").unwrap();
        assert!(Drawn::open(&at).expect("a list").1.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), TAG);
        let _ = std::fs::remove_dir_all(&at);
    }

    /// A start that said "nothing is missing" looks again when the game has faded a kind of thing it never had, and only then.
    #[test]
    fn a_new_kind_that_fades_has_a_name_of_its_own() {
        let at = folder("fading");
        let nothing = fading_in(&at);
        assert!(nothing == NAMELESS && !at.join(FILE).exists(), "it only reads");
        let (drawn, _) = Drawn::open(&at).expect("a list");
        // Drawn whole, and compute: neither fades. (Nothing is drawn with a compute pipeline and the quad mask.)
        for words in [pair(1, 2), pair(3, 4), compute(7)] {
            drawn.note(&of(&words), false, &words);
        }
        assert_eq!(fading_in(&at), nothing);
        drawn.note(&of(&pair(1, 2)), true, &pair(1, 2));
        let one = fading_in(&at);
        assert_ne!(one, nothing);
        // More of the same kind, and what was drawn with lately.
        drawn.note(&of(&pair(3, 4)), true, &pair(3, 4));
        drawn.lately(&[name_of(&of(&pair(3, 4)), true)]);
        assert_eq!(fading_in(&at), one);
        // It is what the order goes by: with it there are forms with the mask for both.
        assert_eq!(in_order(vec![of(&pair(1, 2)), of(&pair(3, 4))], vec![(of(&pair(1, 2)), true)]).iter().filter(|(_, (_, quad))| *quad).count(), 2);
        // Another kind: without a pixel program.
        let mut alone = vec![1, 0];
        alone.extend(5u64.to_le_bytes());
        alone.push(1);
        let shadow = of(&alone);
        assert!(shadow.vertex == Some(5) && shadow.pixel.is_none());
        drawn.note(&shadow, true, &alone);
        assert!(![nothing, one].contains(&fading_in(&at)));
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn what_was_drawn_with_last_comes_first() {
        let at = folder("lately");
        let names = |all: &[u64]| all.iter().map(|&h| name_of(&of(&compute(h)), false)).collect::<Vec<_>>();
        let open = || {
            let (drawn, all) = Drawn::open(&at).expect("a list");
            (drawn, all.iter().map(|(p, _)| p.compute.unwrap()).collect::<Vec<_>>())
        };
        let note = |d: &Drawn, all: &[u64]| all.iter().for_each(|&h| d.note(&of(&compute(h)), false, &compute(h)));
        let (drawn, _) = open();
        note(&drawn, &[1, 2, 3, 4, 5]);
        drawn.lately(&[]);
        drawn.lately(&names(&[5, 2]));
        note(&drawn, &[6]);
        // (Nobody described 99.)
        drawn.lately(&names(&[3, 99, 6]));
        note(&drawn, &[7]);
        drop(drawn);
        let path = at.join(FILE);
        let have = std::fs::read(&path).unwrap();
        assert_eq!(open().1, [3, 6, 7, 5, 2, 1, 4]);
        assert_eq!(std::fs::read(&path).unwrap(), have, "nothing was to be done");
        // A version that knows no lists reads each record as a description, and passes over what is none.
        let (mut rest, mut kinds) = (&have[TAG.len()..], Vec::new());
        while let Some((words, kind)) = one(rest) {
            rest = &rest[BEFORE + words.len()..];
            kinds.push((kind, created::pipeline(words).is_ok()));
        }
        assert!(rest.is_empty() && kinds.iter().all(|(kind, reads)| (*kind != USED) == *reads), "{kinds:?}");
        // Too much of lists: the file is written anew in the order they say. What was met then and not drawn with since goes behind.
        let (drawn, _) = open();
        drawn.lately(&vec![names(&[3])[0]; LISTS / 16 + 1]);
        drop(drawn);
        assert!(std::fs::metadata(&path).unwrap().len() > LISTS as u64);
        let order = [3, 6, 5, 2, 1, 4, 7];
        let (drawn, all) = open();
        assert_eq!(all, order);
        assert!(std::fs::metadata(&path).unwrap().len() < 1000 && !path.with_extension("new").exists());
        note(&drawn, &[8, 3]);
        drop(drawn);
        assert_eq!(open().1, [&order[..], &[8]].concat());
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn what_is_near_to_what_was_drawn_with_is_compiled_first() {
        let all = [pair(8, 9), pair(1, 9), compute(7), pair(1, 4), pair(1, 2), pair(3, 4)].map(|w| of(&w));
        let drawn = vec![(of(&pair(1, 2)), true), (of(&pair(3, 4)), false)];
        // (In one form drawn with, in the other not yet.)
        let whole = [(1, 2, true), (3, 4, false), (1, 4, false), (1, 2, false), (1, 9, false), (8, 9, false), (7, 0, false)];
        // One faded, so all of its kind may; a compute program draws nothing.
        let masked = [(3, 4, true), (1, 4, true), (1, 9, true), (8, 9, true)];
        let came = in_order(all.to_vec(), drawn);
        assert!(came.is_sorted_by_key(|(when, _)| *when));
        let hashes = |came: Vec<(u8, Wanted)>| hashes(&came.into_iter().map(|(_, of)| of).collect::<Vec<_>>());
        assert_eq!(hashes(came), [&whole[..], &masked].concat());
        // Nothing did, or only what draws into something else.
        assert_eq!(hashes(in_order(vec![of(&pair(1, 2))], Vec::new())), [(1, 2, false)]);
        let mut other = of(&pair(3, 4));
        other.graphics.as_mut().unwrap().depth_format.0 = 20;
        assert_eq!(hashes(in_order(vec![of(&pair(1, 2))], vec![(other, true)])), [(3, 4, true), (1, 2, false)]);
    }
}
