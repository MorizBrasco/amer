// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Makes `render.pack`, the PC programs the game is drawn with, on the player's own PC and from the player's own copy of the game: nothing
//! made from the game has to come with the port. `MAKE.cmd` starts it (docs/PC_RENDER.md, "A pack from your own game").
//!
//! `make` finds the console's programs in the game's files, cuts them into parts and starts itself again as `work`, which translates them,
//! a file a part. A part that is finished stays finished: whoever closes the window goes on where they were. If `work` dies (a driver or
//! a compiler can take the process with it), its part is made again one program at a time, and the one it dies of twice is left out.

#![allow(non_upper_case_globals)]

mod fetch;

/// Windows takes the Direct3D 12 runtime beside this program (`D3D12`, which `fetch` put there) by these two, as the game does: the one of
/// Windows 10 and of Windows 11 before 24H2 does not know what the cards are asked here. (`build.rs` exports them. By HD4s0.)
#[repr(transparent)]
pub struct RuntimePath(*const u8);
// SAFETY: a constant text.
unsafe impl Sync for RuntimePath {}
#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKVersion: u32 = 620;
#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKPath: RuntimePath = RuntimePath(c".\\D3D12\\".as_ptr().cast());

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use larp_gpu::packmake;

const HELP: &str = "\
shadermaker: makes render.pack from your own copy of the game

  shadermaker make <folder of the game> <new render.pack> [<option> ...]
  shadermaker fetch <bin folder> direct3d | nvidia
                       gets files of Microsoft's or NVIDIA's from their own pages, and checks them

  --work <folder>      where it keeps the finished parts until the pack is there (beside the pack)
  --cache <folder>     the port's cache folder: what the game was seen to draw with there is used too
  --threads <n>        how many programs at a time (half of what the processor has)

A second call with the same game does only what is new.";

/// The files of the game that have programs in them.
const FILES: [&str; 2] = ["shaders.rpf", "game_scarlett_master.exe"];
/// Programs of a part.
const PART: usize = 256;
/// Pairs of a mesh and a pixel program that are drawn together and need joined halves, by their hashes: the game's files do not say which
/// programs belong together. What this PC's own list of pipelines has comes on top.
const PAIRS: &str = include_str!("pairs.txt");
/// What the programs are translated with (the settings of the port's renderer).
/// Keep `LARP_PINGPONG_EXCHANGE=0` so WaveWide local-light / night shadow shaders never drop WAR barriers.
const SETTINGS: [(&str, &str); 3] = [("LARP_MESH_EXACT", "0"), ("LARP_MESH_LS32", "all"), ("LARP_PINGPONG_EXCHANGE", "0")];
/// How Windows ends a program whose window is closed or that is stopped with Ctrl+C.
const STOPPED: i32 = 0xC000_013A_u32 as i32;

type Result<T> = std::result::Result<T, String>;
type Pairs = BTreeSet<(u64, u64)>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.first().map(String::as_str) {
        Some("make") => Job::of(&args[1..]).and_then(|job| make(&job)),
        Some("work") => Job::of(&args[1..]).and_then(|job| work(&job)),
        Some("pairs") => Job::of(&args[1..]).and_then(|job| say_pairs(&job)),
        Some("fetch") if args.len() > 2 => args[2..].iter().try_for_each(|name| fetch::fetch(Path::new(&args[1]), name)),
        // (By its end, for MAKE.cmd to ask before it fetches: 0 is there, 1 is not.)
        Some("has") if args.len() == 3 => {
            return match fetch::there(Path::new(&args[1]), &args[2]) {
                Ok(true) => ExitCode::SUCCESS,
                _ => ExitCode::FAILURE,
            };
        }
        None | Some("help" | "-h" | "--help" | "/?") => {
            println!("{HELP}");
            Ok(())
        }
        _ => Err(format!("I do not understand that.\n\n{HELP}")),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("\n{why}");
            ExitCode::FAILURE
        }
    }
}

struct Job {
    game: PathBuf,
    pack: PathBuf,
    work: PathBuf,
    cache: Option<PathBuf>,
    threads: usize,
}

impl Job {
    fn of(args: &[String]) -> Result<Job> {
        let [game, pack, options @ ..] = args else { return Err(HELP.to_owned()) };
        let pack = PathBuf::from(pack);
        let half = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2));
        let mut job = Job { game: game.into(), work: pack.with_extension("making"), pack, cache: None, threads: half };
        for option in options.chunks(2) {
            match option {
                [name, value] if name == "--work" => job.work = value.into(),
                [name, value] if name == "--cache" => job.cache = Some(value.into()),
                [name, value] if name == "--threads" => job.threads = value.parse().ok().filter(|n| (1..=256).contains(n)).ok_or("--threads: a number from 1 to 256")?,
                _ => return Err(format!("I do not understand {}.\n\n{HELP}", option.join(" "))),
            }
        }
        Ok(job)
    }

    /// The note beside the pack that says what it was made of.
    fn note(&self) -> PathBuf {
        self.pack.with_extension("pack.txt")
    }

    /// A file of what this PC's own runs brought up.
    fn seen(&self, name: &str) -> Option<Vec<u8>> {
        std::fs::read(self.cache.as_ref()?.join("pipelines").join("pc").join(name)).ok()
    }
}

fn at<E: std::fmt::Display>(path: &Path) -> impl FnOnce(E) -> String + '_ {
    move |e| format!("{}: {e}", path.display())
}

/// The console's programs in `data`, as they lie there or packed as the engine's shader files have them.
fn programs_in(data: &[u8], into: &mut BTreeMap<u64, Vec<u8>>) {
    let mut add = |one: &[u8]| {
        if one.len() > 100 && one.starts_with(b"DXBC") {
            let hash = u64::from_be_bytes(blake3::hash(one).as_bytes()[..8].try_into().expect("eight of 32 bytes"));
            into.entry(hash).or_insert_with(|| one.to_vec());
        }
    };
    for record in larp_game::sgd5::records(data) {
        if let Some(one) = record.unpack() {
            add(&one);
        }
    }
    for at in memchr::memmem::find_iter(data, b"DXBC") {
        let size = data.get(at + 24..at + 28).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
        if let Some(one) = data.get(at..at.saturating_add(size)) {
            add(one);
        }
    }
}

fn programs(job: &Job) -> Result<BTreeMap<u64, Vec<u8>>> {
    let mut all = BTreeMap::new();
    for name in FILES {
        let file = job.game.join(name);
        let before = all.len();
        programs_in(&std::fs::read(&file).map_err(at(&file))?, &mut all);
        if all.len() == before {
            return Err(format!("{}: there are no graphics programs in it. Is this the Xbox Series version of the game, and whole?", file.display()));
        }
    }
    if let Some(data) = job.seen("programs-wanted.bin") {
        programs_in(&data, &mut all);
    }
    Ok(all)
}

/// The pairs that come with this program and those of this PC's own list, where the game has both programs.
fn pairs(job: &Job, all: &BTreeMap<u64, Vec<u8>>) -> Pairs {
    let hash = |text: &str| u64::from_str_radix(text, 16).ok();
    let mut pairs: Pairs = PAIRS.lines().filter_map(|l| l.split_once(' ')).filter_map(|(mesh, pixel)| Some((hash(mesh)?, hash(pixel.trim())?))).collect();
    if let Some(list) = job.seen("created.bin") {
        match packmake::pairs(&list) {
            Ok(more) => pairs.extend(more),
            Err(why) => println!("(The list of what the game drew with is not used: {why}.)"),
        }
    }
    pairs.retain(|(mesh, pixel)| all.contains_key(mesh) && all.contains_key(pixel));
    pairs
}

/// The parts: what they are called, and the programs of each.
fn parts(all: &BTreeMap<u64, Vec<u8>>) -> Vec<(String, Vec<(u64, &[u8])>)> {
    let all: Vec<(u64, &[u8])> = all.iter().map(|(&hash, one)| (hash, &one[..])).collect();
    all.chunks(PART).enumerate().map(|(i, part)| (format!("{i:03}"), part.to_vec())).collect()
}

fn hashes(text: &str) -> HashSet<u64> {
    text.split_whitespace().filter_map(|h| u64::from_str_radix(h, 16).ok()).collect()
}

fn text_of(file: &Path) -> String {
    std::fs::read_to_string(file).unwrap_or_default()
}

/// Puts a finished file in its place, so that one with this name is always whole.
fn put(file: &Path, write: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let new = file.with_extension("new");
    write(&new)?;
    std::fs::rename(&new, file).map_err(at(file))
}

fn make(job: &Job) -> Result<()> {
    println!("Looking for the graphics programs in your copy of the game...");
    let all = programs(job)?;
    let pairs = pairs(job, &all);
    println!("  {} programs found.", all.len());
    // The same programs, made in the same way by the same translator, give the same pack.
    let settings = asked_settings(job)?;
    let mut digest = blake3::Hasher::new();
    all.keys().for_each(|hash| {
        digest.update(&hash.to_le_bytes());
    });
    let of = format!("programs {} {settings}", &digest.finalize().to_hex()[..16]);
    let with = pairs.iter().map(|(mesh, pixel)| format!("{mesh:016x} {pixel:016x}\n")).collect::<String>();
    let note = format!("{of}\n{with}");
    let (known, made) = (text_of(&job.note()), job.pack.exists());
    if made && known == note {
        println!("  The pack is there already and nothing is new.");
        return Ok(());
    }
    let same = made && known.lines().next() == Some(&of[..]);
    let work = job.work.join(&blake3::hash(of.as_bytes()).to_hex()[..16]);
    std::fs::create_dir_all(&work).map_err(at(&work))?;
    std::fs::write(work.join("pairs"), &with).map_err(at(&work))?;
    // The joined halves depend on the pairs, all else on `of`; a pack that has all else is only added to.
    let _ = std::fs::remove_file(work.join("halves.pack"));
    let wanted: Vec<String> = if same { Vec::new() } else { parts(&all).into_iter().map(|p| p.0).collect() };
    std::fs::write(work.join("parts"), wanted.join("\n")).map_err(at(&work))?;
    for name in &wanted {
        let _ = std::fs::remove_file(work.join(format!("{name}.trying")));
    }
    let _ = std::fs::remove_file(work.join("halves.trying"));
    let total = wanted.len();
    let ready = wanted.iter().filter(|name| work.join(format!("{name}.pack")).exists()).count();
    if ready > 0 {
        println!("  {ready} of {total} parts are there from before.");
    }
    drop(all);
    run(job, &work)?;

    if made && known.is_empty() {
        // (One that this program did not make: somebody may want it back.)
        let before = job.pack.with_extension("pack.before");
        if !before.exists() {
            std::fs::rename(&job.pack, &before).map_err(at(&job.pack))?;
            println!("The pack that was here is now {}.", before.display());
        }
    }
    println!("Putting the pack together...");
    let mut files = vec![work.join("halves.pack")];
    files.extend(wanted.iter().map(|name| work.join(format!("{name}.pack"))));
    if same {
        files.push(job.pack.clone());
    }
    let mut count = 0;
    put(&job.pack, |new| packmake::join(new, &files).map(|n| count = n))?;
    std::fs::write(job.note(), note).map_err(at(&job.note()))?;
    let without = hashes(&text_of(&work.join("without"))).len();
    let log = job.pack.with_extension("pack.log");
    let _ = append(&log, &text_of(&work.join("log.txt")));
    let _ = std::fs::remove_dir_all(&work);
    // (Only if nothing else is in it.)
    let _ = std::fs::remove_dir(&job.work);
    println!("Done: {count} PC programs in {}", job.pack.display());
    if without > 0 {
        println!("{without} programs could not be made, see {}", log.display());
    }
    Ok(())
}

/// Itself again for `what`, with the renderer's settings and none that happen to be set here.
fn again(what: &str, job: &Job) -> Result<Command> {
    let mut command = Command::new(std::env::current_exe().map_err(|e| e.to_string())?);
    let preserve = |k: &str| matches!(k, "LARP_RT_NVAPI_NATIVE" | "LARP_VERIFY");
    for (name, _) in std::env::vars_os().filter(|(name, _)| {
        let s = name.to_string_lossy();
        s.starts_with("LARP_") && !preserve(&s)
    }) {
        command.env_remove(name);
    }
    command.envs(SETTINGS).arg(what).arg(&job.game).arg(&job.pack).arg("--threads").arg(job.threads.to_string());
    if let Some(cache) = &job.cache {
        command.arg("--cache").arg(cache);
    }
    // Below everything else that runs (BELOW_NORMAL_PRIORITY_CLASS).
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x4000);
    Ok(command)
}

fn asked_settings(job: &Job) -> Result<String> {
    let said = again("work", job)?.arg("--work").arg("settings").output().map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&said.stdout);
    match text.lines().find_map(|l| l.strip_prefix("settings: ")) {
        Some(settings) if said.status.success() => Ok(settings.to_owned()),
        _ => Err(format!("The graphics card cannot be asked what it takes:\n{}", String::from_utf8_lossy(&said.stderr).trim())),
    }
}

/// `work` until all is there.
fn run(job: &Job, work: &Path) -> Result<()> {
    loop {
        // (What it says of single programs goes into the log; how far it is, and why it ended, stand on the screen.)
        let log = std::fs::OpenOptions::new().create(true).append(true).open(work.join("log.txt")).map_err(at(work))?;
        let status = again("work", job)?.arg("--work").arg(work).stderr(log).status().map_err(|e| e.to_string())?;
        if status.success() {
            return Ok(());
        }
        if status.code() == Some(STOPPED) {
            return Err("Stopped. The next start goes on from here.".to_owned());
        }
        // What it was at: a part, or in a part made with care one program.
        let names = std::fs::read_dir(work).map_err(at(work))?.filter_map(|e| e.ok()?.file_name().into_string().ok());
        let trying: Vec<String> = names.filter_map(|n| n.strip_suffix(".trying").map(str::to_owned)).collect();
        // (It ended by itself, and said why.)
        let [name] = &trying[..] else { return Err(failed(work)) };
        if status.code() == Some(1) || name == "halves" {
            return Err(failed(work));
        }
        let (trying, careful) = (work.join(format!("{name}.trying")), work.join(format!("{name}.careful")));
        if careful.exists() {
            let hash = text_of(&trying);
            let hash = hash.trim();
            if hash.is_empty() {
                return Err(format!("Part {name} cannot be made (code {:?}).", status.code()));
            }
            println!("\n  Program {hash} ends the maker (code {:?}): it is left out.", status.code());
            append(&work.join("without"), &format!("{hash}\n"))?;
        } else {
            println!("\n  Part {name} broke off (code {:?}); I make it again one program at a time.", status.code());
            std::fs::write(&careful, "").map_err(at(&careful))?;
        }
        std::fs::remove_file(&trying).map_err(at(&trying))?;
    }
}

/// `pairs <game> <file> --cache <folder>`: the pairs that need joined halves, for `src/pairs.txt` (numbers alone, nothing of the game).
fn say_pairs(job: &Job) -> Result<()> {
    SETTINGS.iter().for_each(|(name, value)| {
        // SAFETY: no other thread runs yet.
        unsafe { std::env::set_var(name, value) }
    });
    packmake::settings()?;
    let all = programs(job)?;
    let refs: BTreeMap<u64, &[u8]> = all.iter().map(|(&hash, one)| (hash, &one[..])).collect();
    let needed = packmake::joined_halves(&refs, &pairs(job, &all), job.threads).1;
    std::fs::write(&job.pack, needed.iter().map(|(mesh, pixel)| format!("{mesh:016x} {pixel:016x}\n")).collect::<String>()).map_err(at(&job.pack))
}

/// Why `work` ended, from the end of its log.
fn failed(work: &Path) -> String {
    let log = text_of(&work.join("log.txt"));
    let last: Vec<&str> = log.lines().rev().filter(|l| !l.trim().is_empty()).take(4).collect();
    format!("The graphics programs could not be made. What was said last:\n{}\n(All of it: {})", last.into_iter().rev().collect::<Vec<_>>().join("\n"), work.join("log.txt").display())
}

fn append(file: &Path, text: &str) -> Result<()> {
    std::fs::OpenOptions::new().create(true).append(true).open(file).and_then(|mut f| f.write_all(text.as_bytes())).map_err(at(file))
}

fn time_of(seconds: u64) -> String {
    match seconds {
        0..90 => "about a minute".to_owned(),
        90..5400 => format!("about {} minutes", (seconds + 30) / 60),
        _ => format!("about {}.{} hours", seconds / 3600, seconds % 3600 / 360),
    }
}

/// The parts of `job.work` that are not there yet. `--work settings`: only says the settings.
fn work(job: &Job) -> Result<()> {
    let settings = packmake::settings()?;
    if job.work == Path::new("settings") {
        println!("settings: {settings}");
        return Ok(());
    }
    let file = |name: &str| job.work.join(name);
    let all = programs(job)?;
    let refs: BTreeMap<u64, &[u8]> = all.iter().map(|(&hash, one)| (hash, &one[..])).collect();
    let pairs: Pairs = text_of(&file("pairs")).lines().filter_map(|l| l.split_once(' ')).filter_map(|(a, b)| Some((u64::from_str_radix(a, 16).ok()?, u64::from_str_radix(b, 16).ok()?))).collect();
    let trying = file("halves.trying");
    std::fs::write(&trying, "").map_err(at(&trying))?;
    if !file("halves.pack").exists() {
        let halves = packmake::joined_halves(&refs, &pairs, job.threads).0;
        put(&file("halves.pack"), |new| packmake::write(new, halves))?;
    }
    std::fs::remove_file(&trying).map_err(at(&trying))?;

    let without = hashes(&text_of(&file("without")));
    let wanted = text_of(&file("parts"));
    let wanted: HashSet<&str> = wanted.lines().collect();
    let parts: Vec<_> = parts(&all).into_iter().filter(|(name, _)| wanted.contains(&name[..]) && !file(&format!("{name}.pack")).exists()).collect();
    let (total, began) = (parts.iter().map(|p| p.1.len()).sum::<usize>(), Instant::now());
    let done = AtomicUsize::new(0);
    for (name, part) in parts {
        let part: Vec<(u64, &[u8])> = part.into_iter().filter(|p| !without.contains(&p.0)).collect();
        let (trying, careful) = (file(&format!("{name}.trying")), file(&format!("{name}.careful")).exists());
        std::fs::write(&trying, "").map_err(at(&trying))?;
        let tell = || {
            let n = done.fetch_add(1, Relaxed) + 1;
            if n % 16 == 0 || n == total {
                let left = began.elapsed().as_secs_f64() / n as f64 * (total - n) as f64;
                print!("\r  {n} of {total} programs ({}%), {} left          ", n * 100 / total, time_of(left as u64));
                let _ = std::io::stdout().flush();
            }
        };
        let (made, counts) = if careful {
            let (mut made, mut counts) = (Vec::new(), packmake::Counts::new());
            for one in &part {
                std::fs::write(&trying, format!("{:016x}", one.0)).map_err(at(&trying))?;
                let (some, of) = packmake::programs(&[*one], 1, &tell);
                made.extend(some);
                of.into_iter().for_each(|(what, n)| *counts.entry(what).or_default() += n);
            }
            (made, counts)
        } else {
            packmake::programs(&part, job.threads, &tell)
        };
        eprintln!("part {name}: {} programs, {counts:?}", part.len());
        put(&file(&format!("{name}.pack")), |new| packmake::write(new, made))?;
        std::fs::remove_file(&trying).map_err(at(&trying))?;
    }
    println!();
    Ok(())
}
