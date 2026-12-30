//! Makes the programs of a pack out of the game's own, on the PC that has the game (`apps/shadermaker`, `docs/PC_RENDER.md`, "A pack from your
//! own game"). Only that tool has it (feature `packmaker`): the game's PC program translates nothing.
//!
//! The pack's format is described in [`crate::native_pack`]. What the renderer of `crates/hustler-pc` binds for a program is all in the data
//! before its code, so whatever it has to know stands there: also the structures a program traces rays through ([`described`]).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use larp_shader::RootType;
use larp_shader::emit::sites::{RTAS_VIEWS, SLOT_RTAS, USER_RTAS};
use larp_shader::emit::{HostShader, Strips, USER_ZERO};

use crate::native_pack::{Form, Pack, check_of};
use crate::shader_replace::{fingerprint, stage_name};

/// Places of the stages in the pack.
const PLACES: [&str; 5] = ["quad", "vertex", "pixel", "compute", "mesh"];
const QUAD: u8 = 0;
const PIXEL: u8 = 2;
const MESH: u8 = 4;

type Result<T> = std::result::Result<T, String>;

/// A finished program.
#[derive(Clone)]
pub struct Made {
    pub hash: u64,
    /// The place of its stage, and the form.
    pub stage: u8,
    pub form: u8,
    mark: [u8; 16],
    bindings: Vec<u8>,
    code: Vec<u8>,
}

/// What became of the programs, for the log.
pub type Counts = BTreeMap<String, usize>;

/// The settings programs are made with, asked of the card. Made under others a program is another one.
pub fn settings() -> Result<String> {
    crate::shader_cache::prepare_host_for_cache()?;
    Ok(crate::shader_cache::settings())
}

fn plain() -> Form {
    Form::new(false, Strips::default())
}

fn mark_of(host: &HostShader) -> [u8; 16] {
    u128::from_str_radix(&fingerprint(host), 16).expect("a fingerprint is 32 digits").to_be_bytes()
}

/// `host`, with the structures it traces rays through where the renderer looks for them: in the list of raw buffers, each with its register, the
/// table and the entry its view comes from, and whether the program looks up the triangles it hits (`render/bindings.rs`, `FIRST_STRUCTURE`).
/// The translator names them in words of the user data instead, which no program reads; such a word is nought from here on. `None`: it traces none.
fn described(host: &HostShader) -> Option<HostShader> {
    let structures = USER_RTAS..USER_RTAS + u32::from(RTAS_VIEWS);
    let mut new = host.clone();
    new.dxil = Vec::new();
    for word in &mut new.user_data {
        let RootType::Other(what) = word.root else { continue };
        if !structures.contains(&what) {
            continue;
        }
        let register = SLOT_RTAS + (what - USER_RTAS) as u8;
        // (An entry of a table is 32 bytes, eight words.)
        new.promoted_srvs.push((register, word.slot, word.dword / 8, u32::from(host.root_uavs.contains(&register))));
        (word.root, word.slot, word.dword) = (RootType::Other(USER_ZERO), 0, 0);
    }
    (new.promoted_srvs.len() > host.promoted_srvs.len()).then_some(new)
}

/// The program of `container` as it is, or (`quad`) the one that covers one pixel of each four.
fn translated(container: &[u8], quad: bool) -> Result<(HostShader, Vec<u8>)> {
    let (host, bindings) = crate::shader_cache::interface(container, quad, plain())?;
    let bindings = match described(&host) {
        Some(new) => crate::shader_cache::interface_of(container, quad, &new),
        None => bindings,
    };
    Ok((host, bindings))
}

/// `f` of every one of `items`, `threads` at a time. (Large programs go deep.)
fn on_threads<T: Sync, R: Send>(items: &[T], threads: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let (next, results) = (AtomicUsize::new(0), Mutex::new(Vec::with_capacity(items.len())));
    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            let run = || {
                while let Some(item) = items.get(next.fetch_add(1, Relaxed)) {
                    let one = f(item);
                    results.lock().unwrap_or_else(|e| e.into_inner()).push(one);
                }
            };
            std::thread::Builder::new().stack_size(64 << 20).spawn_scoped(scope, run).expect("Windows gives a thread");
        }
    });
    results.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// `f`, whose panic is an error like any other: one program the translator gives up on is no reason to go without the rest.
fn caught<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Err("the translator gave up".to_owned()))
}

/// The programs of `game` (hash and container), a pixel program in both its kinds. `done` is told after each.
pub fn programs(game: &[(u64, &[u8])], threads: usize, done: &(dyn Fn() + Sync)) -> (Vec<Made>, Counts) {
    let counts = Mutex::new(Counts::new());
    let count = |what: &str| *counts.lock().unwrap_or_else(|e| e.into_inner()).entry(what.to_owned()).or_default() += 1;
    let one = |&(hash, container): &(u64, &[u8])| {
        let mut made = Vec::new();
        for quad in [false, true] {
            let (host, bindings) = match caught(|| translated(container, quad)) {
                Ok(both) => both,
                Err(why) => {
                    count("not translated");
                    eprintln!("{hash:016x}{}: {why}", if quad { ", quad" } else { "" });
                    break;
                }
            };
            let Some(stage) = stage_name(host.stage).and_then(|name| PLACES.iter().position(|p| *p == name)) else {
                count("of a stage no pack has");
                break;
            };
            let stage = if quad { QUAD } else { stage as u8 };
            count(PLACES[usize::from(stage)]);
            made.push(Made { hash, stage, form: plain().number(), mark: mark_of(&host), bindings, code: host.dxil });
            if stage != PIXEL {
                break;
            }
        }
        done();
        made
    };
    let made = on_threads(game, threads, one).into_iter().flatten().collect();
    (made, counts.into_inner().unwrap_or_else(|e| e.into_inner()))
}

/// Whether two programs bind the same: a half goes in the place of the whole program, with that one's binding data.
fn binds_alike(half: &HostShader, whole: &HostShader) -> bool {
    fingerprint(half) == fingerprint(whole)
}

/// The joined halves of the pairs (mesh program, pixel program) that need them. Some mesh programs hand on more than a mesh program may here;
/// by itself such a one hands on its position alone, and what is drawn with it has a depth and no color. Which of its values are needed depends
/// on the pixel program, so each half is made for the pair, as `crate::pipeline::host` does it when it makes a pipeline: the mesh half stands
/// under its program's hash changed by the pair's `link_key`, the pixel half under its own, both in the form [`Form::joined`]. They come without
/// binding data. Also says which pairs those are.
pub fn joined_halves(game: &BTreeMap<u64, &[u8]>, pairs: &BTreeSet<(u64, u64)>, threads: usize) -> (Vec<Made>, BTreeSet<(u64, u64)>) {
    use larp_shader::emit::{link_key, link_mesh, link_pixel, values_handed_on, with_direct_tables, with_postfx_strips};
    let as_is = |make: &dyn Fn() -> std::result::Result<Option<HostShader>, larp_shader::ShaderError>| {
        with_postfx_strips(Strips::default(), || with_direct_tables(false, make)).map_err(|e| e.to_string())
    };
    let mut by_mesh: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for &(mesh, pixel) in pairs.iter().filter(|(mesh, pixel)| game.contains_key(mesh) && game.contains_key(pixel)) {
        by_mesh.entry(mesh).or_default().push(pixel);
    }
    let by_mesh: Vec<(u64, Vec<u64>)> = by_mesh.into_iter().collect();
    let of_mesh = |(mesh, pixels): &(u64, Vec<u64>)| {
        let (mesh, original) = (*mesh, game[mesh]);
        let mut made = Vec::new();
        let Ok((usual, _)) = caught(|| translated(original, false)) else { return made };
        if values_handed_on(&usual.dxil) >= values_handed_on(original) {
            return made;
        }
        for &pixel in pixels {
            for quad in [false, true] {
                let pair = caught(|| {
                    let (whole, _) = translated(game[&pixel], quad)?;
                    let Some(first) = as_is(&|| link_mesh(original, &usual.dxil, &whole.dxil, false))? else { return Ok(None) };
                    let second = as_is(&|| link_pixel(game[&pixel], quad, false).map(Some))?.ok_or("no pixel half")?;
                    if !binds_alike(&first, &usual) || !binds_alike(&second, &whole) {
                        return Err("a half binds otherwise than its program".to_owned());
                    }
                    let key = link_key(original, &whole.dxil).map_err(|e| e.to_string())?;
                    let half = |hash, stage, host: HostShader| Made { hash, stage, form: Form::joined(false).number(), mark: mark_of(&host), bindings: Vec::new(), code: host.dxil };
                    Ok(Some([half(mesh ^ key, MESH, first), half(pixel, if quad { QUAD } else { PIXEL }, second)]))
                });
                match pair {
                    Ok(Some(halves)) => made.push(((mesh, pixel), halves)),
                    Ok(None) => {}
                    Err(why) => eprintln!("{mesh:016x} with {pixel:016x}{}: not joined, {why}", if quad { ", quad" } else { "" }),
                }
            }
        }
        made
    };
    let (mut halves, mut needed) = (BTreeMap::new(), BTreeSet::new());
    for (pair, both) in on_threads(&by_mesh, threads, of_mesh).into_iter().flatten() {
        needed.insert(pair);
        for half in both {
            halves.entry((half.hash, half.stage)).or_insert(half);
        }
    }
    eprintln!("{} pairs need joined halves: {} halves", needed.len(), halves.len());
    (halves.into_values().collect(), needed)
}

/// The mesh and pixel programs that are drawn with each other in a list of pipelines as the port keeps it (`crates/hustler-pc`,
/// `render/created.rs`): `VICPSOS1`, then each pipeline behind its length (u32), first the number of its programs, for each the stage and the hash.
pub fn pairs(list: &[u8]) -> Result<BTreeSet<(u64, u64)>> {
    let mut rest = list.strip_prefix(b"VICPSOS1").ok_or("this is no list of pipelines")?;
    let mut all = BTreeSet::new();
    // (Its last pipeline may be cut off.)
    while let Some((len, behind)) = rest.split_first_chunk::<4>() {
        let Some((one, next)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
        rest = next;
        let (&count, stages) = one.split_first().ok_or("an empty pipeline")?;
        let stages = stages.get(..usize::from(count) * 9).ok_or("a pipeline cut off among its programs")?;
        let (mut mesh, mut pixel) = (None, None);
        for stage in stages.chunks_exact(9) {
            let hash = u64::from_le_bytes(stage[1..].try_into().expect("nine bytes a stage"));
            match stage[0] {
                1 => pixel = Some(hash),
                7 => mesh = Some(hash),
                _ => {}
            }
        }
        all.extend(mesh.zip(pixel));
    }
    Ok(all)
}

/// A pack that is being written: its list and, behind it, what belongs to each program.
struct Writer {
    list: Vec<u8>,
    place: u64,
}

impl Writer {
    fn new(count: usize) -> Self {
        let mut list = crate::native_pack::MAGIC.to_vec();
        list.extend((count as u32).to_le_bytes());
        list.extend([0; 4]);
        Self { list, place: (crate::native_pack::HEAD + crate::native_pack::ENTRY * count) as u64 }
    }

    fn add(&mut self, (hash, stage, form): (u64, u8, u8), mark: [u8; 16], check: [u8; 8], bindings: u32, code: u32) {
        self.list.extend(hash.to_le_bytes());
        self.list.extend([stage, form, 0, 0]);
        self.list.extend(code.to_le_bytes());
        self.list.extend(self.place.to_le_bytes());
        self.list.extend(mark);
        self.list.extend(check);
        self.list.extend(bindings.to_le_bytes());
        self.list.extend([0; 4]);
        self.place += u64::from(bindings) + u64::from(code);
    }
}

fn at<E: std::fmt::Display>(path: &Path) -> impl Fn(E) -> String + '_ {
    move |e| format!("{}: {e}", path.display())
}

/// Reads the list of a finished pack again.
fn has(path: &Path, count: usize) -> Result<()> {
    match Pack::open(path)? {
        Some(pack) if pack.len() == count => Ok(()),
        _ => Err(format!("{}: not what was written", path.display())),
    }
}

/// Writes `programs` as a pack.
pub fn write(to: &Path, mut programs: Vec<Made>) -> Result<()> {
    programs.sort_by_key(|p| (p.hash, p.stage, p.form));
    let mut pack = Writer::new(programs.len());
    for p in &programs {
        pack.add((p.hash, p.stage, p.form), p.mark, check_of(&p.code), p.bindings.len() as u32, p.code.len() as u32);
    }
    let mut bytes = pack.list;
    for p in &programs {
        bytes.extend_from_slice(&p.bindings);
        bytes.extend_from_slice(&p.code);
    }
    std::fs::write(to, bytes).map_err(at(to))?;
    has(to, programs.len())
}

/// One pack of several, and how many programs it has. A program that is in more than one is taken from the first. Each program's code is
/// compared with its check on the way.
pub fn join(to: &Path, from: &[PathBuf]) -> Result<usize> {
    let mut packs = Vec::new();
    for path in from {
        packs.push(Pack::open(path).map_err(at(path))?.ok_or_else(|| format!("{}: it is not there", path.display()))?);
    }
    let mut all = BTreeMap::new();
    for (i, pack) in packs.iter().enumerate() {
        for key in pack.keys() {
            all.entry((key.0, key.1, key.2.number())).or_insert((i, key));
        }
    }
    let mut list = Writer::new(all.len());
    for (&of, &(i, key)) in &all {
        let (mark, check, bindings, code) = packs[i].sizes(key).expect("its own key");
        list.add(of, mark, check, bindings, code);
    }
    let mut out = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(to).map_err(at(to))?);
    out.write_all(&list.list).map_err(at(to))?;
    for &(i, key) in all.values() {
        out.write_all(&packs[i].face(key).unwrap_or_default()).map_err(at(to))?;
        out.write_all(&packs[i].code(key).map_err(at(&from[i]))?).map_err(at(to))?;
    }
    out.into_inner().map_err(|e| at(to)(e.into_error()))?.sync_all().map_err(at(to))?;
    has(to, all.len())?;
    Ok(all.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(hash: u64, stage: u8, bindings: &[u8], code: &[u8]) -> Made {
        Made { hash, stage, form: 0, mark: [stage; 16], bindings: bindings.to_vec(), code: code.to_vec() }
    }

    #[test]
    fn packs_are_joined_and_the_first_counts() {
        let folder = std::env::temp_dir().join(format!("packmake-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let [a, b, c] = ["a", "b", "c"].map(|n| folder.join(n));
        write(&a, vec![made(9, 2, b"nine", b"DXBC nine"), made(3, 3, b"", b"DXBC three")]).unwrap();
        write(&b, vec![made(9, 2, b"else", b"DXBC another"), made(9, 0, b"quad", b"DXBC quad")]).unwrap();
        assert_eq!(join(&c, &[a.clone(), b.clone()]), Ok(3));
        let pack = Pack::open(&c).unwrap().unwrap();
        assert_eq!(pack.code((9, 2, plain())).unwrap(), b"DXBC nine");
        assert_eq!(pack.face((9, 2, plain())).unwrap(), b"nine");
        assert_eq!(pack.code((9, 0, plain())).unwrap(), b"DXBC quad");
        assert_eq!(pack.code((3, 3, plain())).unwrap(), b"DXBC three");
        drop(pack);
        // A part whose code is not what its list says is not taken.
        let mut bytes = std::fs::read(&a).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&a, bytes).unwrap();
        assert!(join(&c, &[a, b]).is_err());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_pairs_of_a_list_are_those_with_a_mesh_and_a_pixel_program() {
        let pipeline = |stages: &[(u8, u64)]| {
            let mut one = vec![stages.len() as u8];
            stages.iter().for_each(|(stage, hash)| {
                one.push(*stage);
                one.extend(hash.to_le_bytes());
            });
            one.extend(b"the rest");
            [&(one.len() as u32).to_le_bytes()[..], &one].concat()
        };
        let list = [&b"VICPSOS1"[..], &pipeline(&[(7, 1), (1, 2)]), &pipeline(&[(0, 3), (1, 4)]), &pipeline(&[(7, 5)]), &pipeline(&[(7, 8), (1, 9)])].concat();
        assert_eq!(pairs(&list), Ok(BTreeSet::from([(1, 2), (8, 9)])));
        assert_eq!(pairs(&list[..list.len() - 3]), Ok(BTreeSet::from([(1, 2)])));
        assert!(pairs(b"something else").is_err());
    }
}
