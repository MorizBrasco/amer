//! `render.pack`: the finished PC programs of the whole game in one file. `crates/hustler-pc/src/render/pack.rs` reads it.
//!
//! All numbers little endian: `HUSTLER2`, the number of programs (u32), nought (u32); for each program 56 bytes, by rising key: hash (u64), stage (u8, the
//! order of [`STAGES`]), form (u8), nought (u16), length of the code (u32), place in the file (u64), 16 bytes that mark which bindings it was written
//! for, the first eight of its code's BLAKE3, length of the binding data (u32), nought (u32); then for each its binding data and its code.
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};

pub const TAG: &[u8; 8] = b"HUSTLER2";
const HEAD: usize = 16;
const ENTRY: usize = 56;
/// A pixel program that covers one pixel of each four is a kind of its own.
pub const STAGES: [&str; 5] = ["quad", "vertex", "pixel", "compute", "mesh"];
/// The list of an unpacked pack.
pub const INDEX: &str = "index.txt";

/// Hash of the console's program, stage, form (0: as it is).
pub type Key = (u64, u8, u8);

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: Key,
    pub mark: [u8; 16],
    check: [u8; 8],
    at: u64,
    pub bindings: u32,
    pub code: u32,
}

pub struct Pack {
    file: File,
    pub entries: Vec<Entry>,
}

type Result<T> = std::result::Result<T, String>;

pub fn at<E: std::fmt::Display>(path: &Path) -> impl FnOnce(E) -> String + '_ {
    move |e| format!("{}: {e}", path.display())
}

fn number<const N: usize>(from: &[u8]) -> u64 {
    from[..N].iter().rev().fold(0, |n, &b| n << 8 | u64::from(b))
}

fn check_of(code: &[u8]) -> [u8; 8] {
    *blake3::hash(code).as_bytes().first_chunk().expect("thirty-two are more")
}

/// Whether this is one whole DXIL container.
fn container(code: &[u8]) -> bool {
    code.len() >= 32 && code.starts_with(b"DXBC") && number::<4>(&code[24..]) == code.len() as u64
}

/// `0123456789abcdef.pixel`, and the form behind it if it is another than the usual.
pub fn name(key: Key) -> String {
    let stage = STAGES[usize::from(key.1)];
    if key.2 == 0 { format!("{:016x}.{stage}", key.0) } else { format!("{:016x}.{stage}.form{}", key.0, key.2) }
}

/// The key a name stands for. (What comes behind it, such as `.dxil`, does not count.)
pub fn key(name: &str) -> Option<Key> {
    let mut parts = name.split('.');
    let hash = parts.next().filter(|h| h.len() == 16).and_then(|h| u64::from_str_radix(h, 16).ok())?;
    let stage = parts.next().and_then(|s| STAGES.iter().position(|&of| of == s))? as u8;
    let form = parts.next().and_then(|f| f.strip_prefix("form")).map_or(Some(0), |f| f.parse().ok())?;
    Some((hash, stage, form))
}

impl Pack {
    pub fn open(path: &Path) -> Result<Pack> {
        let file = File::open(path).map_err(at(path))?;
        let len = file.metadata().map_err(at(path))?.len();
        let read = |from: u64, n: usize| {
            let mut bytes = vec![0; n];
            read(&file, &mut bytes, from).map_err(at(path)).map(|()| bytes)
        };
        let head = read(0, HEAD)?;
        if !head.starts_with(TAG) {
            return Err(format!("{}: this is no pack of programs", path.display()));
        }
        let count = number::<4>(&head[8..]) as usize;
        if (HEAD + ENTRY * count) as u64 > len {
            return Err(format!("{}: it ends in the middle of its list", path.display()));
        }
        let list = read(HEAD as u64, ENTRY * count)?;
        let mut entries = Vec::with_capacity(count);
        for e in list.chunks_exact(ENTRY) {
            let one = Entry {
                key: (number::<8>(e), e[8], e[9]),
                code: number::<4>(&e[12..]) as u32,
                at: number::<8>(&e[16..]),
                mark: *e[24..].first_chunk().expect("a whole entry"),
                check: *e[40..].first_chunk().expect("a whole entry"),
                bindings: number::<4>(&e[48..]) as u32,
            };
            if usize::from(one.key.1) >= STAGES.len() {
                return Err(format!("{}: {:016x} is of a stage nobody knows ({})", path.display(), one.key.0, one.key.1));
            }
            if one.at + u64::from(one.bindings) + u64::from(one.code) > len {
                return Err(format!("{}: {} lies behind the file's end", path.display(), name(one.key)));
            }
            entries.push(one);
        }
        Ok(Pack { file, entries })
    }

    /// The binding data and the code of a program, if they are what was packed.
    pub fn read(&self, e: &Entry) -> Result<(Vec<u8>, Vec<u8>)> {
        let mut bindings = vec![0; (e.bindings + e.code) as usize];
        read(&self.file, &mut bindings, e.at).map_err(|why| format!("{}: {why}", name(e.key)))?;
        let code = bindings.split_off(e.bindings as usize);
        if !code.starts_with(b"DXBC") {
            return Err(format!("{}: there is no program where it should be", name(e.key)));
        }
        Ok((bindings, code))
    }

    /// Whether its code is what the pack's list says of it. (The game does not ask.)
    pub fn whole(&self, e: &Entry) -> Result<bool> {
        self.read(e).map(|(_, code)| check_of(&code) == e.check && container(&code))
    }

    pub fn has(&self, key: Key) -> bool {
        self.entries.iter().any(|e| e.key == key)
    }
}

fn read(file: &File, mut to: &mut [u8], mut from: u64) -> std::io::Result<()> {
    while !to.is_empty() {
        match file.seek_read(to, from)? {
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => (to, from) = (&mut to[n..], from + n as u64),
        }
    }
    Ok(())
}

/// Where a program comes from.
pub enum Source<'a> {
    In(&'a Pack, Entry),
    /// Its code, and its binding data (none: it has none).
    Files { code: PathBuf, bindings: Option<PathBuf>, mark: [u8; 16] },
}

impl Source<'_> {
    fn read(&self) -> Result<(Vec<u8>, Vec<u8>, [u8; 16])> {
        match self {
            Source::In(pack, e) => pack.read(e).map(|(bindings, code)| (bindings, code, e.mark)),
            Source::Files { code, bindings, mark } => {
                let bytes = std::fs::read(code).map_err(at(code))?;
                if !bytes.starts_with(b"DXBC") {
                    return Err(format!("{}: this is no DXIL container", code.display()));
                }
                let bindings = bindings.as_ref().map_or(Ok(Vec::new()), |b| std::fs::read(b).map_err(at(b)))?;
                Ok((bindings, bytes, *mark))
            }
        }
    }
}

/// Writes a pack; how many bytes it has. (Under another name until it is whole.)
pub fn write(to: &Path, programs: &BTreeMap<Key, Source<'_>>) -> Result<u64> {
    let new = to.with_extension("new");
    let mut out = BufWriter::with_capacity(1 << 20, File::create(&new).map_err(at(&new))?);
    let mut place = (HEAD + ENTRY * programs.len()) as u64;
    let mut list = Vec::with_capacity(place as usize);
    list.extend(TAG);
    list.extend((programs.len() as u32).to_le_bytes());
    list.extend([0; 4]);
    out.write_all(&vec![0; place as usize]).map_err(at(&new))?;
    for (key, source) in programs {
        let (bindings, code, mark) = source.read()?;
        list.extend(key.0.to_le_bytes());
        list.extend([key.1, key.2, 0, 0]);
        list.extend((code.len() as u32).to_le_bytes());
        list.extend(place.to_le_bytes());
        list.extend(mark);
        list.extend(check_of(&code));
        list.extend((bindings.len() as u32).to_le_bytes());
        list.extend([0; 4]);
        out.write_all(&bindings).and_then(|()| out.write_all(&code)).map_err(at(&new))?;
        place += (bindings.len() + code.len()) as u64;
    }
    out.seek(SeekFrom::Start(0)).and_then(|_| out.write_all(&list)).and_then(|()| out.flush()).map_err(at(&new))?;
    drop(out);
    std::fs::rename(&new, to).map_err(at(to))?;
    Ok(place)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn mark(text: &str) -> Option<[u8; 16]> {
    (text.len() == 32).then(|| u128::from_str_radix(text, 16).ok().map(u128::to_be_bytes))?
}

/// Every program as files in a folder by its stage: `<name>.dxil`, `<name>.bindings`; and [`INDEX`].
pub fn unpack(pack: &Pack, to: &Path) -> Result<()> {
    for stage in STAGES {
        std::fs::create_dir_all(to.join(stage)).map_err(at(to))?;
    }
    let mut index = String::from("# program, and the bindings it was written for (a program that is taken out of this list is not packed)\n");
    for e in &pack.entries {
        let (bindings, code) = pack.read(e)?;
        let file = to.join(STAGES[usize::from(e.key.1)]).join(name(e.key));
        let put = |end: &str, bytes: &[u8]| {
            let file = PathBuf::from(format!("{}.{end}", file.display()));
            std::fs::write(&file, bytes).map_err(at(&file))
        };
        put("dxil", &code)?;
        if !bindings.is_empty() {
            put("bindings", &bindings)?;
        }
        index += &format!("{} {}\n", name(e.key), hex(&e.mark));
    }
    let file = to.join(INDEX);
    std::fs::write(&file, index).map_err(at(&file))
}

/// The programs of an unpacked pack: those its list names.
pub fn unpacked(folder: &Path) -> Result<BTreeMap<Key, Source<'static>>> {
    let list = folder.join(INDEX);
    let text = std::fs::read_to_string(&list).map_err(at(&list))?;
    let mut programs = BTreeMap::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let mut words = line.split_whitespace();
        let of = words.next().and_then(key).ok_or_else(|| format!("{}: \"{line}\" names no program", list.display()))?;
        let mark = words.next().map_or(Some([0; 16]), mark).ok_or_else(|| format!("{}: \"{line}\" has no mark behind the program", list.display()))?;
        let file = folder.join(STAGES[usize::from(of.1)]).join(name(of));
        let [code, bindings] = ["dxil", "bindings"].map(|end| PathBuf::from(format!("{}.{end}", file.display())));
        let bindings = Some(bindings).filter(|b| b.exists());
        if programs.insert(of, Source::Files { code, bindings, mark }).is_some() {
            return Err(format!("{}: {} stands there twice", list.display(), name(of)));
        }
    }
    Ok(programs)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn folder(name: &str) -> PathBuf {
        let at = std::env::temp_dir().join(format!("packtool-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        std::fs::create_dir_all(&at).unwrap();
        at
    }

    pub fn code(of: &[u8]) -> Vec<u8> {
        let mut code = [b"DXBC".as_slice(), &[7; 20], &((32 + of.len()) as u32).to_le_bytes(), &[0; 4]].concat();
        code.extend(of);
        code
    }

    #[test]
    fn a_name_says_which_program_it_is() {
        for of in [(0x12, 2, 0), (u64::MAX, 4, 2), (7, 0, 16)] {
            assert_eq!(key(&name(of)), Some(of));
            assert_eq!(key(&format!("{}.dxil", name(of))), Some(of));
        }
        assert_eq!(name((0xab, 4, 2)), "00000000000000ab.mesh.form2");
        assert!(["12.pixel", "00000000000000ab.geometry", "00000000000000ab", "00000000000000ab.mesh.formx"].iter().all(|n| key(n).is_none()));
    }

    #[test]
    fn what_is_unpacked_packs_to_the_same_file() {
        let at = folder("again");
        let put = |n: &str, bytes: &[u8]| {
            std::fs::write(at.join(n), bytes).unwrap();
            at.join(n)
        };
        let (a, b, c, bind) = (put("a", &code(b"one")), put("b", &code(b"another")), put("c", &code(b"")), put("bind", b"what it reads"));
        let mut programs = BTreeMap::new();
        programs.insert((9, 4, 2), Source::Files { code: b, bindings: None, mark: [0; 16] });
        programs.insert((9, 4, 0), Source::Files { code: a.clone(), bindings: Some(bind), mark: [0xAB; 16] });
        programs.insert((7, 0, 0), Source::Files { code: c, bindings: None, mark: [1; 16] });
        let [first, second] = ["first.pack", "second.pack"].map(|n| at.join(n));
        let bytes = write(&first, &programs).unwrap();
        assert_eq!(bytes, first.metadata().unwrap().len());
        let pack = Pack::open(&first).unwrap();
        assert_eq!(pack.entries.iter().map(|e| e.key).collect::<Vec<_>>(), [(7, 0, 0), (9, 4, 0), (9, 4, 2)]);
        assert_eq!(pack.read(&pack.entries[1]).unwrap(), (b"what it reads".to_vec(), code(b"one")));

        let files = at.join("files");
        unpack(&pack, &files).unwrap();
        write(&second, &unpacked(&files).unwrap()).unwrap();
        assert_eq!(std::fs::read(&first).unwrap(), std::fs::read(&second).unwrap());

        // Another code under the same name, and one taken out of the list.
        std::fs::write(files.join(r"mesh\0000000000000009.mesh.dxil"), code(b"a better one")).unwrap();
        let list = std::fs::read_to_string(files.join(INDEX)).unwrap();
        std::fs::write(files.join(INDEX), list.lines().filter(|l| !l.contains("form2")).collect::<Vec<_>>().join("\r\n")).unwrap();
        write(&second, &unpacked(&files).unwrap()).unwrap();
        let other = Pack::open(&second).unwrap();
        assert_eq!(other.entries.len(), 2);
        assert_eq!(other.read(&other.entries[1]).unwrap(), (b"what it reads".to_vec(), code(b"a better one")));
        // Something else is no program, and a pack is not touched for that.
        std::fs::write(files.join(r"mesh\0000000000000009.mesh.dxil"), b"something else").unwrap();
        assert!(write(&second, &unpacked(&files).unwrap()).unwrap_err().contains("no DXIL container"));
        assert_eq!(Pack::open(&second).unwrap().entries, other.entries);
        drop((pack, other));
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn a_broken_pack_is_known() {
        let at = folder("broken");
        let one = at.join("one");
        std::fs::write(&one, code(b"some program")).unwrap();
        let file = at.join("a.pack");
        write(&file, &BTreeMap::from([((5, 3, 0), Source::Files { code: one, bindings: None, mark: [0; 16] })])).unwrap();
        let whole = std::fs::read(&file).unwrap();
        let broken = |bytes: &[u8]| {
            std::fs::write(&file, bytes).unwrap();
            Pack::open(&file).and_then(|p| p.read(&p.entries[0]).map(|_| ()))
        };
        assert_eq!(broken(&whole), Ok(()));
        let is_whole = || Pack::open(&file).and_then(|p| p.whole(&p.entries[0]));
        assert_eq!(is_whole(), Ok(true));
        let mut other = whole.clone();
        *other.last_mut().unwrap() ^= 1;
        assert_eq!((broken(&other), is_whole()), (Ok(()), Ok(false)));
        other[whole.len() - code(b"some program").len()] = 0;
        assert!(broken(&other).unwrap_err().contains("no program where"));
        assert!(broken(&whole[..whole.len() - 1]).unwrap_err().contains("behind the file's end"));
        assert!(broken(&whole[..40]).unwrap_err().contains("in the middle"));
        assert!(broken(b"VICPSOS1 and some more bytes").unwrap_err().contains("no pack"));
        let _ = std::fs::remove_dir_all(&at);
    }
}
