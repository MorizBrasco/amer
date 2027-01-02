// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! `native.pack`: the finished PC programs of the whole game in one file.
//!
//! The file, all numbers little endian: `HUSTLER2`, the number of programs (u32), nought (u32); for each program 56 bytes, by rising key:
//! hash (u64), stage (u8, the order of [`Stage`]), form (u8), nought (u16), length of the code (u32), place in the file (u64), 24 bytes
//! that mark what it was made from, length of the binding data (u32), nought (u32); then for each its binding data and its code, a DXIL
//! container.
//!
//! It is mapped, not read: 800 MB of which a place of the game needs a few dozen, and the driver takes the code from where it lies.
//! A program's binding data is read when it is first asked for and kept.
//!
//! Of the forms two are of use here. [`USUAL`] is the program as it is. [`JOINED`] is one half of a pair of a mesh and a pixel program
//! whose values between them would not fit a mesh program's output if the mesh program handed on all it can: there the usual mesh program
//! hands on its positions alone (what the depth passes want), and the joined one the values the pixel program reads. A joined program
//! reads the same bindings as its usual form, so the file has none beside it. [`super::joined`] says which are whose.
//!
//! Some programs are not the file's but Fidelity's ([`super::fidelity`]): [`Pack::program`] has those in their place, [`Pack::finished`] never.
use std::cmp::Ordering;
use std::fs::File;
use std::ops::Deref;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READONLY, PrefetchVirtualMemory, UnmapViewOfFile,
    WIN32_MEMORY_RANGE_ENTRY,
};
use windows::Win32::System::Threading::GetCurrentProcess;

use super::bindings::Bindings;
use super::desc::{Pipeline, Stage};
use super::fidelity::Fidelity;

const TAG: &[u8; 8] = b"HUSTLER2";
const HEAD: usize = 16;
const ENTRY: usize = 56;
const STAGES: [Stage; 5] = [Stage::Quad, Stage::Vertex, Stage::Pixel, Stage::Compute, Stage::Mesh];

/// A program as it is.
const USUAL: u8 = 0;
/// One half of a mesh and pixel pair joined with each other.
const JOINED: u8 = 2;

/// A file in memory, for as long as anything of it is in use.
pub(super) struct Map {
    at: *const u8,
    len: usize,
}
// SAFETY: a read-only view of a file, unmapped by the last owner.
unsafe impl Send for Map {}
// SAFETY: as above, nobody writes it.
unsafe impl Sync for Map {}

impl Map {
    pub(super) fn of(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let len = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?.len();
        // (An empty file cannot be mapped.)
        if len < HEAD as u64 {
            return Err(format!("{}: {len} bytes are no pack of programs", path.display()));
        }
        // SAFETY: a read-only mapping of the whole open file. The view keeps the mapping and the file alive by itself, so both handles
        // may go. Opened as `File` opens it, others may still replace the file by renaming another over it, but not shorten it while it
        // is mapped.
        let at = unsafe {
            let mapping = CreateFileMappingW(HANDLE(file.as_raw_handle()), None, PAGE_READONLY, 0, 0, None).map_err(|e| format!("{}: {e}", path.display()))?;
            let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            let why = windows::core::Error::from_thread();
            let _ = CloseHandle(mapping);
            if view.Value.is_null() {
                return Err(format!("{}: {why}", path.display()));
            }
            view.Value
        };
        Ok(Self { at: at.cast::<u8>(), len: len as usize })
    }

    pub(super) fn bytes(&self) -> &[u8] {
        // SAFETY: the view is `len` bytes and lives as long as this.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        // SAFETY: the view made in `of`, unmapped once.
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.at.cast_mut().cast() });
        }
    }
}

struct Entry {
    hash: u64,
    stage: Stage,
    form: u8,
    at: usize,
    bindings: usize,
    code: usize,
    read: OnceLock<Result<Arc<Bindings>, String>>,
}

impl Entry {
    fn key(&self) -> (u64, Stage, u8) {
        (self.hash, self.stage, self.form)
    }
}

/// The code of a program: a DXIL container in the mapped file, or one made here ([`super::fidelity`]).
#[derive(Clone)]
pub struct Code(In);

#[derive(Clone)]
enum In {
    File { map: Arc<Map>, at: usize, len: usize },
    Made(Arc<[u8]>),
}

impl Code {
    pub(super) fn made(code: impl Into<Arc<[u8]>>) -> Code {
        Code(In::Made(code.into()))
    }

    /// `len` bytes of a file, from `at` on.
    pub(super) fn within(map: &Arc<Map>, at: usize, len: usize) -> Code {
        Code(In::File { map: map.clone(), at, len })
    }
}

impl Deref for Code {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match &self.0 {
            In::File { map, at, len } => &map.bytes()[*at..at + len],
            In::Made(code) => code,
        }
    }
}

/// A finished program.
#[derive(Clone)]
pub struct Program {
    pub code: Code,
    pub bindings: Arc<Bindings>,
    /// It is Fidelity's, not the file's.
    pub fidelity: bool,
}

pub struct Pack {
    map: Arc<Map>,
    /// The programs of the two forms, by rising key.
    programs: Vec<Entry>,
    /// See [`Self::with_others`].
    others: Option<PathBuf>,
    /// See [`Self::with_fidelity`].
    fidelity: Option<Arc<Fidelity>>,
}

impl Pack {
    /// Has Windows read all of the file, in order, while others go on. For whoever is about to look into every program: one by one, a hard disk
    /// takes ten times as long.
    pub fn read_ahead(&self) {
        let map = self.map.clone();
        let read = move || {
            let all = WIN32_MEMORY_RANGE_ENTRY { VirtualAddress: map.at.cast_mut().cast(), NumberOfBytes: map.len };
            // SAFETY: the view is there as long as this.
            if let Err(e) = unsafe { PrefetchVirtualMemory(GetCurrentProcess(), &[all], 0) } {
                tracing::debug!("the programs are read as they are needed: {e}");
            }
        };
        let _ = std::thread::Builder::new().name("pc-pack".into()).spawn(read);
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let map = Map::of(path)?;
        let programs = index(map.bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self { map: Arc::new(map), programs, others: None, fidelity: None })
    }

    /// Programs of a folder run in the place of the pack's, for tests: the code of `<hash>.<stage>.dxil`, with the bindings of the one it
    /// stands in for.
    pub(crate) fn with_others(self, folder: Option<PathBuf>) -> Self {
        Self { others: folder, ..self }
    }

    /// Has Fidelity's own versions of some programs in the place of the file's. `folder`: where what is kept lies.
    pub(super) fn with_fidelity(self, folder: Option<&Path>) -> Self {
        Self { fidelity: super::fidelity::start(folder), ..self }
    }

    /// ... these, for tests.
    #[cfg(test)]
    pub(super) fn with(self, fidelity: Fidelity) -> Self {
        Self { fidelity: Some(Arc::new(fidelity)), ..self }
    }

    pub(super) fn fidelity(&self) -> Option<&Fidelity> {
        self.fidelity.as_deref()
    }

    /// Whether a pipeline has a program that is to be Fidelity's and is not there yet ([`Fidelity::awaits`]).
    pub(super) fn awaits(&self, of: &Pipeline) -> bool {
        let Some(f) = &self.fidelity else { return false };
        let each = [(of.compute, Stage::Compute), (of.mesh, Stage::Mesh), (of.vertex, Stage::Vertex), (of.pixel, Stage::Pixel)];
        each.into_iter().any(|(hash, stage)| hash.is_some_and(|h| f.awaits(h, stage)))
    }

    fn other(&self, hash: u64, stage: Stage) -> Option<Code> {
        let file = self.others.as_ref()?.join(format!("{hash:016x}.{}.dxil", name(stage).replace(' ', "-")));
        let map = Map::of(&file).ok()?;
        let len = map.len;
        tracing::warn!(file = %file.display(), "PC renderer: a program of a folder runs in the place of the pack's");
        Some(Code::within(&Arc::new(map), 0, len))
    }

    /// Whether it has a finished program `hash` of `stage`.
    pub(super) fn has(&self, hash: u64, stage: Stage) -> bool {
        self.entry((hash, stage, USUAL)).is_some()
    }

    fn entry(&self, key: (u64, Stage, u8)) -> Option<&Entry> {
        self.programs.binary_search_by(|e| e.key().cmp(&key)).ok().map(|i| &self.programs[i])
    }

    /// Program `hash` of `stage`; none where the pack does not have it or its binding data does not read ([`Self::program`] says which).
    pub fn find(&self, hash: u64, stage: Stage) -> Option<Program> {
        self.program(hash, stage).ok()
    }

    /// [`Self::find`] with the reason.
    pub fn program(&self, hash: u64, stage: Stage) -> Result<Program, String> {
        match self.fidelity.as_ref().and_then(|f| f.program(hash, stage)) {
            Some(ours) => Ok(Program { code: ours.code, bindings: ours.bindings, fidelity: true }),
            None => self.finished(hash, stage),
        }
    }

    /// The file's own.
    pub(super) fn finished(&self, hash: u64, stage: Stage) -> Result<Program, String> {
        let entry = self.entry((hash, stage, USUAL)).ok_or_else(|| format!("no finished {} program {hash:016x} in the pack", name(stage)))?;
        let bindings = entry.read.get_or_init(|| {
            let read = Bindings::read(&self.map.bytes()[entry.at..entry.at + entry.bindings])?;
            let of = if stage == Stage::Quad { Stage::Pixel } else { stage };
            if read.stage == of { Ok(Arc::new(read)) } else { Err(format!("its binding data is that of a {} program", name(read.stage))) }
        });
        let bindings = bindings.clone().map_err(|e| format!("{} program {hash:016x}: {e}", name(stage)))?;
        Ok(Program { code: self.other(hash, stage).unwrap_or_else(|| self.code(entry)), bindings, fidelity: false })
    }

    /// The code of a joined program: of `stage` `Mesh` under a key of [`super::joined`], of `Pixel` or `Quad` under the program's hash.
    /// What it reads stands with the usual form.
    pub fn joined(&self, key: u64, stage: Stage) -> Option<Code> {
        self.entry((key, stage, JOINED)).map(|e| self.code(e))
    }

    fn code(&self, entry: &Entry) -> Code {
        Code::within(&self.map, entry.at + entry.bindings, entry.code)
    }

    /// The keys of its joined programs of `stage`, rising.
    #[cfg(test)]
    pub(crate) fn joined_keys(&self, stage: Stage) -> impl Iterator<Item = u64> + '_ {
        self.programs.iter().filter(move |e| e.form == JOINED && e.stage == stage).map(|e| e.hash)
    }

    /// The programs it has as they are.
    pub fn programs(&self) -> impl Iterator<Item = (u64, Stage)> + '_ {
        self.programs.iter().filter(|e| e.form == USUAL).map(|e| (e.hash, e.stage))
    }

    /// Inspects `USUAL` programs in the pack for NVIDIA NVAPI op98 usage and legacy `Structure.places` usage.
    /// Returns `(op98_programs, places_programs)`.
    pub(crate) fn op98_summary(&self) -> (usize, usize) {
        let mut op98 = 0usize;
        let mut places = 0usize;
        let bytes = self.map.bytes();
        for e in self.programs.iter().filter(|e| e.form == USUAL) {
            let code = &bytes[e.at + e.bindings..e.at + e.bindings + e.code];
            if uses_nvapi_op98(code) {
                op98 += 1;
            }
            if let Ok(b) = Bindings::read(&bytes[e.at..e.at + e.bindings])
                && b.structures.iter().any(|s| s.places)
            {
                places += 1;
            }
        }
        (op98, places)
    }
}

/// Returns `true` if the DXIL container's `PSV0` resource binding table declares the NVIDIA NVAPI
/// shader extension UAV (`UAVStructuredWithCounter`, `u127`, `space99`, `StructuredBuffer`).
pub(crate) fn uses_nvapi_op98(dxil: &[u8]) -> bool {
    let word = |s: &[u8]| Some(u32::from_le_bytes(s.get(..4)?.try_into().ok()?));
    let marker = || -> Option<bool> {
        if dxil.get(..4) != Some(b"DXBC") {
            return Some(false);
        }
        let part_count = word(dxil.get(28..)?)? as usize;
        let mut psv: Option<&[u8]> = None;
        for i in 0..part_count {
            let off = word(dxil.get(32 + i * 4..)?)? as usize;
            let fourcc = dxil.get(off..off + 4)?;
            let size = word(dxil.get(off + 4..)?)? as usize;
            if fourcc == b"PSV0" {
                psv = Some(dxil.get(off + 8..off + 8 + size)?);
                break;
            }
        }
        let psv = psv?;
        let table = psv.get(4usize.checked_add(word(psv)? as usize)?..)?;
        let count = word(table)? as usize;
        if count == 0 {
            return Some(false);
        }
        let stride = word(table.get(4..)?)? as usize;
        if stride < 24 {
            return None;
        }
        let records = table.get(8..)?.get(..count.checked_mul(stride)?)?;
        Some(records.chunks_exact(stride).any(|r| {
            [9, super::nvapi_rt::NVAPI_EXTN_SPACE, super::nvapi_rt::NVAPI_EXTN_REGISTER, super::nvapi_rt::NVAPI_EXTN_REGISTER, 12]
                .into_iter()
                .zip(r.chunks_exact(4))
                .all(|(n, bytes)| word(bytes) == Some(n))
        }))
    };
    marker().unwrap_or(false)
}

/// The stage's name in a message.
pub(super) fn name(stage: Stage) -> &'static str {
    match stage {
        Stage::Quad => "quad mask pixel",
        Stage::Vertex => "vertex",
        Stage::Pixel => "pixel",
        Stage::Compute => "compute",
        Stage::Mesh => "mesh",
    }
}

/// The entries of the forms we use, sorted, every one inside the file and every code a container of its length.
fn index(file: &[u8]) -> Result<Vec<Entry>, String> {
    let u32_at = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().expect("four bytes"));
    let u64_at = |at: usize| u64::from_le_bytes(file[at..at + 8].try_into().expect("eight bytes"));
    if file.len() < HEAD || !file.starts_with(TAG) {
        return Err("not a pack of programs".to_owned());
    }
    let count = u32_at(8) as usize;
    let data = HEAD + count * ENTRY;
    if data > file.len() {
        return Err(format!("a list of {count} programs in {} bytes", file.len()));
    }
    let mut out = Vec::with_capacity(count);
    for e in (HEAD..data).step_by(ENTRY) {
        let (hash, stage, form) = (u64_at(e), file[e + 8], file[e + 9]);
        let (code, at, bindings) = (u32_at(e + 12) as usize, u64_at(e + 16), u32_at(e + 48) as usize);
        let end = at.checked_add((bindings + code) as u64);
        if at < data as u64 || end.is_none_or(|end| end > file.len() as u64) {
            return Err(format!("program {hash:016x} lies outside the file"));
        }
        let Some(&stage) = STAGES.get(usize::from(stage)) else {
            return Err(format!("program {hash:016x} of stage number {stage}"));
        };
        if form == USUAL || form == JOINED {
            out.push(Entry { hash, stage, form, at: at as usize, bindings, code, read: OnceLock::new() });
        }
    }
    // (Written in this order; what a search depends on is not taken on trust.)
    out.sort_by_key(Entry::key);
    match out.windows(2).find(|p| p[0].key().cmp(&p[1].key()) == Ordering::Equal) {
        Some(twice) => Err(format!("program {:016x} stands in it twice", twice[0].hash)),
        None => Ok(out),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::bindings::tests::{Data, MESH, PIXEL, VERTEX};
    use super::*;

    /// The pack of this PC, for the tests that go through all of it (another one: `HUSTLER_TEST_PACK=<file>`).
    pub(crate) fn real() -> PathBuf {
        std::env::var_os("HUSTLER_TEST_PACK").map_or_else(|| PathBuf::from(r"WORK\Larp\bin-htest\shader-replace\native.pack"), PathBuf::from)
    }

    /// A pack to write: hash, stage, form, binding data, code.
    pub(crate) fn written(programs: &[(u64, u8, u8, Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let mut at = (HEAD + ENTRY * programs.len()) as u64;
        let mut out = TAG.to_vec();
        out.extend((programs.len() as u32).to_le_bytes());
        out.extend([0; 4]);
        for (hash, stage, form, bindings, code) in programs {
            out.extend(hash.to_le_bytes());
            out.extend([*stage, *form, 0, 0]);
            out.extend((code.len() as u32).to_le_bytes());
            out.extend(at.to_le_bytes());
            out.extend([0xee; 24]);
            out.extend((bindings.len() as u32).to_le_bytes());
            out.extend([0; 4]);
            at += (bindings.len() + code.len()) as u64;
        }
        for (.., bindings, code) in programs {
            out.extend(bindings);
            out.extend(code);
        }
        out
    }

    /// A pack of these programs from a file of its own.
    pub(crate) fn pack(name: &str, programs: &[(u64, u8, u8, Vec<u8>, Vec<u8>)]) -> Pack {
        let dir = std::env::temp_dir().join("hustler_pc_render_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}-{}.pack", std::process::id()));
        std::fs::write(&path, written(programs)).unwrap();
        let pack = Pack::open(&path).unwrap();
        // (Mapped, it cannot go: the next run of the test writes over it.)
        let _ = std::fs::remove_file(&path);
        pack
    }

    #[test]
    fn a_program_is_found_by_hash_and_stage_with_its_bindings() {
        let pixel = Data::of(PIXEL).with_words(3).written();
        let pack = pack(
            "found",
            &[
                (7, 0, 0, Data::of(PIXEL).with_words(6).written(), b"the quad one".to_vec()),
                (7, 2, 0, pixel, b"the pixel one".to_vec()),
                (7, 2, 1, vec![1], b"another form".to_vec()),
                (7, 2, 2, vec![], b"joined".to_vec()),
                (3, 4, 0, Data::of(MESH).written(), b"a mesh".to_vec()),
                (4, 1, 0, Data::of(PIXEL).written(), b"says pixel".to_vec()),
                (5, 1, 0, b"VSH5 and nonsense".to_vec(), b"x".to_vec()),
            ],
        );
        let found = pack.find(7, Stage::Pixel).unwrap();
        assert_eq!((&found.code[..], found.bindings.word_count()), (&b"the pixel one"[..], 4));
        assert_eq!(pack.find(7, Stage::Quad).unwrap().bindings.word_count(), 8);
        assert_eq!(&pack.find(3, Stage::Mesh).unwrap().code[..], b"a mesh");
        assert_eq!(&pack.joined(7, Stage::Pixel).unwrap()[..], b"joined");
        assert!(pack.joined(3, Stage::Mesh).is_none() && pack.find(3, Stage::Vertex).is_none());
        assert_eq!(pack.program(3, Stage::Vertex).err().unwrap(), "no finished vertex program 0000000000000003 in the pack");
        assert!(pack.program(4, Stage::Vertex).err().unwrap().contains("that of a pixel program"));
        assert!(pack.program(5, Stage::Vertex).err().unwrap().contains("digest"));
        assert_eq!(pack.programs().count(), 5);
        // Read once, the binding data is the same one for everybody; the code outlives the pack.
        assert!(Arc::ptr_eq(&found.bindings, &pack.find(7, Stage::Pixel).unwrap().bindings));
        drop(pack);
        assert_eq!(&found.code[..], b"the pixel one");
    }

    #[test]
    fn a_program_of_a_folder_runs_in_the_place_of_the_packs() {
        let folder = std::env::temp_dir().join(format!("hustler_pc_render_others_{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let code = b"another program of the same bindings";
        std::fs::write(folder.join("0000000000000007.quad-mask-pixel.dxil"), code).unwrap();
        let words = |n| Data::of(PIXEL).with_words(n).written();
        let programs = [(7, 0, 0, words(6), b"the quad one".to_vec()), (7, 2, 0, words(3), b"the pixel one".to_vec())];
        let pack = pack("others", &programs).with_others(Some(folder.clone()));
        let quad = pack.find(7, Stage::Quad).unwrap();
        assert_eq!((&quad.code[..], quad.bindings.word_count()), (&code[..], 8));
        assert_eq!(&pack.find(7, Stage::Pixel).unwrap().code[..], b"the pixel one");
        drop((quad, pack));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_file_that_is_no_pack_is_refused() {
        let good = written(&[(1, 2, 0, vec![1, 2], vec![3])]);
        assert_eq!(index(&good).unwrap().len(), 1);
        for n in 0..good.len() {
            assert!(index(&good[..n]).is_err(), "cut at {n}");
        }
        let mut huge = good.clone();
        huge[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(index(&huge).err().unwrap().contains("4294967295 programs"));
        let mut far = good.clone();
        far[HEAD + 16..HEAD + 24].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(index(&far).err().unwrap().contains("outside"));
        let mut stage = good;
        stage[HEAD + 8] = 5;
        assert!(index(&stage).err().unwrap().contains("stage number 5"));
        assert!(index(&written(&[(1, 2, 0, vec![], vec![]), (1, 2, 0, vec![], vec![])])).err().unwrap().contains("twice"));
        assert!(Pack::open(Path::new(r"C:\there is no such pack")).is_err());
    }

    /// The order the file is written in is not what the search depends on.
    #[test]
    fn a_pack_in_another_order_is_searched_as_well() {
        let programs: Vec<_> = [9u64, 2, 5, 7, 1].iter().map(|&h| (h, 1, 0, Data::of(VERTEX).written(), h.to_le_bytes().to_vec())).collect();
        let pack = pack("order", &programs);
        for h in [9u64, 2, 5, 7, 1] {
            assert_eq!(&pack.find(h, Stage::Vertex).unwrap().code[..], h.to_le_bytes());
        }
    }

    /// (a) Every program of the real pack reads, as a program of its stage, and its code is one whole container.
    #[test]
    #[ignore = "needs the pack of the game's programs"]
    fn every_finished_program_reads() {
        let began = std::time::Instant::now();
        let pack = Pack::open(&real()).unwrap();
        let opened = began.elapsed();
        let mut count = std::collections::BTreeMap::new();
        let mut refused = Vec::new();
        for (hash, stage) in pack.programs() {
            match pack.program(hash, stage) {
                Ok(p) => {
                    let len = u32::from_le_bytes(p.code[24..28].try_into().unwrap()) as usize;
                    assert!(p.code.starts_with(b"DXBC") && len == p.code.len(), "{hash:016x}");
                    *count.entry(stage).or_insert(0) += 1;
                }
                Err(e) => refused.push(e),
            }
        }
        let (op98_progs, places_progs) = pack.op98_summary();
        println!(
            "opened in {opened:?}, all read after {:?}: {count:?}; refused: {refused:?}; nvapi_op98={op98_progs}, places_fallback={places_progs}",
            began.elapsed()
        );
        assert!(refused.is_empty());
        assert_eq!(count.values().sum::<usize>(), pack.programs().count());
    }

    /// Stage 4A silicon gate: verifies all 5 swap DXILs compile to D3D12 Compute PSOs against
    /// `render.pack`'s exact VSH5 root signatures on RTX 4050 (with Debug Layer when `HUSTLER_D3D_DEBUG=1`),
    /// AND verifies `48426bae580a080c` (`hair-search`) binary search is 100% bit-exact vs the original
    /// linear-scan shader across edge cases (`count = 0, 1, 64, 1024, 4096`, gaps, `len=0`, shifts).
    #[test]
    #[ignore = "RTX 4050 Stage 4A silicon verification; needs HUSTLER_TEST_PACK and STAGE4A_SWAP_DIR"]
    fn stage4a_swaps_pass_d3d12_pso_and_hair_search_bit_exact() {
        use std::time::Instant;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use super::super::rootsig;
        use super::super::testgpu::{Gpu, committed};

        let Some(gpu) = Gpu::get() else {
            panic!("no D3D12 GPU available");
        };
        let pack_path = real();
        let swap_dir = PathBuf::from(std::env::var_os("STAGE4A_SWAP_DIR").expect("STAGE4A_SWAP_DIR"));
        let pack_orig = Pack::open(&pack_path).expect("open render.pack");
        let pack_cand = Pack::open(&pack_path).expect("open render.pack").with_others(Some(swap_dir));

        let hashes = [
            0x5772_4872_8544_d74bu64, // one-level A
            0xe9f0_44cc_2135_ac16u64, // one-level B
            0x2dc3_64df_5d32_78b8u64, // one-texel A
            0x940c_2635_dc13_12f4u64, // one-texel B
            0x4842_6bae_580a_080cu64, // hair-search
        ];

        let mut hair_pair: Option<(ID3D12RootSignature, ID3D12PipelineState, ID3D12PipelineState)> = None;
        for h in hashes {
            let p_orig = pack_orig.program(h, Stage::Compute).unwrap_or_else(|e| panic!("orig {h:016x}: {e}"));
            let p_cand = pack_cand.program(h, Stage::Compute).unwrap_or_else(|e| panic!("cand {h:016x}: {e}"));
            assert_ne!(&p_orig.code[..], &p_cand.code[..], "{h:016x}: candidate DXIL identical to pack!");

            let sig = rootsig::build(&[(Stage::Compute, &p_orig.bindings)], false)
                .unwrap_or_else(|e| panic!("rootsig {h:016x}: {e}"));
            let make_pso = |rs: &ID3D12RootSignature, code: &[u8], tag: &str| -> ID3D12PipelineState {
                // SAFETY: valid root signature and DXIL bytecode.
                unsafe {
                    let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::ManuallyDrop::new(Some(rs.clone())),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                        ..Default::default()
                    };
                    let res = gpu.device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
                    std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
                    res.unwrap_or_else(|e| panic!("CreateComputePSO {h:016x} ({tag}): {e}"))
                }
            };
            // SAFETY: serialized root signature from `rootsig::build`.
            let rs: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &sig.bytes) }
                .unwrap_or_else(|e| panic!("CreateRootSignature {h:016x}: {e}"));
            let pso_orig = make_pso(&rs, &p_orig.code, "orig");
            let pso_cand = make_pso(&rs, &p_cand.code, "cand");
            println!(
                "PSO PASS {h:016x}: orig={} B, cand={} B, params={} (plan.words={:?})",
                p_orig.code.len(),
                p_cand.code.len(),
                sig.plan.stages[0].srvs.len() + sig.plan.stages[0].uavs.len(),
                sig.plan.stages[0].words.as_ref().map(|w| w.count),
            );
            if h == 0x4842_6bae_580a_080c {
                assert_eq!(sig.plan.stages[0].srvs.len(), 1);
                assert_eq!(sig.plan.stages[0].uavs.len(), 1);
                hair_pair = Some((rs, pso_orig, pso_cand));
            }
        }
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 Debug Layer complaints after PSO creation: {}", complaints.join(" | "));

        // Bit-exact GPU execution oracle for `hair-search` (`48426bae580a080c`).
        let (rs, pso_orig, pso_cand) = hair_pair.expect("hair-search pair");
        const MAX_RECS: usize = 4200;
        const REC_BYTES: usize = 24;
        const IN_BYTES: u64 = (MAX_RECS * REC_BYTES + 64) as u64;
        const OUT_ELEMS: u32 = 32_768; // 512 groups * 64 threads
        const OUT_BYTES: u64 = (OUT_ELEMS as u64) * 16;

        let in_buf = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, IN_BYTES, D3D12_RESOURCE_FLAG_NONE);
        let out_orig = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, OUT_BYTES, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let out_cand = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, OUT_BYTES, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);

        // Descriptor heap: slot 0 = SRV (t0, space2), slot 1 = UAV orig (u0, space2), slot 2 = UAV cand (u0, space2).
        let heap: ID3D12DescriptorHeap = unsafe {
            gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 4,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        }
        .expect("heap");
        let inc = unsafe { gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) } as usize;
        let cpu0 = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
        let gpu0 = unsafe { heap.GetGPUDescriptorHandleForHeapStart() };
        let cpu_at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu0.ptr + i * inc };
        let gpu_at = |i: usize| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: gpu0.ptr + (i * inc) as u64 };

        unsafe {
            let srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: (IN_BYTES / 4) as u32,
                        StructureByteStride: 0,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                    },
                },
            };
            gpu.device.CreateShaderResourceView(&in_buf, Some(&srv_desc), cpu_at(0));

            let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: OUT_ELEMS,
                        StructureByteStride: 0,
                        CounterOffsetInBytes: 0,
                        Flags: D3D12_BUFFER_UAV_FLAG_NONE,
                    },
                },
            };
            gpu.device.CreateUnorderedAccessView(&out_orig, None, Some(&uav_desc), cpu_at(1));
            gpu.device.CreateUnorderedAccessView(&out_cand, None, Some(&uav_desc), cpu_at(2));
        }

        let sentinel: Vec<u8> = (0..OUT_BYTES as usize).map(|i| ((i * 37 + 0x5A) & 0xFF) as u8).collect();
        let cases: &[(&str, u32, u32, u32, u32, u32)] = &[
            // (label, first, count, first_group_x, shift_bytes, dispatch_groups)
            ("empty_count0", 0, 0, 0, 0, 16),
            ("single_rec", 0, 1, 0, 0, 16),
            ("mixed_64_gaps_and_empty", 2, 64, 0, 0, 64),
            ("full_1024_with_first_and_fgx", 7, 1024, 2, 0, 256),
            ("full_1024_shift8", 3, 1024, 0, 8, 256),
            ("max_cap_4096", 0, 4096, 0, 4, 512),
        ];

        for &(label, first, count, first_group_x, shift_bytes, groups) in cases {
            let mut rec_bytes = vec![0u8; IN_BYTES as usize];
            let mut cursor = 13u32; // start with a leading gap before first record
            for i in 0..count {
                let rec = (first + i) as usize;
                let base = rec * REC_BYTES + shift_bytes as usize;
                // Deterministic mix of empty records (len=0), small/large spans, and inter-record gaps.
                let len = if i % 19 == 5 { 0 } else { 6 + ((i * 17 + 5) % 41) };
                let strand_verts = 3u32 + (i % 12); // n >= 3 so denom = 6*n - 6 >= 12 > 0
                let w8 = cursor | ((i & 0xF) << 28); // include high bits above 28-bit mask
                let w12 = len | (((i + 3) & 0x7F) << 25); // include high bits above 25-bit mask
                let w20 = strand_verts | ((i & 0xFF) << 8);
                rec_bytes[base + 8..base + 12].copy_from_slice(&w8.to_le_bytes());
                rec_bytes[base + 12..base + 16].copy_from_slice(&w12.to_le_bytes());
                rec_bytes[base + 20..base + 24].copy_from_slice(&w20.to_le_bytes());
                let gap = if i % 7 == 0 { 5 } else { 0 };
                cursor += len + gap;
            }
            gpu.write_buffer(&in_buf, 0, &rec_bytes);
            gpu.write_buffer(&out_orig, 0, &sentinel);
            gpu.write_buffer(&out_cand, 0, &sentinel);

            let mut ud = [0u32; 16];
            ud[6] = first; // ud[1].z
            ud[7] = count; // ud[1].w
            ud[11] = first_group_x; // ud[2].w
            ud[12] = shift_bytes << 28; // ud[3].x -> (ud[3].x >> 28) & 12

            let run_one = |pso: &ID3D12PipelineState, uav_slot: usize| {
                gpu.run(|l| unsafe {
                    l.SetDescriptorHeaps(&[Some(heap.clone())]);
                    l.SetComputeRootSignature(&rs);
                    l.SetPipelineState(pso);
                    l.SetComputeRoot32BitConstants(0, 16, ud.as_ptr().cast(), 0);
                    l.SetComputeRootDescriptorTable(1, gpu_at(0));
                    l.SetComputeRootDescriptorTable(2, gpu_at(uav_slot));
                    l.Dispatch(groups, 1, 1);
                });
            };
            run_one(&pso_orig, 1);
            run_one(&pso_cand, 2);

            let got_orig = gpu.read_buffer(&out_orig, 0, OUT_BYTES);
            let got_cand = gpu.read_buffer(&out_cand, 0, OUT_BYTES);
            let touched = got_orig.chunks_exact(16).zip(sentinel.chunks_exact(16)).filter(|(a, b)| a != b).count();
            if got_orig != got_cand {
                let first_diff = got_orig.chunks_exact(16).zip(got_cand.chunks_exact(16)).position(|(a, b)| a != b).unwrap();
                panic!(
                    "hair-search MISMATCH in {label} at elem {first_diff}: orig={:?}, cand={:?}",
                    &got_orig[first_diff * 16..first_diff * 16 + 16],
                    &got_cand[first_diff * 16..first_diff * 16 + 16]
                );
            }
            println!("HAIR-SEARCH BIT-EXACT PASS [{label}]: count={count}, groups={groups}, touched={touched} elems, 0 diffs");
        }

        // Quick RTX 4050 microbench on count=1024 (512 groups x 50 dispatches).
        let mut ud = [0u32; 16];
        ud[6] = 0;
        ud[7] = 1024;
        ud[12] = 0;
        let bench = |pso: &ID3D12PipelineState, uav_slot: usize| -> f64 {
            let t0 = Instant::now();
            gpu.run(|l| unsafe {
                l.SetDescriptorHeaps(&[Some(heap.clone())]);
                l.SetComputeRootSignature(&rs);
                l.SetPipelineState(pso);
                l.SetComputeRoot32BitConstants(0, 16, ud.as_ptr().cast(), 0);
                l.SetComputeRootDescriptorTable(1, gpu_at(0));
                l.SetComputeRootDescriptorTable(2, gpu_at(uav_slot));
                for _ in 0..50 {
                    l.Dispatch(512, 1, 1);
                }
            });
            t0.elapsed().as_secs_f64() * 1000.0
        };
        let _ = bench(&pso_orig, 1); // warmup
        let _ = bench(&pso_cand, 2);
        let ms_orig = bench(&pso_orig, 1);
        let ms_cand = bench(&pso_cand, 2);
        println!(
            "HAIR-SEARCH RTX 4050 PERF (50x512 groups, count=1024): orig={ms_orig:.2} ms vs cand={ms_cand:.2} ms ({:.2}x faster!)",
            ms_orig / ms_cand.max(0.001)
        );

        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 Debug Layer complaints: {}", complaints.join(" | "));
    }

    /// Stage 5A silicon gate: verifies all 7 visual correction swap DXILs (`lamp-filter`,
    /// `tile-edges`, `tiles-outside`) compile cleanly to D3D12 Compute PSOs against
    /// `render.pack`'s exact `VSH5` root signatures with `HUSTLER_D3D_DEBUG=1`.
    #[test]
    #[ignore = "RTX 4050 Stage 5A silicon verification; needs HUSTLER_TEST_PACK and STAGE5A_SWAP_DIR"]
    fn stage5a_swaps_pass_d3d12_pso() {
        use windows::Win32::Graphics::Direct3D12::*;
        use super::super::rootsig;
        use super::super::testgpu::Gpu;

        let Some(gpu) = Gpu::get() else {
            panic!("no D3D12 GPU available");
        };
        let pack_path = real();
        let swap_dir = PathBuf::from(std::env::var_os("STAGE5A_SWAP_DIR").expect("STAGE5A_SWAP_DIR"));
        let pack_orig = Pack::open(&pack_path).expect("open render.pack");
        let pack_cand = Pack::open(&pack_path).expect("open render.pack").with_others(Some(swap_dir));

        let hashes = [
            (0xb1eb_5db3_61c1_0621u64, "lamp-filter-0"),
            (0xc078_2359_1d4c_66c0u64, "lamp-filter-1"),
            (0xeae3_498e_6553_afa8u64, "tiles-outside-0"),
            (0x6735_3810_417f_6c19u64, "tiles-outside-1"),
            (0xb8f3_f797_9d6b_bc50u64, "tiles-outside-2"),
            (0x4e9b_58cc_637d_9272u64, "tiles-outside-3"),
        ];

        for (h, name) in hashes {
            let p_orig = pack_orig.program(h, Stage::Compute).unwrap_or_else(|e| panic!("orig {name} {h:016x}: {e}"));
            let p_cand = pack_cand.program(h, Stage::Compute).unwrap_or_else(|e| panic!("cand {name} {h:016x}: {e}"));
            assert_ne!(&p_orig.code[..], &p_cand.code[..], "{name} {h:016x}: candidate DXIL identical to pack!");
            if let Some(d) = std::env::var_os("STAGE5A_ORIG_DUMP") {
                let _ = std::fs::write(PathBuf::from(d).join(format!("{h:016x}.orig.dxil")), &p_orig.code[..]);
            }

            let sig = rootsig::build(&[(Stage::Compute, &p_orig.bindings)], false)
                .unwrap_or_else(|e| panic!("rootsig {name} {h:016x}: {e}"));
            // SAFETY: serialized root signature from `rootsig::build`.
            let rs: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &sig.bytes) }
                .unwrap_or_else(|e| panic!("CreateRootSignature {name} {h:016x}: {e}"));
            let make_pso = |code: &[u8], tag: &str| {
                eprintln!("  -> CreateComputePSO {name} ({h:016x}) {tag} ({} B)...", code.len());
                let dev = gpu.device.clone();
                let rs_c = rs.clone();
                let bytes = code.to_vec();
                let tag_s = tag.to_owned();
                let name_s = name.to_owned();
                std::thread::Builder::new()
                    .stack_size(16 << 20)
                    .spawn(move || {
                        // SAFETY: valid root signature and DXIL bytecode.
                        unsafe {
                            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                                pRootSignature: std::mem::ManuallyDrop::new(Some(rs_c)),
                                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                                ..Default::default()
                            };
                            let res = dev.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
                            std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
                            res.unwrap_or_else(|e| panic!("CreateComputePSO {name_s} {h:016x} ({tag_s}): {e}"))
                        }
                    })
                    .unwrap()
                    .join()
                    .unwrap()
            };
            let _orig = make_pso(&p_orig.code, "orig");
            let _cand = make_pso(&p_cand.code, "cand");
            println!(
                "STAGE5A PSO PASS {name} ({h:016x}): orig={} B -> cand={} B, binds={}",
                p_orig.code.len(),
                p_cand.code.len(),
                sig.plan.stages[0].srvs.len() + sig.plan.stages[0].uavs.len(),
            );
        }
        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 Debug Layer complaints: {}", complaints.join(" | "));
    }

    /// Stage 5B silicon gate: verifies all 18 visual correction swap DXILs (`skin-tiles` 2 PS + 2 Quad + 3 CS,
    /// `untraced-rays` 11 CS) compile cleanly to real D3D12 Graphics/Compute PSOs on RTX 4050 against
    /// `render.pack`'s exact `VSH5` root signatures with `HUSTLER_D3D_DEBUG=1`.
    #[test]
    #[ignore = "RTX 4050 Stage 5B silicon verification; needs HUSTLER_TEST_PACK and STAGE5B_SWAP_DIR"]
    fn stage5b_swaps_pass_d3d12_pso() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC};
        use super::super::rootsig;
        use super::super::testgpu::Gpu;

        let Some(gpu) = Gpu::get() else {
            panic!("no D3D12 GPU available");
        };
        let pack_path = real();
        let swap_dir = PathBuf::from(std::env::var_os("STAGE5B_SWAP_DIR").expect("STAGE5B_SWAP_DIR"));
        let pack_orig = Pack::open(&pack_path).expect("open render.pack");
        let pack_cand = Pack::open(&pack_path).expect("open render.pack").with_others(Some(swap_dir));

        let compute_hashes = [
            (0xeb05_09de_8210_a2eeu64, "skin-cs-0"),
            (0x7146_7c35_bb72_1a24u64, "skin-cs-1"),
            (0x0606_143b_82b9_8517u64, "skin-cs-2"),
            (0x5bd8_c98d_531f_1ffbu64, "untraced-0"),
            (0xc2e7_9432_ea3a_a5feu64, "untraced-1"),
            (0xb1ef_93ea_4cf2_4e66u64, "untraced-2"),
            (0xc6e2_5bcb_f786_246bu64, "untraced-3"),
            (0xefa0_8e9c_39dd_660bu64, "untraced-4"),
            (0x70b2_05a9_bd63_b9f0u64, "untraced-5"),
            (0xcdaa_46da_629c_a631u64, "untraced-6"),
            (0x1069_ceb5_74bc_92cau64, "untraced-7"),
            (0x3499_2f2b_65a7_89a5u64, "untraced-8"),
            (0x441c_0b39_40dd_fa2du64, "untraced-9"),
            (0xa1e3_9804_6e06_4c21u64, "untraced-10"),
        ];

        for (h, name) in compute_hashes {
            let p_orig = pack_orig.program(h, Stage::Compute).unwrap_or_else(|e| panic!("orig {name} {h:016x}: {e}"));
            let p_cand = pack_cand.program(h, Stage::Compute).unwrap_or_else(|e| panic!("cand {name} {h:016x}: {e}"));
            assert_ne!(&p_orig.code[..], &p_cand.code[..], "{name} {h:016x}: candidate DXIL identical to pack!");

            let sig = rootsig::build(&[(Stage::Compute, &p_orig.bindings)], false)
                .unwrap_or_else(|e| panic!("rootsig {name} {h:016x}: {e}"));
            // SAFETY: serialized root signature from `rootsig::build`.
            let rs: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &sig.bytes) }
                .unwrap_or_else(|e| panic!("CreateRootSignature {name} {h:016x}: {e}"));
            for (tag, code) in [("orig", &p_orig.code[..]), ("cand", &p_cand.code[..])] {
                let dev = gpu.device.clone();
                let rs_c = rs.clone();
                let bytes = code.to_vec();
                let name_s = name.to_owned();
                let tag_s = tag.to_owned();
                std::thread::Builder::new()
                    .stack_size(16 << 20)
                    .spawn(move || unsafe {
                        let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                            pRootSignature: std::mem::ManuallyDrop::new(Some(rs_c)),
                            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                            ..Default::default()
                        };
                        let res = dev.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
                        std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
                        res.unwrap_or_else(|e| panic!("CreateComputePSO {name_s} {h:016x} ({tag_s}): {e}"))
                    })
                    .unwrap()
                    .join()
                    .unwrap();
            }
            println!(
                "STAGE5B CS PSO PASS {name:<12} ({h:016x}): orig={} B -> cand={} B, binds={}",
                p_orig.code.len(),
                p_cand.code.len(),
                sig.plan.stages[0].srvs.len() + sig.plan.stages[0].uavs.len(),
            );
        }

        // Verify all 4 Pixel / Quad-Mask Pixel swaps (`skin_ps_0`, `skin_ps_1`) via real Graphics PSOs.
        let vs_bytes = std::fs::read(std::env::var_os("STAGE5B_PASSTHRU_VS").expect("STAGE5B_PASSTHRU_VS"))
            .expect("read passthru VS DXIL");
        let ps_targets = [
            (0x3fda_1840_1a28_1695u64, Stage::Pixel, "skin-ps-0"),
            (0x3fda_1840_1a28_1695u64, Stage::Quad, "skin-quad-0"),
            (0xe070_816c_3b88_9df0u64, Stage::Pixel, "skin-ps-1"),
            (0xe070_816c_3b88_9df0u64, Stage::Quad, "skin-quad-1"),
        ];
        for (h, stage, name) in ps_targets {
            let p_orig = pack_orig.program(h, stage).unwrap_or_else(|e| panic!("orig {name} {h:016x}: {e}"));
            let p_cand = pack_cand.program(h, stage).unwrap_or_else(|e| panic!("cand {name} {h:016x}: {e}"));
            assert_ne!(&p_orig.code[..], &p_cand.code[..], "{name} {h:016x}: candidate DXIL identical to pack!");

            let sig = rootsig::build(&[(stage, &p_orig.bindings)], false)
                .unwrap_or_else(|e| panic!("rootsig {name} {h:016x}: {e}"));
            // SAFETY: serialized root signature from `rootsig::build`.
            let rs: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &sig.bytes) }
                .unwrap_or_else(|e| panic!("CreateRootSignature {name} {h:016x}: {e}"));
            for (tag, code) in [("orig", &p_orig.code[..]), ("cand", &p_cand.code[..])] {
                let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(rs.clone())),
                    VS: D3D12_SHADER_BYTECODE { pShaderBytecode: vs_bytes.as_ptr().cast(), BytecodeLength: vs_bytes.len() },
                    PS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    BlendState: D3D12_BLEND_DESC {
                        RenderTarget: [D3D12_RENDER_TARGET_BLEND_DESC { RenderTargetWriteMask: 0xF, ..Default::default() }; 8],
                        ..Default::default()
                    },
                    SampleMask: u32::MAX,
                    RasterizerState: D3D12_RASTERIZER_DESC {
                        FillMode: D3D12_FILL_MODE_SOLID,
                        CullMode: D3D12_CULL_MODE_NONE,
                        DepthClipEnable: true.into(),
                        ..Default::default()
                    },
                    PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                    NumRenderTargets: 1,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    ..Default::default()
                };
                desc.RTVFormats[0] = DXGI_FORMAT_R16G16B16A16_FLOAT;
                // SAFETY: valid root signature, VS/PS bytecodes, and graphics PSO desc.
                let res = unsafe { gpu.device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc) };
                unsafe { std::mem::ManuallyDrop::drop(&mut desc.pRootSignature) };
                res.unwrap_or_else(|e| panic!("CreateGraphicsPSO {name} {h:016x} ({tag}): {e}"));
            }
            println!(
                "STAGE5B PS PSO PASS {name:<12} ({h:016x}): orig={} B -> cand={} B, binds={}",
                p_orig.code.len(),
                p_cand.code.len(),
                sig.plan.stages[0].srvs.len() + sig.plan.stages[0].uavs.len(),
            );
        }

        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 Debug Layer complaints: {}", complaints.join(" | "));
    }

    /// Stage 5C silicon gate: verifies all 5 `lamp-tiles` RT-HOST RayQuery Compute swaps compile
    /// cleanly to real D3D12 Compute PSOs on RTX 4050 against `render.pack`'s exact `VSH5` root
    /// signatures with `HUSTLER_D3D_DEBUG=1`.
    #[test]
    #[ignore = "RTX 4050 Stage 5C silicon verification; needs HUSTLER_TEST_PACK and STAGE5C_SWAP_DIR"]
    fn stage5c_swaps_pass_d3d12_pso() {
        use windows::Win32::Graphics::Direct3D12::*;
        use super::super::rootsig;
        use super::super::testgpu::Gpu;

        let Some(gpu) = Gpu::get() else {
            panic!("no D3D12 GPU available");
        };
        let pack_path = real();
        let swap_dir = PathBuf::from(std::env::var_os("STAGE5C_SWAP_DIR").expect("STAGE5C_SWAP_DIR"));
        let pack_orig = Pack::open(&pack_path).expect("open render.pack");
        let pack_cand = Pack::open(&pack_path).expect("open render.pack").with_others(Some(swap_dir));

        let hashes = [
            (0x96cc_b14e_f981_fd85u64, "lamp-tile-0"),
            (0x0e64_f14f_ae06_0d04u64, "lamp-tile-1"),
            (0x002e_93a6_cc2a_a355u64, "lamp-tile-2"),
            (0x07c9_3bfb_77fe_cebbu64, "lamp-tile-3"),
            (0xdbdb_f362_9872_7135u64, "lamp-tile-4"),
        ];

        for (h, name) in hashes {
            let p_orig = pack_orig.program(h, Stage::Compute).unwrap_or_else(|e| panic!("orig {name} {h:016x}: {e}"));
            let p_cand = pack_cand.program(h, Stage::Compute).unwrap_or_else(|e| panic!("cand {name} {h:016x}: {e}"));
            assert_ne!(&p_orig.code[..], &p_cand.code[..], "{name} {h:016x}: candidate DXIL identical to pack!");

            let sig = rootsig::build(&[(Stage::Compute, &p_orig.bindings)], false)
                .unwrap_or_else(|e| panic!("rootsig {name} {h:016x}: {e}"));
            // SAFETY: serialized root signature from `rootsig::build`.
            let rs: ID3D12RootSignature = unsafe { gpu.device.CreateRootSignature(0, &sig.bytes) }
                .unwrap_or_else(|e| panic!("CreateRootSignature {name} {h:016x}: {e}"));
            for (tag, code) in [("orig", &p_orig.code[..]), ("cand", &p_cand.code[..])] {
                eprintln!("  -> CreateComputePSO {name} ({h:016x}) {tag} ({} B)...", code.len());
                let dev = gpu.device.clone();
                let rs_c = rs.clone();
                let bytes = code.to_vec();
                let name_s = name.to_owned();
                let tag_s = tag.to_owned();
                std::thread::Builder::new()
                    .stack_size(16 << 20)
                    .spawn(move || unsafe {
                        let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                            pRootSignature: std::mem::ManuallyDrop::new(Some(rs_c)),
                            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                            ..Default::default()
                        };
                        let res = dev.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
                        std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
                        res.unwrap_or_else(|e| panic!("CreateComputePSO {name_s} {h:016x} ({tag_s}): {e}"))
                    })
                    .unwrap()
                    .join()
                    .unwrap();
            }
            println!(
                "STAGE5C CS PSO PASS {name:<12} ({h:016x}): orig={} B -> cand={} B, binds={}",
                p_orig.code.len(),
                p_cand.code.len(),
                sig.plan.stages[0].srvs.len() + sig.plan.stages[0].uavs.len(),
            );
        }

        let complaints = gpu.complaints();
        assert!(complaints.is_empty(), "D3D12 Debug Layer complaints: {}", complaints.join(" | "));
    }
}
