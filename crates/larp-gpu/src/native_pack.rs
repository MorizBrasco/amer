//! `native.pack`: the native programs of the whole game in one file of the replacements' folder.
//!
//! Nineteen thousand programs as files of their own would have to be listed, opened and read at every
//! start. Here only the list is read ([`Pack::open`], 48 bytes a program); a program's code is read when
//! its pipeline is made ([`Pack::code`]).
//!
//! A program can stand in it in several forms ([`Form`]), because the layer translates it in several: with
//! its hottest views bound directly, with nothing bound directly (a layout without room for them), and
//! with screen effects left out, and (12-19, M5) with its table reads decoded by the program itself from the
//! game's own records instead of read from lists (`LARP_DIRECT_TABLES`, bit 2 of the form byte). Each form carries the fingerprint of the bindings it was written for
//! (`crate::shader_replace::fingerprint`); it is used only where the translation binds just so.
//!
//! Before the code can stand what the host binds for it, as `crate::shader_cache` keeps it
//! (`shader_cache::interface`): with that the translator need not run for the program at all. It is bound
//! to the translator and its settings as a cached translation is; where they are others, the program is
//! translated and its fingerprint compared.
//!
//! The file, all numbers little endian: `HUSTLER2`, the number of programs (u32), nought (u32), then for
//! each program, in the order of its key: hash (u64), stage (u8, the place in `shader_replace::STAGES`),
//! form (u8), nought (u16), length of the code (u32), place in the file (u64), fingerprint (16 bytes), the
//! first 8 bytes of the code's blake3, length of the bindings (u32, nought without any), nought (u32). Then
//! for each its bindings and its code. Written by `geometry/pack.py`.

use std::collections::HashMap;
use std::fs::File;
use std::io::ErrorKind;
use std::os::windows::fs::FileExt;
use std::path::Path;

pub(crate) const MAGIC: [u8; 8] = *b"HUSTLER2";
pub(crate) const HEAD: usize = 16;
pub(crate) const ENTRY: usize = 56;

/// Which translation of a program a native one stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Form(u8);

impl Form {
    /// The translation with nothing promoted is asked for where `lean`; `strips` are the screen effects
    /// left out of it. Reads its tables through lists, as every form did before the direct one.
    pub(crate) fn new(lean: bool, strips: larp_shader::emit::Strips) -> Self {
        Self::with(lean, false, strips)
    }

    /// Bit 3 selects native heap indices. The translation key also checks the
    /// optional compute CBV layout before reusing a packed interface.
    pub(crate) fn native_bind(strips: larp_shader::emit::Strips) -> Self {
        Self(Self::new(true, strips).0 | 8)
    }

    /// (12-19, M5 step 6) [`Self::new`] with the table reads of the translation: through lists (`direct`
    /// off) or decoded from the game's own records by the program (`direct`, `LARP_DIRECT_TABLES`, bit 2).
    /// The bit is one the pack's keys never used, so a pack written before it holds the same programs
    /// under the same keys, and a program's two forms stand beside each other under keys that differ.
    pub(crate) fn with(lean: bool, direct: bool, strips: larp_shader::emit::Strips) -> Self {
        let bit = |on: bool, at: u8| u8::from(on) << at;
        Self(
            bit(lean, 0)
                | bit(direct, 2)
                | bit(strips.vignette, 4)
                | bit(strips.gradient, 5)
                | bit(strips.dof, 6)
                | bit(strips.heat_haze, 7),
        )
    }

    /// Its number in a pack's list.
    #[cfg(feature = "packmaker")]
    pub(crate) fn number(self) -> u8 {
        self.0
    }

    /// What [`Self::with`] was given: lean, direct, the screen effects left out.
    #[cfg(any(test, feature = "packmaker"))]
    pub(crate) fn parts(self) -> (bool, bool, larp_shader::emit::Strips) {
        let bit = |at: u8| self.0 >> at & 1 != 0;
        (bit(0), bit(2), larp_shader::emit::Strips { vignette: bit(4), gradient: bit(5), dof: bit(6), heat_haze: bit(7) })
    }

    /// The same form with its table reads decoded by the program (bit 2), or not.
    #[cfg(test)]
    pub(crate) fn direct(self, on: bool) -> Self {
        Self(self.0 & !4 | u8::from(on) << 2)
    }

    /// Whether the program decodes the game's records itself instead of reading lists.
    #[cfg(test)]
    pub(crate) fn is_direct(self) -> bool {
        self.0 & 4 != 0
    }

    /// The form for a mesh and a pixel program joined with each other (`larp_shader::emit::link_mesh`,
    /// `link_pixel`). The mesh program's stands under its hash changed by the pair's
    /// `larp_shader::emit::link_key`: it has one for each amount of values a pixel program reads.
    pub(crate) fn joined(lean: bool) -> Self {
        Self(u8::from(lean) | 2)
    }

    /// Nothing left out of the program and nothing joined to it: what a program written by hand goes in
    /// the place of, with or without the direct bindings. (12-19) Not the form that decodes its own
    /// tables (bit 2): a hand-written program reads its tables through the words of the user data, so
    /// it never stands in the place of one that does not.
    pub(crate) fn complete(self) -> bool {
        self.0 & !1 == 0
    }

    /// The program as it is translated without any of it: the one form loose files are for. (12-19)
    /// Never the direct form either, for the same reason: a loose file is written for lists.
    pub(crate) fn usual(self) -> bool {
        self.0 == 0
    }
}

/// A program's hash, the place of its stage in `shader_replace::STAGES`, and the form.
pub(crate) type Key = (u64, u8, Form);

#[derive(Debug, Clone, Copy)]
struct Entry {
    at: u64,
    /// How much of its bindings stands before the code.
    face: u32,
    len: u32,
    mark: [u8; 16],
    check: [u8; 8],
}

pub(crate) struct Pack {
    file: File,
    index: HashMap<Key, Entry>,
    identity: [u8; 32],
}

fn read_at(file: &File, mut into: &mut [u8], mut at: u64) -> Result<(), String> {
    while !into.is_empty() {
        match file.seek_read(into, at) {
            Ok(0) => return Err("it ends too early".to_owned()),
            Ok(n) => {
                into = &mut into[n..];
                at += n as u64;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("unreadable: {e}")),
        }
    }
    Ok(())
}

pub(crate) fn check_of(code: &[u8]) -> [u8; 8] {
    blake3::hash(code).as_bytes()[..8].try_into().expect("eight of 32 bytes")
}

#[cfg(feature = "packmaker")]
impl Pack {
    pub(crate) fn keys(&self) -> impl Iterator<Item = Key> + '_ {
        self.index.keys().copied()
    }

    /// The mark, the check of the code, and the lengths of the bindings and the code of a program.
    pub(crate) fn sizes(&self, key: Key) -> Option<([u8; 16], [u8; 8], u32, u32)> {
        self.index.get(&key).map(|e| (e.mark, e.check, e.face, e.len))
    }
}

impl Pack {
    /// The pack at `path`; none without the file.
    pub(crate) fn open(path: &Path) -> Result<Option<Self>, String> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("unreadable: {e}")),
        };
        let size = file.metadata().map_err(|e| format!("unreadable: {e}"))?.len();
        let mut head = [0; HEAD];
        read_at(&file, &mut head, 0)?;
        if head[..8] != MAGIC {
            return Err("not a pack of native programs".to_owned());
        }
        let count = u32::from_le_bytes(head[8..12].try_into().expect("four bytes")) as usize;
        let data = (HEAD + count.checked_mul(ENTRY).ok_or("too many programs")?) as u64;
        if data > size {
            return Err(format!("a list of {count} programs in {size} bytes"));
        }
        let mut list = vec![0; count * ENTRY];
        read_at(&file, &mut list, HEAD as u64)?;
        let mut index = HashMap::with_capacity(count);
        for e in list.chunks_exact(ENTRY) {
            let u64_at = |at: usize| u64::from_le_bytes(e[at..at + 8].try_into().expect("eight bytes"));
            let len = u32::from_le_bytes(e[12..16].try_into().expect("four bytes"));
            let entry = Entry {
                at: u64_at(16),
                face: u32::from_le_bytes(e[48..52].try_into().expect("four bytes")),
                len,
                mark: e[24..40].try_into().expect("sixteen bytes"),
                check: e[40..48].try_into().expect("eight bytes"),
            };
            if entry.at < data || entry.at.checked_add(u64::from(entry.face) + u64::from(len)).is_none_or(|end| end > size) {
                return Err(format!("program {:016x} lies outside the file", u64_at(0)));
            }
            if index.insert((u64_at(0), e[8], Form(e[9])), entry).is_some() {
                return Err(format!("program {:016x} stands in it twice", u64_at(0)));
            }
        }
        // (The list holds every program's fingerprint and digest: it stands for the whole file.)
        Ok(Some(Self { file, index, identity: *blake3::hash(&list).as_bytes() }))
    }

    pub(crate) fn len(&self) -> usize {
        self.index.len()
    }

    /// The programs it has in their usual form: (hash, place of the stage).
    pub(crate) fn usual(&self) -> impl Iterator<Item = (u64, u8)> + '_ {
        self.index.keys().filter(|key| key.2.usual()).map(|key| (key.0, key.1))
    }

    /// What changes when anything in the file does.
    pub(crate) fn identity(&self) -> &[u8; 32] {
        &self.identity
    }

    /// The fingerprint program `key` was written for, as `shader_replace::fingerprint` writes it.
    pub(crate) fn mark(&self, key: Key) -> Option<String> {
        use std::fmt::Write;
        self.index.get(&key).map(|e| {
            e.mark.iter().fold(String::with_capacity(32), |mut text, byte| {
                let _ = write!(text, "{byte:02x}");
                text
            })
        })
    }

    /// What the host binds for program `key`, as `shader_cache::interface` wrote it; none where it stands
    /// without.
    pub(crate) fn face(&self, key: Key) -> Option<Vec<u8>> {
        let entry = self.index.get(&key).filter(|e| e.face > 0)?;
        let mut face = vec![0; entry.face as usize];
        read_at(&self.file, &mut face, entry.at).ok()?;
        Some(face)
    }

    /// Whether `code` is that of program `key`.
    pub(crate) fn is(&self, key: Key, code: &[u8]) -> bool {
        self.index.get(&key).is_some_and(|e| e.len as usize == code.len() && e.check == check_of(code))
    }

    /// The code of program `key`, read from the file.
    pub(crate) fn code(&self, key: Key) -> Result<Vec<u8>, String> {
        let entry = self.index.get(&key).ok_or("not in the pack")?;
        let mut code = vec![0; entry.len as usize];
        read_at(&self.file, &mut code, entry.at + u64::from(entry.face))?;
        if check_of(&code) != entry.check {
            return Err("its bytes are not those that were packed".to_owned());
        }
        Ok(code)
    }

    /// Whether `code` is program `hash` of the stage at `stage` in any of its forms.
    pub(crate) fn holds(&self, hash: u64, stage: u8, code: &[u8]) -> bool {
        let check = check_of(code);
        // (12-19) Seven bits of form: lean, joined and direct (0..3), then the four screen effects left
        // out, which stand at bits 4..8 of the byte.
        (0..128u8)
            .map(|bits| Form(bits & 7 | bits >> 3 << 4))
            .filter_map(|form| self.index.get(&(hash, stage, form)))
            .any(|e| e.len as usize == code.len() && e.check == check)
    }
}

#[cfg(test)]
mod tests {
    use super::{ENTRY, Form, HEAD, MAGIC, Pack, check_of};
    use larp_shader::emit::Strips;

    /// A program to pack: hash, place of the stage, form, fingerprint, bindings, code.
    type Program = (u64, u8, u8, [u8; 16], Vec<u8>, Vec<u8>);

    fn program(hash: u64, stage: u8, form: u8, mark: u8, face: &[u8], code: &[u8]) -> Program {
        (hash, stage, form, [mark; 16], face.to_vec(), code.to_vec())
    }

    fn pack(programs: &[Program]) -> Vec<u8> {
        let mut at = (HEAD + ENTRY * programs.len()) as u64;
        let mut out = MAGIC.to_vec();
        out.extend((programs.len() as u32).to_le_bytes());
        out.extend([0; 4]);
        for (hash, stage, form, mark, face, code) in programs {
            out.extend(hash.to_le_bytes());
            out.extend([*stage, *form, 0, 0]);
            out.extend((code.len() as u32).to_le_bytes());
            out.extend(at.to_le_bytes());
            out.extend(mark);
            out.extend(check_of(code));
            out.extend((face.len() as u32).to_le_bytes());
            out.extend([0; 4]);
            at += (face.len() + code.len()) as u64;
        }
        for (.., face, code) in programs {
            out.extend(face);
            out.extend(code);
        }
        out
    }

    /// Writes a pack. `LARP_TEST_PACK_LIST` names a file with a line a program, `<hash> <place of the stage>
    /// <form> <fingerprint> <path of the container>`, `LARP_TEST_PACK_OUT` the pack (`geometry/pack.py`).
    /// With `LARP_TEST_CONTAINERS`, the console's containers, each program also gets what the host binds for
    /// it, made by the translator with the settings of this process (the same switches as the game's).
    #[test]
    #[ignore = "needs LARP_TEST_PACK_LIST and LARP_TEST_PACK_OUT"]
    fn the_listed_programs_are_packed() {
        use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
        let var = |name: &str| std::env::var_os(name).unwrap_or_else(|| panic!("{name}"));
        let list = std::fs::read_to_string(var("LARP_TEST_PACK_LIST")).expect("the list");
        let out = std::path::PathBuf::from(var("LARP_TEST_PACK_OUT"));
        let mut programs: Vec<Program> = list
            .lines()
            .map(|line| {
                let mut part = line.splitn(5, ' ');
                let mut next = || part.next().expect("five parts a line");
                let hash = u64::from_str_radix(next(), 16).expect("a hash");
                let (stage, form) = (next().parse().expect("a stage"), next().parse().expect("a form"));
                let mark = u128::from_str_radix(next(), 16).expect("a fingerprint").to_be_bytes();
                let code = std::fs::read(next()).expect("a container");
                assert_eq!(&code[..4], b"DXBC", "{hash:016x}");
                (hash, stage, form, mark, Vec::new(), code)
            })
            .collect();
        if let Some(file) = std::env::var_os("LARP_TEST_CONTAINERS") {
            crate::shader_cache::prepare_host_for_cache().expect("the host's settings");
            let data = std::fs::read(file).expect("the containers");
            let mut title = std::collections::HashMap::new();
            let mut rest = &data[..];
            while let Some(at) = rest.windows(4).position(|w| w == b"DXBC") {
                let size = u32::from_le_bytes(rest[at + 24..at + 28].try_into().unwrap()) as usize;
                let one = &rest[at..at + size];
                let hash = u64::from_str_radix(&blake3::hash(one).to_hex()[..16], 16).unwrap();
                title.insert(hash, one);
                rest = &rest[at + size..];
            }
            let [next, with, other, none] = [const { AtomicUsize::new(0) }; 4];
            let faces: Vec<std::sync::Mutex<Vec<u8>>> = programs.iter().map(|_| Default::default()).collect();
            std::thread::scope(|scope| {
                for _ in 0..12 {
                    scope.spawn(|| {
                        while let Some((i, p)) = { let i = next.fetch_add(1, Relaxed); programs.get(i).map(|p| (i, p)) } {
                            let (form, quad) = (Form(p.2), p.1 == 0);
                            let Some(container) = title.get(&p.0).filter(|_| p.2 & 2 == 0) else {
                                none.fetch_add(1, Relaxed);
                                continue;
                            };
                            match crate::shader_cache::interface(container, quad, form) {
                                // (A mark of noughts: written by hand against whatever the translation of this form binds.)
                                Ok((host, face)) if p.3 == [0; 16] || crate::shader_replace::fingerprint(&host) == format!("{:032x}", u128::from_be_bytes(p.3)) => {
                                    *faces[i].lock().unwrap() = face;
                                    with.fetch_add(1, Relaxed);
                                }
                                _ => {
                                    other.fetch_add(1, Relaxed);
                                }
                            }
                        }
                    });
                }
            });
            for (p, face) in programs.iter_mut().zip(faces) {
                p.4 = face.into_inner().unwrap();
            }
            println!("settings: {}", crate::shader_cache::settings());
            println!("bindings: {} with, {} bound otherwise here, {} without a container of their own", with.into_inner(), other.into_inner(), none.into_inner());
        }
        let new = out.with_extension("new");
        std::fs::write(&new, pack(&programs)).expect("written");
        let made = Pack::open(&new).expect("readable").expect("there");
        assert_eq!(made.len(), programs.len());
        for (hash, stage, form, mark, face, code) in &programs {
            let key = (*hash, *stage, Form(*form));
            assert_eq!(made.code(key).as_ref(), Ok(code));
            assert_eq!(made.face(key).unwrap_or_default(), *face);
            assert_eq!(made.mark(key), Some(format!("{:032x}", u128::from_be_bytes(*mark))));
        }
        drop(made);
        std::fs::rename(&new, &out).expect("put in place");
        println!("{} programs packed", programs.len());
    }

    fn opened(name: &str, bytes: &[u8]) -> Result<Option<Pack>, String> {
        let path = std::env::temp_dir().join(format!("hustler-{}-{name}.pack", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let pack = Pack::open(&path);
        // (Windows keeps an open file until it is closed: gone with the pack.)
        let _ = std::fs::remove_file(&path);
        pack
    }

    #[test]
    fn each_form_of_a_program_is_found_with_its_own_code_and_fingerprint() {
        let lean = Form::new(true, Strips::default());
        let hazeless = Form::new(false, Strips { heat_haze: true, ..Strips::default() });
        assert!(Form::new(false, Strips::default()).usual() && !lean.usual() && !hazeless.usual());
        let bytes = pack(&[
            program(7, 3, 0, 0xAB, b"its bindings", b"usual"),
            program(7, 3, lean.0, 1, b"", b"lean"),
            program(9, 4, 0, 2, b"others", b"mesh"),
        ]);
        let pack = opened("forms", &bytes).unwrap().unwrap();
        assert_eq!(pack.len(), 3);
        assert_eq!(pack.code((7, 3, Form(0))).unwrap(), b"usual");
        assert_eq!(pack.face((7, 3, Form(0))).unwrap(), b"its bindings");
        assert_eq!(pack.code((7, 3, lean)).unwrap(), b"lean");
        assert!(pack.face((7, 3, lean)).is_none());
        assert_eq!((pack.code((9, 4, Form(0))).unwrap(), pack.face((9, 4, Form(0))).unwrap()), (b"mesh".to_vec(), b"others".to_vec()));
        assert!(pack.code((7, 3, hazeless)).is_err() && pack.mark((7, 3, hazeless)).is_none());
        assert_eq!(pack.mark((7, 3, Form(0))).unwrap(), "ab".repeat(16));
        assert!(pack.holds(7, 3, b"lean") && !pack.holds(7, 3, b"mesh") && !pack.holds(7, 4, b"lean"));
        assert!(pack.is((7, 3, lean), b"lean") && !pack.is((7, 3, Form(0)), b"lean"));
        let mut usual: Vec<_> = pack.usual().collect();
        usual.sort_unstable();
        assert_eq!(usual, [(7, 3), (9, 4)]);
    }

    #[test]
    fn the_direct_form_round_trips_and_has_a_key_of_its_own() {
        let all = [
            Strips::default(),
            Strips { vignette: true, ..Strips::default() },
            Strips { gradient: true, ..Strips::default() },
            Strips { dof: true, ..Strips::default() },
            Strips { heat_haze: true, ..Strips::default() },
            Strips { vignette: true, gradient: true, dof: true, heat_haze: true },
        ];
        let mut seen = std::collections::HashSet::new();
        for strips in all {
            for lean in [false, true] {
                for direct in [false, true] {
                    let form = Form::with(lean, direct, strips);
                    // What went in comes out, and the bit is only the direct one's.
                    assert_eq!(form.parts(), (lean, direct, strips));
                    assert_eq!(form.is_direct(), direct);
                    assert_eq!(form.direct(false), Form::with(lean, false, strips));
                    assert_eq!(form.direct(true), Form::with(lean, true, strips));
                    assert!(seen.insert(form), "{form:?} stands for two forms");
                }
            }
        }
        // `new` is the listed form, unchanged: the keys of a pack made before the bit.
        assert_eq!(Form::new(true, Strips::default()), Form(1));
        assert_eq!(Form::new(false, Strips { vignette: true, ..Strips::default() }), Form(1 << 4));
        assert_eq!(Form::with(false, true, Strips::default()), Form(4));
        // The direct form is no program written by hand and no loose file's.
        let direct = Form::with(false, true, Strips::default());
        assert!(!direct.usual() && !direct.complete());
        assert!(!Form::with(true, true, Strips::default()).complete());
        assert!(Form::new(true, Strips::default()).complete());
        // A joined form has no direct twin: bit 1 and bit 2 are different bits.
        assert_ne!(Form::joined(false), direct);
    }

    #[test]
    fn a_program_in_both_forms_is_found_under_each_and_held_in_any() {
        let (listed, direct) = (Form::new(false, Strips::default()), Form::with(false, true, Strips::default()));
        let lean_direct = Form::with(true, true, Strips::default());
        let hazed = Form::with(false, true, Strips { heat_haze: true, ..Strips::default() });
        let bytes = pack(&[
            program(7, 3, listed.0, 1, b"listed face", b"listed code"),
            program(7, 3, direct.0, 2, b"direct face", b"direct code"),
            program(7, 3, lean_direct.0, 3, b"", b"lean direct code"),
            program(7, 3, hazed.0, 4, b"", b"hazed direct code"),
        ]);
        let pack = opened("both", &bytes).unwrap().unwrap();
        assert_eq!(pack.len(), 4);
        assert_eq!(pack.code((7, 3, listed)).unwrap(), b"listed code");
        assert_eq!(pack.code((7, 3, direct)).unwrap(), b"direct code");
        assert_eq!(pack.face((7, 3, direct)).unwrap(), b"direct face");
        assert_eq!(pack.mark((7, 3, listed)).unwrap(), "01".repeat(16));
        assert_eq!(pack.mark((7, 3, direct)).unwrap(), "02".repeat(16));
        assert!(pack.is((7, 3, direct), b"direct code") && !pack.is((7, 3, listed), b"direct code"));
        // `holds` looks in every form, the direct ones and the strips among them.
        for code in [&b"listed code"[..], b"direct code", b"lean direct code", b"hazed direct code"] {
            assert!(pack.holds(7, 3, code), "{code:?}");
        }
        assert!(!pack.holds(7, 3, b"other") && !pack.holds(8, 3, b"direct code"));
        // Only the program in its usual form is one a loose file stands in the place of.
        assert_eq!(pack.usual().collect::<Vec<_>>(), [(7, 3)]);
    }

    #[test]
    fn a_damaged_pack_is_refused_and_changed_code_is_not_given_out() {
        assert!(Pack::open(std::path::Path::new("no such folder/native.pack")).unwrap().is_none());
        let good = pack(&[program(7, 3, 0, 0, b"", b"usual"), program(9, 4, 0, 2, b"face", b"mesh")]);
        assert!(opened("magic", b"HUSTLER1........").is_err());
        assert!(opened("short", &good[..HEAD + 10]).is_err());
        assert!(opened("cut", &good[..good.len() - 1]).is_err());
        let twice = pack(&[program(7, 3, 0, 0, b"", b"usual"), program(7, 3, 0, 0, b"", b"usual")]);
        assert!(opened("twice", &twice).is_err());
        let mut changed = good.clone();
        *changed.last_mut().unwrap() ^= 1;
        let changed = opened("changed", &changed).unwrap().unwrap();
        assert!(changed.code((9, 4, Form(0))).is_err());
        assert_eq!(changed.code((7, 3, Form(0))).unwrap(), b"usual");
        let other = pack(&[program(7, 3, 0, 0, b"", b"usual"), program(9, 4, 0, 3, b"face", b"mesh")]);
        assert_ne!(opened("a", &good).unwrap().unwrap().identity(), opened("b", &other).unwrap().unwrap().identity());
    }
}
