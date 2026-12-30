//! Fidelity's programs as an earlier run made them ([`super`]): the longest of the game's take the translator many seconds.
//!
//! A file each, `<hash>.<stage>.made` beside the game's own code: a mark, the name of all it was made of ([`key`]), a sum over the rest; then for the
//! program and its form with the quad mask, if there is one, the code and what it reads. What is not as it was written is made again.
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

use larp_shader::emit;

use super::super::bindings::{Bindings, Constants, RawBuffer, StaticSampler, Structure};
use super::super::desc::Stage;
use super::super::pack::{Code, name};
use super::super::plan::Source;
use super::words::Word;
use super::{Ours, list};

const TAG: &[u8; 8] = b"FIDELIT1";

/// Names all that a program here comes of besides the game's own: the translator, what it was told of the card, its switches, and what is made of
/// what it says.
fn maker() -> &'static [u8; 32] {
    static MAKER: OnceLock<[u8; 32]> = OnceLock::new();
    MAKER.get_or_init(|| {
        let mut all = blake3::Hasher::new();
        let mut add = |bytes: &[u8]| {
            all.update(&(bytes.len() as u64).to_le_bytes()).update(bytes);
        };
        larp_shader::sources().iter().for_each(|s| add(s.as_bytes()));
        [include_str!("bindings.rs"), include_str!("kept.rs"), include_str!("words.rs"), include_str!("written.rs")].iter().for_each(|s| add(s.as_bytes()));
        list::feed(&mut add);
        let card = [emit::host_uses_wave32(), emit::host_nvidia(), emit::native_fp16_enabled(), emit::host_half_nearest(), emit::host_half_toward_zero(), emit::user_buffer()];
        add(&card.map(u8::from));
        [emit::loop_limit(), emit::view_heap_limit(), emit::view_title_limit(), emit::host_float_bits(), emit::shader_opt()].iter().for_each(|n| add(&n.to_le_bytes()));
        for switch in larp_shader::SWITCHES {
            add(switch.as_bytes());
            add(std::env::var_os(switch).unwrap_or_default().as_encoded_bytes());
        }
        *all.finalize().as_bytes()
    })
}

/// Names what program `hash` in `code` is made of. (The rules for single programs are no part of the translator's sources: each program's are its own.)
pub(super) fn key(hash: u64, stage: Stage, code: &[u8]) -> [u8; 32] {
    let mut all = blake3::Hasher::new();
    all.update(maker()).update(&emit::rules_for(code)).update(&hash.to_le_bytes()).update(name(stage).as_bytes());
    *all.finalize().as_bytes()
}

pub(super) fn read(file: &Path, stage: Stage, key: &[u8; 32]) -> Option<(Ours, Option<Ours>)> {
    of_bytes(&std::fs::read(file).ok()?, stage, key)
}

/// Whether a file has something made of what `key` names.
pub(super) fn is_of(file: &Path, key: &[u8; 32]) -> bool {
    let mut head = [0; 40];
    std::fs::File::open(file).and_then(|mut f| f.read_exact(&mut head)).is_ok() && head.strip_prefix(TAG) == Some(key)
}

/// Whole or not at all.
pub(super) fn write(file: &Path, key: &[u8; 32], made: &(Ours, Option<Ours>)) -> std::io::Result<()> {
    let first = file.with_extension("made-new");
    std::fs::write(&first, bytes_of(key, made).ok_or(std::io::ErrorKind::Unsupported)?)?;
    std::fs::rename(&first, file)
}

fn bytes_of(key: &[u8; 32], (whole, quad): &(Ours, Option<Ours>)) -> Option<Vec<u8>> {
    let mut rest = Vec::new();
    for one in std::iter::once(whole).chain(quad) {
        rest.extend((one.code.len() as u32).to_le_bytes());
        rest.extend(&*one.code);
        put(&mut rest, &one.bindings)?;
    }
    Some([&TAG[..], key, blake3::hash(&rest).as_bytes(), &rest].concat())
}

fn of_bytes(file: &[u8], stage: Stage, key: &[u8; 32]) -> Option<(Ours, Option<Ours>)> {
    let (sum, rest) = file.strip_prefix(TAG)?.strip_prefix(key)?.split_first_chunk::<32>()?;
    if blake3::hash(rest) != *sum {
        return None;
    }
    let mut rest = Rest(rest);
    let mut one = || {
        let count = rest.word()? as usize;
        let code = Code::made(rest.bytes(count)?);
        Some(Ours { code, bindings: rest.bindings(stage)?.into() })
    };
    let (whole, quad) = (one()?, (stage == Stage::Pixel).then(&mut one));
    let quad = match quad {
        Some(quad) => Some(quad?),
        None => None,
    };
    rest.0.is_empty().then_some((whole, quad))
}

/// What a program reads, in words. None: something no program made here has.
fn put(to: &mut Vec<u8>, b: &Bindings) -> Option<()> {
    if !b.by_words || !(b.root_cbvs.is_empty() && b.srvs.is_empty() && b.uavs.is_empty() && b.samplers.is_empty()) || b.bundle != 0 {
        return None;
    }
    fn rows<const N: usize>(to: &mut Vec<u8>, rows: impl ExactSizeIterator<Item = [u32; N]>) {
        to.extend((rows.len() as u32).to_le_bytes());
        rows.flatten().for_each(|w| to.extend(w.to_le_bytes()));
    }
    let mut words = Vec::with_capacity(b.words.len());
    for &(index, from) in &b.words {
        let [kind, a, b] = match from {
            Source::Constant { slot, dword } => [0, slot.into(), dword],
            Source::Table { slot, packed: false } => [1, slot.into(), 0],
            Source::Zero => [2, 0, 0],
            Source::QuadMask => [3, 0, 0],
            Source::FirstGroupX => [4, 0, 0],
            Source::Address { slot, entry, high } => [5 + u32::from(high), slot.into(), entry],
            Source::Entry { slot, entry } => [7, slot.into(), entry],
            Source::Said(word) => [8, Word::ALL.iter().position(|w| *w == word)? as u32, 0],
            Source::Table { packed: true, .. } | Source::RawShifts | Source::Other(_) => return None,
        };
        words.push([index, kind, a, b]);
    }
    rows(to, words.into_iter());
    rows(to, b.static_samplers.iter().map(|s| {
        let [u, v, w] = s.address;
        [s.filter, u, v, w, s.lod_bias.to_bits(), s.max_anisotropy, s.comparison, s.border, s.min_lod.to_bits(), s.max_lod.to_bits()]
    }));
    rows(to, b.root_srvs.iter().map(|r| [u32::from(*r)]));
    rows(to, b.root_uavs.iter().map(|r| [u32::from(*r)]));
    rows(to, b.cbvs.iter().map(|c| [c.register.into(), c.slot.into(), c.entry]));
    rows(to, b.raw_srvs.iter().map(|r| [r.register.into(), r.slot.into(), r.entry, r.max_bytes]));
    rows(to, b.structures.iter().map(|s| [s.register.into(), s.slot.into(), s.entry, s.places.into()]));
    rows(to, b.halves.iter().map(|h| [h.0.into(), h.1]));
    rows(to, b.slot_entries.iter().map(|e| [e.0.into(), e.1]));
    rows(to, b.slot_tables.iter().map(|t| [u32::from(*t)]));
    to.extend(u32::from(b.system).to_le_bytes());
    Some(())
}

/// What is not read yet of a file.
struct Rest<'a>(&'a [u8]);

impl<'a> Rest<'a> {
    fn bytes(&mut self, count: usize) -> Option<&'a [u8]> {
        let (now, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(now)
    }

    fn word(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }

    fn rows<const N: usize, T>(&mut self, of: impl Fn([u32; N]) -> Option<T>) -> Option<Vec<T>> {
        let count = self.word()? as usize;
        let rows = self.bytes(count.checked_mul(4 * N)?)?;
        rows.chunks_exact(4 * N).map(|row| of(std::array::from_fn(|i| u32::from_le_bytes(row[4 * i..4 * i + 4].try_into().expect("four bytes"))))).collect()
    }

    fn bindings(&mut self, stage: Stage) -> Option<Bindings> {
        fn byte(w: u32) -> Option<u8> {
            u8::try_from(w).ok()
        }
        Some(Bindings {
            stage,
            words: self.rows(|[index, kind, a, b]| {
                let from = match kind {
                    0 => Source::Constant { slot: byte(a)?, dword: b },
                    1 => Source::Table { slot: byte(a)?, packed: false },
                    2 => Source::Zero,
                    3 => Source::QuadMask,
                    4 => Source::FirstGroupX,
                    5 | 6 => Source::Address { slot: byte(a)?, entry: b, high: kind == 6 },
                    7 => Source::Entry { slot: byte(a)?, entry: b },
                    8 => Source::Said(*Word::ALL.get(a as usize)?),
                    _ => return None,
                };
                Some((index, from))
            })?,
            static_samplers: self.rows(|[filter, u, v, w, bias, max_anisotropy, comparison, border, min, max]| {
                let (lod_bias, min_lod, max_lod) = (f32::from_bits(bias), f32::from_bits(min), f32::from_bits(max));
                Some(StaticSampler { filter, address: [u, v, w], lod_bias, max_anisotropy, comparison, border, min_lod, max_lod })
            })?,
            root_cbvs: Vec::new(),
            root_srvs: self.rows(|[r]| byte(r))?,
            root_uavs: self.rows(|[r]| byte(r))?,
            cbvs: self.rows(|[register, slot, entry]| Some(Constants { register: byte(register)?, slot: byte(slot)?, entry }))?,
            raw_srvs: self.rows(|[register, slot, entry, max_bytes]| Some(RawBuffer { register: byte(register)?, slot: byte(slot)?, entry, max_bytes }))?,
            structures: self.rows(|[register, slot, entry, places]| Some(Structure { register: byte(register)?, slot: byte(slot)?, entry, places: places != 0 }))?,
            srvs: Vec::new(),
            bundle: 0,
            uavs: Vec::new(),
            samplers: Vec::new(),
            halves: self.rows(|[slot, entry]| Some((byte(slot)?, entry)))?,
            slot_entries: self.rows(|[slot, entry]| Some((byte(slot)?, entry)))?,
            slot_tables: self.rows(|[slot]| byte(slot))?,
            system: self.word()? != 0,
            by_words: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ours(stage: Stage, code: &[u8]) -> Ours {
        let mut words: Vec<(u32, Source)> = Word::ALL.iter().zip(20..).map(|(w, i)| (i, Source::Said(*w))).collect();
        words.extend([
            (0, Source::Constant { slot: 2, dword: 9 }),
            (1, Source::Table { slot: 1, packed: false }),
            (2, Source::Zero),
            (3, Source::QuadMask),
            (4, Source::FirstGroupX),
            (5, Source::Address { slot: 1, entry: 7, high: false }),
            (6, Source::Address { slot: 1, entry: 7, high: true }),
            (7, Source::Entry { slot: 0, entry: 129 }),
        ]);
        let sampler = StaticSampler { filter: 0x95, address: [3, 1, 2], lod_bias: -1.5, max_anisotropy: 16, comparison: 4, border: 1, min_lod: 0.25, max_lod: 12.0 };
        let bindings = Bindings {
            stage,
            words,
            static_samplers: vec![sampler],
            root_cbvs: Vec::new(),
            root_srvs: vec![3, 4],
            root_uavs: vec![5],
            system: true,
            cbvs: vec![Constants { register: 128, slot: 1, entry: 5 }],
            raw_srvs: vec![RawBuffer { register: 129, slot: 1, entry: 6, max_bytes: 64 }],
            structures: vec![Structure { register: 248, slot: 1, entry: 3, places: true }],
            srvs: Vec::new(),
            bundle: 0,
            uavs: Vec::new(),
            samplers: Vec::new(),
            halves: vec![(1, 3)],
            slot_entries: vec![(0, 22), (1, 0)],
            slot_tables: vec![1],
            by_words: true,
        };
        Ours { code: Code::made(code), bindings: bindings.into() }
    }

    #[test]
    fn a_program_that_was_kept_is_the_same_and_a_file_with_a_fault_is_none() {
        for (stage, quad) in [(Stage::Compute, None), (Stage::Pixel, Some(ours(Stage::Pixel, b"with the mask")))] {
            let key = [7u8; 32];
            let made = (ours(stage, b"the code"), quad);
            let mut file = bytes_of(&key, &made).unwrap();
            let same = |a: &Ours, b: &Ours| *a.code == *b.code && a.bindings == b.bindings;
            let again = of_bytes(&file, stage, &key).unwrap();
            assert!(same(&again.0, &made.0) && again.1.is_some() == made.1.is_some());
            assert!(again.1.iter().zip(&made.1).all(|(a, b)| same(a, b)));
            // From the disk, too.
            let path = std::env::temp_dir().join(format!("hustler-kept-{}-{}.made", name(stage), std::process::id()));
            write(&path, &key, &made).unwrap();
            let again = read(&path, stage, &key).unwrap();
            assert!(same(&again.0, &made.0) && again.1.iter().zip(&made.1).all(|(a, b)| same(a, b)));
            assert!(is_of(&path, &key) && !is_of(&path, &[8; 32]));
            std::fs::remove_file(&path).unwrap();
            assert!(!is_of(&path, &key));
            assert!(of_bytes(&file, stage, &[8; 32]).is_none());
            for at in 0..file.len() {
                file[at] ^= 1;
                assert!(of_bytes(&file, stage, &key).is_none(), "{at}");
                file[at] ^= 1;
                assert!(of_bytes(&file[..at], stage, &key).is_none(), "{at}");
            }
        }
        // (What only programs of the pack have is nothing to keep here.)
        let other = Bindings { words: vec![(0, Source::RawShifts)], ..(*ours(Stage::Compute, b"").bindings).clone() };
        assert!(put(&mut Vec::new(), &other).is_none());
    }
}
