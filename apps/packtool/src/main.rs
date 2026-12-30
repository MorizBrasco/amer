//! The tool for `render.pack` and `render.pipelines`, the two files the game's PC program draws with.
mod pack;
mod pipelines;

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use pack::{Key, Pack, Source, at};

const HELP: &str = "\
packtool: opens, checks, unpacks and builds render.pack and render.pipelines

  packtool list   <file> [<part of a name>]     what is in it
  packtool check  <render.pack> [<render.pipelines>]
                                                whether every program is whole, and whether the pack has all the pipelines ask for
  packtool unpack <file> [<where to>]           a pack into a folder, pipelines into a text file
  packtool pack   <folder or text file> [<new file>]
                                                and back
  packtool join   <new file> <file> <file> ...  several packs or several lists of pipelines into one (what comes first counts)
  packtool build  <folder of new programs> <created-shaders.bin> <new render.pack> [<render.pack to add them to>]
                                                a pack of compiled programs, with the binding data made for them

README.txt says more.";

type Result<T> = std::result::Result<T, String>;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args[..] {
        ["list", file] | [file] if file != "help" && Path::new(file).exists() => list(Path::new(file), ""),
        ["list", file, part] => list(Path::new(file), part),
        ["check", file] => check(Path::new(file), None),
        ["check", file, pipelines] => check(Path::new(file), Some(Path::new(pipelines))),
        ["unpack", file] => unpack(Path::new(file), None),
        ["unpack", file, to] => unpack(Path::new(file), Some(Path::new(to))),
        ["pack", from] => pack_up(Path::new(from), None),
        ["pack", from, to] => pack_up(Path::new(from), Some(Path::new(to))),
        ["join", to, ref files @ ..] if !files.is_empty() => join(Path::new(to), files),
        ["build", folder, store, to] => build(Path::new(folder), Path::new(store), Path::new(to), None),
        ["build", folder, store, to, old] => build(Path::new(folder), Path::new(store), Path::new(to), Some(Path::new(old))),
        [] | ["help" | "-h" | "--help" | "/?"] => {
            println!("{HELP}");
            Ok(())
        }
        _ => Err(format!("I do not understand that.\n\n{HELP}")),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

fn is_pack(file: &Path) -> Result<bool> {
    use std::io::Read;
    let mut tag = [0; 8];
    std::fs::File::open(file).and_then(|mut f| f.read_exact(&mut tag)).map_err(at(file))?;
    match &tag {
        t if t == pack::TAG => Ok(true),
        t if t == pipelines::TAG => Ok(false),
        _ => Err(format!("{}: neither a pack nor a list of pipelines", file.display())),
    }
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1e6)
}

fn list(file: &Path, part: &str) -> Result<()> {
    let part = part.to_ascii_lowercase();
    if is_pack(file)? {
        let pack = Pack::open(file)?;
        let mut kinds: BTreeMap<(u8, u8), [u64; 3]> = BTreeMap::new();
        for e in &pack.entries {
            let k = kinds.entry((e.key.1, e.key.2)).or_default();
            *k = [k[0] + 1, k[1] + u64::from(e.code), k[2] + u64::from(e.bindings > 0)];
            let name = pack::name(e.key);
            if !part.is_empty() && name.contains(&part) {
                println!("{name}: {} bytes of code, {} of binding data", e.code, e.bindings);
            }
        }
        println!("{}: {} programs", file.display(), pack.entries.len());
        for ((stage, form), [n, bytes, bound]) in kinds {
            println!("  {n:6} {:8} form {form:<3} {:>9}, {bound} with binding data", pack::STAGES[usize::from(stage)], mb(bytes));
        }
        return Ok(());
    }
    let all = pipelines::read(file)?;
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for one in &all {
        let of = pipelines::programs(one).unwrap_or_default();
        let kind: Vec<_> = of.iter().map(|(stage, _)| pipelines::STAGES[usize::from(*stage)]).collect();
        *kinds.entry(kind.join(" + ")).or_default() += 1;
        let says = pipelines::says(one);
        if !part.is_empty() && says.contains(&part) {
            println!("{says}");
        }
    }
    println!("{}: {} pipelines", file.display(), all.len());
    kinds.iter().for_each(|(kind, n)| println!("  {n:6} {kind}"));
    Ok(())
}

fn check(file: &Path, asked: Option<&Path>) -> Result<()> {
    let pack = Pack::open(file)?;
    let mut other = 0;
    let bad: Vec<String> = pack.entries.iter().filter_map(|e| pack.whole(e).map(|whole| other += usize::from(!whole)).err()).collect();
    bad.iter().for_each(|why| println!("  {why}"));
    println!("{}: {} programs, {}", file.display(), pack.entries.len(), if bad.is_empty() { "all whole".into() } else { format!("{} broken", bad.len()) });
    if other > 0 {
        println!("  {other} of them were changed behind the list's back: their checksums are older ones (the game does not mind; unpack and pack puts that right)");
    }
    if let Some(asked) = asked {
        let have: HashSet<(u8, u64)> = pack.entries.iter().map(|e| (e.key.1, e.key.0)).collect();
        let all = pipelines::read(asked)?;
        let mut missing = BTreeMap::new();
        for (stage, hash) in all.iter().filter_map(|one| pipelines::programs(one)).flatten() {
            let stage = pipelines::STAGES[usize::from(stage)];
            if !pack::STAGES.iter().position(|of| *of == stage).is_some_and(|of| have.contains(&(of as u8, hash))) {
                *missing.entry(format!("{hash:016x}.{stage}")).or_insert(0) += 1;
            }
        }
        missing.iter().for_each(|(name, n)| println!("  missing: {name}, for {n} pipelines"));
        println!("{}: {} pipelines, {} of their programs are not in the pack", asked.display(), all.len(), missing.len());
    }
    if bad.is_empty() { Ok(()) } else { Err("the pack is broken".into()) }
}

fn beside(file: &Path, end: &str) -> PathBuf {
    PathBuf::from(format!("{}{end}", file.display()))
}

fn unpack(file: &Path, to: Option<&Path>) -> Result<()> {
    if is_pack(file)? {
        let to = to.map_or_else(|| beside(file, "-unpacked"), Path::to_path_buf);
        if to.join(pack::INDEX).exists() {
            return Err(format!("{} has an unpacked pack already: give another folder, or take that one away first", to.display()));
        }
        let pack = Pack::open(file)?;
        pack::unpack(&pack, &to)?;
        println!("{} programs are in {}", pack.entries.len(), to.display());
        return Ok(());
    }
    let to = to.map_or_else(|| beside(file, ".txt"), Path::to_path_buf);
    let all = pipelines::read(file)?;
    std::fs::write(&to, pipelines::text(&all)).map_err(at(&to))?;
    println!("{} pipelines are in {}", all.len(), to.display());
    Ok(())
}

fn pack_up(from: &Path, to: Option<&Path>) -> Result<()> {
    let to = |end: &str| to.map_or_else(|| beside(from, end), Path::to_path_buf);
    if from.is_dir() {
        let programs = pack::unpacked(from)?;
        let without = programs.iter().filter(|(key, source)| key.2 == 0 && matches!(source, Source::Files { bindings: None, .. })).count();
        let to = to(".pack");
        let bytes = pack::write(&to, &programs)?;
        println!("{}: {} programs, {}", to.display(), programs.len(), mb(bytes));
        if without > 0 {
            println!("{without} of them have no binding data, and the game cannot draw with those: packtool build makes it");
        }
        return Ok(());
    }
    let text = std::fs::read_to_string(from).map_err(at(from))?;
    let all = pipelines::of_text(&text).map_err(at(from))?;
    let to = to(".pipelines");
    let bytes = pipelines::write(&to, &all)?;
    println!("{}: {} pipelines, {}", to.display(), all.len(), mb(bytes));
    Ok(())
}

fn join(to: &Path, files: &[&str]) -> Result<()> {
    let kinds = files.iter().map(|f| is_pack(Path::new(f))).collect::<Result<HashSet<_>>>()?;
    if kinds.len() > 1 {
        return Err("packs and lists of pipelines do not go into one file".into());
    }
    if kinds.contains(&true) {
        let packs = files.iter().map(|f| Pack::open(Path::new(f))).collect::<Result<Vec<_>>>()?;
        return join_packs(to, &packs);
    }
    let lists = files.iter().map(|f| pipelines::read(Path::new(f))).collect::<Result<Vec<_>>>()?;
    let (all, said) = pipelines::join(&lists);
    for (file, [n, new, bad]) in files.iter().zip(said) {
        println!("{file}: {n} pipelines, {new} new, {bad} that cannot be read");
    }
    let bytes = pipelines::write(to, &all)?;
    println!("{}: {} pipelines, {}", to.display(), all.len(), mb(bytes));
    Ok(())
}

fn join_packs(to: &Path, packs: &[Pack]) -> Result<()> {
    let mut programs: BTreeMap<Key, Source<'_>> = BTreeMap::new();
    for pack in packs {
        for e in &pack.entries {
            programs.entry(e.key).or_insert_with(|| Source::In(pack, e.clone()));
        }
    }
    let bytes = pack::write(to, &programs)?;
    println!("{}: {} programs, {}", to.display(), programs.len(), mb(bytes));
    Ok(())
}

/// The compiled programs in a folder, and in the folders of the stages in it: `<name>.dxil`, and in `<name>.like` which bindings one was written for.
fn compiled(folder: &Path) -> Result<Vec<(Key, String, PathBuf)>> {
    let mut found = Vec::new();
    let folders = std::iter::once(folder.to_path_buf()).chain(pack::STAGES.iter().map(|s| folder.join(s)).filter(|f| f.is_dir()));
    for folder in folders {
        for file in std::fs::read_dir(&folder).map_err(at(&folder))?.flatten().map(|f| f.path()).filter(|f| f.extension().is_some_and(|e| e == "dxil")) {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let Some(key) = pack::key(&name) else {
                return Err(format!("{}: the name must be <16 digits>.<{}>.dxil", file.display(), pack::STAGES.join("|")));
            };
            let like = std::fs::read_to_string(file.with_extension("like")).map_or_else(|_| "0".repeat(32), |t| t.trim().to_owned());
            found.push((key, like, file));
        }
    }
    found.sort();
    Ok(found)
}

/// The binding data come from the program that makes them for the game's own programs, `pack-writer.exe`, with the settings in `settings.txt`.
fn build(folder: &Path, store: &Path, to: &Path, old: Option<&Path>) -> Result<()> {
    let tool = std::env::current_exe().map_err(|e| e.to_string())?;
    let [writer, settings] = [r"writer\pack-writer.exe", r"writer\settings.txt"].map(|f| tool.with_file_name(f));
    let settings = std::fs::read_to_string(&settings).map_err(at(&settings))?;
    let programs = compiled(folder)?;
    if programs.is_empty() {
        return Err(format!("{}: no programs (<16 digits>.<stage>.dxil) in it", folder.display()));
    }
    let [list, new] = [".list", ".only-new.pack"].map(|end| beside(to, end));
    let whole = |p: &Path| std::path::absolute(p).map_err(at(p));
    let mut lines = String::new();
    for (key, like, file) in &programs {
        lines += &format!("{:016x} {} {} {like} {}\n", key.0, key.1, key.2, whole(file)?.display());
    }
    std::fs::write(&list, lines).map_err(at(&list))?;
    let mut run = std::process::Command::new(&writer);
    std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("LARP_")).for_each(|(k, _)| {
        run.env_remove(k);
    });
    run.envs(settings.lines().filter_map(|l| l.trim().split_once('=')));
    run.env("LARP_TEST_PACK_LIST", whole(&list)?).env("LARP_TEST_PACK_OUT", whole(&new)?).env("LARP_TEST_CONTAINERS", whole(store)?);
    let out = run.args(["--ignored", "--nocapture", "the_listed_programs_are_packed"]).output().map_err(at(&writer))?;
    let said = String::from_utf8_lossy(&out.stdout);
    said.lines().filter(|l| l.starts_with("bindings:")).for_each(|l| println!("{l}"));
    let _ = std::fs::remove_file(&list);
    if !out.status.success() || !said.contains("programs packed") {
        return Err(format!("the writer did not get through:\n{said}\n{}", String::from_utf8_lossy(&out.stderr)));
    }
    let made = Pack::open(&new)?;
    for e in made.entries.iter().filter(|e| e.bindings == 0 && e.key.2 == 0) {
        println!("  {}: no binding data (the store has no such program, or its mark says other bindings): the game cannot draw with it", pack::name(e.key));
    }
    let known = old.map(Pack::open).transpose()?;
    if let Some(known) = &known {
        let again = made.entries.iter().filter(|e| known.has(e.key)).count();
        println!("{} programs, {again} of them in place of those in {}", made.entries.len(), old.unwrap_or(to).display());
    }
    let packs: Vec<Pack> = std::iter::once(made).chain(known).collect();
    join_packs(to, &packs)?;
    drop(packs);
    let _ = std::fs::remove_file(&new);
    Ok(())
}
