//! What a finished program reads and from where: the binding data that stands before its code in the pack ([`super::pack`]).
//!
//! The tool that makes the programs writes it beside each one (tag `VSH5`): little-endian words, and lists behind their lengths, in one
//! fixed order. It names every register of the program and the entry of the engine's tables the register's view comes from, so the root
//! signature ([`super::rootsig`]) and what a draw sets ([`super::plan`]) follow from it alone. No program is looked into for that.
//!
//! A word misread here would draw from the wrong buffer and nothing would say so: the digest at the end is keyed by the tool, we cannot
//! check it. So the reader takes only what it understands whole. A length that does not fit, a register outside its block or without its
//! entry, a source we have no value for, two views with one place for their shifts or a byte left over refuse the program, with the reason.
use super::desc::Stage;
use super::plan::{Source, TableView};

const TAG: &[u8; 4] = b"VSH5";
/// The keyed digest behind the data.
const DIGEST: usize = 32;
/// Registers of space 1 from here on hold what the tool took out of the tables; below, a register is a root parameter of the title's.
pub const FIRST_TAKEN_OUT: u8 = 128;
/// Registers t248 to t251 of space 1: structures rays are traced through. (The tool's own programs have none; the packer names them, in the
/// list of raw buffers.)
pub const FIRST_STRUCTURE: u8 = 248;
/// The pool in which a program looks up the triangles its rays hit: `u254, space1`.
pub const POOL: u8 = 254;
/// Registers t252 to t255 of space 1: the views all programs share ([`super::plan::SYSTEM_VIEWS`]).
pub const FIRST_SYSTEM: u8 = 252;
/// The byte shifts of raw views one word has room for ([`Source::RawShifts`]: two bits each).
const SHIFTS: u8 = 16;
/// The kinds of sources a word can have, as the data numbers them: 0 the title's root constants, 2 a table, from 6 on values made for
/// the programs. (1, 3, 4 and 5 are a root view, a sampler and the two heaps: no value a word could have.)
const FROM_CONSTANTS: u32 = 0;
const FROM_TABLE: u32 = 2;
const FROM_US: u32 = 6;
const ADDRESS: u32 = FROM_US + 0x101;
const ADDRESS_HIGH: u32 = ADDRESS + 1;
const FIRST_GROUP_X: u32 = FROM_US + 0x104;
const QUAD_MASK: u32 = FROM_US + 0x109;
const ZERO: u32 = FROM_US + 0x10a;
const RAW_SHIFTS: u32 = FROM_US + 0x10b;
/// Stands for "every entry of the table" where the data names an entry whose word is taken as a place in the view heap.
const EVERY_ENTRY: u32 = u32::MAX;

/// A sampler in the program's own code, in the numbers of a static sampler of D3D12.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StaticSampler {
    pub filter: u32,
    pub address: [u32; 3],
    pub lod_bias: f32,
    pub max_anisotropy: u32,
    pub comparison: u32,
    pub border: u32,
    pub min_lod: f32,
    pub max_lod: f32,
}

/// `b<register>, space1`: the constant view at entry `entry` of the table at the title's root parameter `slot`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Constants {
    pub register: u8,
    pub slot: u8,
    pub entry: u32,
}

/// `t<register>, space1`: the raw buffer at an entry of a table, read up to `max_bytes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawBuffer {
    pub register: u8,
    pub slot: u8,
    pub entry: u32,
    pub max_bytes: u32,
}

/// `t<register>, space1`: the structure for rays at an entry of a table. `places`: the program looks up the triangles it hits in it, and wants
/// at `u<register>` where in the pool each instance's are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Structure {
    pub register: u8,
    pub slot: u8,
    pub entry: u32,
    pub places: bool,
}

/// `s<register>..`, space 2: `count` samplers of a table from its entry `first` on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SamplerRun {
    pub register: u8,
    pub slot: u8,
    pub first: u32,
    pub count: u8,
}

/// Everything a program reads.
#[derive(Clone, Debug, PartialEq)]
pub struct Bindings {
    /// `Pixel` for the programs with the quad mask too.
    pub stage: Stage,
    /// The words of `b0, space0`: number, source. Each number once.
    pub words: Vec<(u32, Source)>,
    /// `s<n>, space0` at place n.
    pub static_samplers: Vec<StaticSampler>,
    /// Root views of the title's own, `b`, `t` or `u<title root parameter>, space1`.
    pub root_cbvs: Vec<u8>,
    pub root_srvs: Vec<u8>,
    pub root_uavs: Vec<u8>,
    /// It reads one of t252 to t255, space 1.
    pub system: bool,
    pub cbvs: Vec<Constants>,
    pub raw_srvs: Vec<RawBuffer>,
    pub structures: Vec<Structure>,
    /// `t<register>, space2`, by rising register. The last `bundle` of them share one descriptor table, the others have one each.
    pub srvs: Vec<(u8, TableView)>,
    pub bundle: usize,
    /// `u<register>, space2`, by rising register: one table.
    pub uavs: Vec<(u8, TableView)>,
    pub samplers: Vec<SamplerRun>,
    /// Entries (slot, entry) it moves 16 bits a channel through, as unsigned numbers. Sorted, each once.
    pub halves: Vec<(u8, u32)>,
    /// Entries (slot, entry) whose word it takes as a place in the view heap and nothing else. Sorted, each once.
    pub slot_entries: Vec<(u8, u32)>,
    /// Tables (slots) of which it takes the words of all buffers so, at places it works out itself. Sorted, each once. (No program of the pack
    /// does; those of [`super::fidelity`] written by hand do.)
    pub slot_tables: Vec<u8>,
    /// It finds its textures by the words of its tables alone, not in runs of views: a program of [`super::fidelity`].
    pub by_words: bool,
}

impl Bindings {
    /// The words of `b0, space0` it declares: a constant buffer is whole rows of four.
    pub fn word_count(&self) -> u32 {
        self.words.iter().map(|w| w.0 + 1).max().unwrap_or(0).next_multiple_of(4)
    }

    /// The views with a descriptor table each, and those that share one.
    pub fn split_srvs(&self) -> (&[(u8, TableView)], &[(u8, TableView)]) {
        self.srvs.split_at(self.srvs.len() - self.bundle)
    }

    /// Reads the data as the pack has it.
    pub fn read(data: &[u8]) -> Result<Self, String> {
        let body = data.strip_prefix(TAG).ok_or("binding data without its tag")?;
        let body = body.len().checked_sub(DIGEST).map(|n| &body[..n]).ok_or("binding data without its digest")?;
        let mut r = Reader(body);
        let stage = match r.word()? {
            4 => Stage::Vertex,
            5 => Stage::Pixel,
            6 => Stage::Mesh,
            7 => Stage::Compute,
            n => return Err(format!("a program of stage number {n}")),
        };
        if !r.bytes()?.is_empty() {
            return Err("code inside the binding data".to_owned());
        }
        let user_data = r.rows::<4>()?;
        let _console_samplers = r.rows::<4>()?;
        let static_samplers = r.rows::<10>()?.into_iter().map(static_sampler).collect();
        let [root_cbvs, root_srvs, root_uavs] = [r.bytes()?.to_vec(), r.bytes()?.to_vec(), r.bytes()?.to_vec()];
        if !r.rows::<5>()?.is_empty() {
            return Err("a view chosen by a root constant".to_owned());
        }
        let halves = r.rows::<2>()?;
        let _counts_for_a_log = [r.word()?, r.word()?, r.word()?];
        let _constant_reads = r.rows::<4>()?;
        let slot_views = r.rows::<2>()?;
        let taken_cbvs = r.rows::<3>()?;
        let taken_srvs = r.rows::<4>()?;
        let table_srvs = r.rows::<4>()?;
        let bundle = r.word()? as usize;
        let samplers = r.rows::<4>()?;
        let table_uavs = r.rows::<4>()?;
        let flags = r.word()?;
        let unordered_shift_base = r.byte("the shifts' base")?;
        if !r.0.is_empty() {
            return Err(format!("{} bytes behind the binding data", r.0.len()));
        }
        // Bit 1: it decodes the engine's own records itself, which nothing of ours lays out for it.
        if flags > 1 {
            return Err(format!("flags {flags:#x}"));
        }

        let words = words(&user_data, flags & 1 != 0)?;
        let cbvs = taken_cbvs.iter().map(|&[b, slot, entry]| Ok(Constants { register: byte(b, "a register")?, slot: byte(slot, "a table")?, entry })).collect::<Result<Vec<_>, String>>()?;
        let (structures, taken_srvs): (Vec<_>, Vec<_>) = taken_srvs.into_iter().partition(|r| (u32::from(FIRST_STRUCTURE)..u32::from(FIRST_SYSTEM)).contains(&r[0]));
        let structures = structures
            .iter()
            .map(|&[t, slot, entry, places]| match places {
                0 | 1 => Ok(Structure { register: byte(t, "a register")?, slot: byte(slot, "a table")?, entry, places: places == 1 }),
                n => Err(format!("a structure for rays that wants {n}")),
            })
            .collect::<Result<Vec<_>, String>>()?;
        let raw_srvs = taken_srvs
            .iter()
            .map(|&[t, slot, entry, max_bytes]| Ok(RawBuffer { register: byte(t, "a register")?, slot: byte(slot, "a table")?, entry, max_bytes }))
            .collect::<Result<Vec<_>, String>>()?;
        let root_cbvs = without_taken_out(root_cbvs, cbvs.iter().map(|c| c.register), u8::MAX, "b")?;
        let root_srvs = without_taken_out(root_srvs, raw_srvs.iter().map(|s| s.register).chain(structures.iter().map(|s| s.register)), FIRST_SYSTEM - 1, "t")?;
        let looked_up = structures.iter().filter(|s| s.places).map(|s| s.register);
        let pool = structures.iter().any(|s| s.places).then_some(POOL);
        let root_uavs = without_taken_out(root_uavs, looked_up.chain(pool), u8::MAX, "u")?;
        let system = root_srvs.iter().any(|&t| t >= FIRST_SYSTEM);
        let root_srvs: Vec<u8> = root_srvs.into_iter().filter(|&t| t < FIRST_SYSTEM).collect();

        let mut shifts = 0u32;
        for s in &raw_srvs {
            shift_place(s.register - FIRST_TAKEN_OUT, &mut shifts)?;
        }
        let mut views = |rows: &[[u32; 4]], base: u8, what: &str| -> Result<Vec<(u8, TableView)>, String> {
            let mut out: Vec<(u8, TableView)> = Vec::with_capacity(rows.len());
            for &[register, slot, entry, shape] in rows {
                let (register, shape) = (byte(register, "a register")?, byte(shape, "a view's shape")?);
                if out.last().is_some_and(|before| before.0 >= register) {
                    return Err(format!("{what}{register} in space 2 behind a higher register"));
                }
                // The kinds of resources of DXIL up to the raw buffer, and bit 7 for whole numbers.
                if !matches!(shape & 0x7f, 1..=11) {
                    return Err(format!("a view of shape {shape}"));
                }
                let shift_index = match shape & 0x7f {
                    11 => shift_place((SHIFTS - 1).checked_sub(base).and_then(|n| n.checked_sub(register)).ok_or("a raw view with no place for its shift")?, &mut shifts)?,
                    _ => 0xff,
                };
                out.push((register, TableView { shift_index, slot: byte(slot, "a table")?, entry, shape }));
            }
            Ok(out)
        };
        let srvs = views(&table_srvs, 0, "t")?;
        let uavs = views(&table_uavs, unordered_shift_base, "u")?;
        // The tool says how many views share a table; one alone has a table of its own like any other.
        let bundle = if bundle > srvs.len() { return Err(format!("{bundle} views of {} in one table", srvs.len())) } else if bundle < 2 { 0 } else { bundle };

        let samplers = samplers
            .iter()
            .map(|&[s, slot, first, count]| Ok(SamplerRun { register: byte(s, "a register")?, slot: byte(slot, "a table")?, first, count: byte(count, "a number of samplers")? }))
            .collect::<Result<Vec<_>, String>>()?;
        let mut taken = 0u32;
        for s in &samplers {
            if s.count == 0 || u32::from(s.register) < taken {
                return Err(format!("{} samplers from s{} on", s.count, s.register));
            }
            taken = u32::from(s.register) + u32::from(s.count);
        }

        let halves = entries(halves.iter().map(|&[slot, word]| {
            // (This list counts in words of the table, a record has eight.)
            if word % 8 == 0 { Ok((byte(slot, "a table")?, word / 8)) } else { Err(format!("a half view at word {word} of a table")) }
        }))?;
        let slot_entries = entries(slot_views.iter().map(|&[slot, entry]| {
            if entry == EVERY_ENTRY { Err("a table read at places the program works out, as numbers of views".to_owned()) } else { Ok((byte(slot, "a table")?, entry)) }
        }))?;
        let (slot_tables, by_words) = (Vec::new(), false);
        Ok(Self {
            stage,
            words,
            static_samplers,
            root_cbvs,
            root_srvs,
            root_uavs,
            system,
            cbvs,
            raw_srvs,
            structures,
            srvs,
            bundle,
            uavs,
            samplers,
            halves,
            slot_entries,
            slot_tables,
            by_words,
        })
    }
}

/// Where the words of `b0, space0` come from.
fn words(rows: &[[u32; 4]], packed: bool) -> Result<Vec<(u32, Source)>, String> {
    let mut out: Vec<(u32, Source)> = Vec::with_capacity(rows.len());
    for &[index, slot, from, dword] in rows {
        let source = match from {
            FROM_CONSTANTS => Source::Constant { slot: byte(slot, "a root parameter")?, dword },
            FROM_TABLE if dword == 0 => Source::Table { slot: byte(slot, "a table")?, packed },
            ZERO => Source::Zero,
            QUAD_MASK => Source::QuadMask,
            RAW_SHIFTS => Source::RawShifts,
            FIRST_GROUP_X => Source::FirstGroupX,
            // (Counted in words of the table, a record has eight.)
            ADDRESS | ADDRESS_HIGH if dword % 8 == 0 => Source::Address { slot: byte(slot, "a table")?, entry: dword / 8, high: from == ADDRESS_HIGH },
            FROM_US.. => Source::Other(from - FROM_US),
            _ => return Err(format!("word {index} from a source of kind {from} at {dword}")),
        };
        // A root signature has 64 words in all.
        if index >= 64 || out.iter().any(|w| w.0 == index) {
            return Err(format!("word {index} of the constants twice or out of reach"));
        }
        out.push((index, source));
    }
    Ok(out)
}

fn static_sampler([filter, u, v, w, lod_bias, max_anisotropy, comparison, border, min_lod, max_lod]: [u32; 10]) -> StaticSampler {
    StaticSampler {
        filter,
        address: [u, v, w],
        lod_bias: f32::from_bits(lod_bias),
        max_anisotropy,
        comparison,
        border,
        min_lod: f32::from_bits(min_lod),
        max_lod: f32::from_bits(max_lod),
    }
}

/// `registers` of space 1 less those `taken_out` of a table, which must be the ones from [`FIRST_TAKEN_OUT`] to `last`, each once.
fn without_taken_out(registers: Vec<u8>, taken_out: impl Iterator<Item = u8>, last: u8, what: &str) -> Result<Vec<u8>, String> {
    let (mut named, own): (Vec<u8>, Vec<u8>) = registers.into_iter().partition(|r| (FIRST_TAKEN_OUT..=last).contains(r));
    let mut entries: Vec<u8> = taken_out.collect();
    named.sort_unstable();
    entries.sort_unstable();
    if named != entries || named.windows(2).any(|p| p[0] == p[1]) {
        return Err(format!("registers {what}{named:?} of space 1 with entries for {entries:?}"));
    }
    let mut each = own.clone();
    each.sort_unstable();
    if each.windows(2).any(|p| p[0] == p[1]) {
        return Err(format!("a register of {what}{each:?} in space 1 twice"));
    }
    Ok(own)
}

/// Takes place `at` for a raw view's shift.
fn shift_place(at: u8, taken: &mut u32) -> Result<u8, String> {
    if at >= SHIFTS || *taken >> at & 1 != 0 {
        return Err(format!("place {at} for a raw view's shift, which another has or no word reaches"));
    }
    *taken |= 1 << at;
    Ok(at)
}

fn entries(rows: impl Iterator<Item = Result<(u8, u32), String>>) -> Result<Vec<(u8, u32)>, String> {
    let mut out = rows.collect::<Result<Vec<_>, _>>()?;
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

fn byte(v: u32, what: &str) -> Result<u8, String> {
    u8::try_from(v).map_err(|_| format!("{what} numbered {v}"))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let (head, rest) = self.0.split_at_checked(n).ok_or_else(|| format!("binding data that ends {} bytes too early", n - self.0.len()))?;
        self.0 = rest;
        Ok(head)
    }

    fn word(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().expect("four bytes")))
    }

    fn byte(&mut self, what: &str) -> Result<u8, String> {
        byte(self.word()?, what)
    }

    /// A list of bytes behind its length.
    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.word()? as usize;
        self.take(n)
    }

    /// A list of rows of `N` words behind its length. (The bytes are taken first: an absurd length costs no memory.)
    fn rows<const N: usize>(&mut self) -> Result<Vec<[u32; N]>, String> {
        let n = self.word()? as usize;
        let words = |row: &[u8]| std::array::from_fn(|i| u32::from_le_bytes(row[4 * i..4 * i + 4].try_into().expect("four bytes")));
        Ok(self.take(n * 4 * N)?.chunks_exact(4 * N).map(words).collect())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Binding data to write: the lists as they stand in the file, everything empty until a test fills it.
    #[derive(Clone, Default)]
    pub(crate) struct Data {
        pub stage: u32,
        pub code: Vec<u8>,
        pub words: Vec<[u32; 4]>,
        pub static_samplers: Vec<[u32; 10]>,
        pub roots: [Vec<u8>; 3],
        pub indexed: Vec<[u32; 5]>,
        pub halves: Vec<[u32; 2]>,
        pub slot_views: Vec<[u32; 2]>,
        pub cbvs: Vec<[u32; 3]>,
        pub raw_srvs: Vec<[u32; 4]>,
        pub srvs: Vec<[u32; 4]>,
        pub bundle: u32,
        pub samplers: Vec<[u32; 4]>,
        pub uavs: Vec<[u32; 4]>,
        pub flags: u32,
        pub shift_base: u32,
    }

    pub(crate) const VERTEX: u32 = 4;
    pub(crate) const PIXEL: u32 = 5;
    pub(crate) const MESH: u32 = 6;
    pub(crate) const COMPUTE: u32 = 7;
    pub(crate) const TABLE: u32 = FROM_TABLE;

    impl Data {
        pub(crate) fn of(stage: u32) -> Self {
            Self { stage, ..Self::default() }
        }

        /// The first `n` words from the title's root constants.
        pub(crate) fn with_words(mut self, n: u32) -> Self {
            self.words = (0..n).map(|i| [i, 0, 0, i]).collect();
            self
        }

        pub(crate) fn written(&self) -> Vec<u8> {
            fn rows<const N: usize>(out: &mut Vec<u8>, rows: &[[u32; N]]) {
                out.extend((rows.len() as u32).to_le_bytes());
                out.extend(rows.iter().flatten().flat_map(|w| w.to_le_bytes()));
            }
            fn bytes(out: &mut Vec<u8>, bytes: &[u8]) {
                out.extend((bytes.len() as u32).to_le_bytes());
                out.extend(bytes);
            }
            let mut out = TAG.to_vec();
            out.extend(self.stage.to_le_bytes());
            bytes(&mut out, &self.code);
            rows(&mut out, &self.words);
            rows(&mut out, &[[7u32; 4]]);
            rows(&mut out, &self.static_samplers);
            for r in &self.roots {
                bytes(&mut out, r);
            }
            rows(&mut out, &self.indexed);
            rows(&mut out, &self.halves);
            out.extend([1u32, 2, 3].iter().flat_map(|w| w.to_le_bytes()));
            rows(&mut out, &[[9u32; 4], [8; 4]]);
            rows(&mut out, &self.slot_views);
            rows(&mut out, &self.cbvs);
            rows(&mut out, &self.raw_srvs);
            rows(&mut out, &self.srvs);
            out.extend(self.bundle.to_le_bytes());
            rows(&mut out, &self.samplers);
            rows(&mut out, &self.uavs);
            out.extend(self.flags.to_le_bytes());
            out.extend(self.shift_base.to_le_bytes());
            out.extend([0xabu8; DIGEST]);
            out
        }

        pub(crate) fn read(&self) -> Result<Bindings, String> {
            Bindings::read(&self.written())
        }
    }

    /// A program with something in every list.
    pub(crate) fn full() -> Data {
        Data {
            stage: PIXEL,
            words: vec![[0, 1, 0, 5], [3, 2, TABLE, 0], [4, 0, ZERO, 0], [5, 0, QUAD_MASK, 0], [6, 0, RAW_SHIFTS, 0], [9, 0, FIRST_GROUP_X, 0], [10, 0, FROM_US + 0x77, 0]],
            static_samplers: vec![[0x15, 1, 2, 3, 0.5f32.to_bits(), 1, 1, 0, 0, 16f32.to_bits()]],
            roots: [vec![128, 129, 6], vec![255, 129, 3, 128, 252], vec![7]],
            halves: vec![[2, 24], [1, 8], [2, 24]],
            slot_views: vec![[2, 4], [2, 1], [2, 4]],
            cbvs: vec![[128, 2, 0], [129, 2, 7]],
            raw_srvs: vec![[128, 2, 9, 64], [129, 3, 1, 0]],
            srvs: vec![[0, 2, 3, 11], [1, 2, 4, 2], [2, 2, 5, 0x82], [4, 2, 6, 7]],
            bundle: 3,
            samplers: vec![[0, 4, 2, 3], [3, 5, 0, 1]],
            uavs: vec![[0, 2, 8, 2], [1, 2, 10, 11]],
            flags: 1,
            shift_base: 1,
            ..Data::default()
        }
    }

    #[test]
    fn a_program_with_everything_is_read_in_the_plans_terms() {
        let b = full().read().unwrap();
        assert_eq!(b.stage, Stage::Pixel);
        assert_eq!(
            b.words,
            [
                (0, Source::Constant { slot: 1, dword: 5 }),
                (3, Source::Table { slot: 2, packed: true }),
                (4, Source::Zero),
                (5, Source::QuadMask),
                (6, Source::RawShifts),
                (9, Source::FirstGroupX),
                (10, Source::Other(0x77)),
            ]
        );
        assert_eq!(b.word_count(), 12);
        assert_eq!((b.static_samplers[0].filter, b.static_samplers[0].address, b.static_samplers[0].lod_bias, b.static_samplers[0].max_lod), (0x15, [1, 2, 3], 0.5, 16.0));
        // The title's own root views stay, what came out of a table and the shared views do not stand among them.
        assert_eq!((&b.root_cbvs[..], &b.root_srvs[..], &b.root_uavs[..], b.system), (&[6u8][..], &[3u8][..], &[7u8][..], true));
        assert_eq!(b.cbvs[1], Constants { register: 129, slot: 2, entry: 7 });
        assert_eq!(b.raw_srvs[0], RawBuffer { register: 128, slot: 2, entry: 9, max_bytes: 64 });
        // A raw view at t0 has the last of the sixteen shifts, the first unordered one the next below the raw views at t.
        assert_eq!(b.srvs[0], (0, TableView { shift_index: 15, slot: 2, entry: 3, shape: 11 }));
        assert_eq!(b.srvs[2], (2, TableView { shift_index: 0xff, slot: 2, entry: 5, shape: 0x82 }));
        assert_eq!(b.uavs[1], (1, TableView { shift_index: 13, slot: 2, entry: 10, shape: 11 }));
        let (own, shared) = b.split_srvs();
        assert_eq!((own.len(), shared.len(), shared[0].0), (1, 3, 1));
        assert_eq!(b.samplers[1], SamplerRun { register: 3, slot: 5, first: 0, count: 1 });
        // Word 24 of a table is in its record 3.
        assert_eq!(b.halves, [(1, 1), (2, 3)]);
        assert_eq!(b.slot_entries, [(2, 1), (2, 4)]);
    }

    #[test]
    fn a_program_that_reads_nothing_is_one_too() {
        let b = Data::of(COMPUTE).read().unwrap();
        assert_eq!((b.stage, b.word_count(), b.system, b.bundle), (Stage::Compute, 0, false, 0));
        assert_eq!(Data::of(MESH).read().unwrap().stage, Stage::Mesh);
        assert_eq!(Data::of(VERTEX).with_words(5).read().unwrap().word_count(), 8);
    }

    #[test]
    fn one_view_alone_has_a_table_of_its_own() {
        let mut d = Data::of(PIXEL);
        (d.srvs, d.bundle) = (vec![[0, 2, 3, 2]], 1);
        let b = d.read().unwrap();
        assert_eq!((b.split_srvs().0.len(), b.bundle), (1, 0));
    }

    #[test]
    fn a_table_word_says_where_the_program_wants_its_shifts() {
        let mut d = Data::of(VERTEX);
        d.words = vec![[0, 2, TABLE, 0]];
        assert_eq!(d.read().unwrap().words, [(0, Source::Table { slot: 2, packed: false })]);
        d.flags = 1;
        assert_eq!(d.read().unwrap().words, [(0, Source::Table { slot: 2, packed: true })]);
    }

    /// Cut anywhere or with a byte too many, the data is refused and nothing panics.
    #[test]
    fn data_of_another_length_is_refused() {
        let whole = full().written();
        for n in 0..whole.len() {
            assert!(Bindings::read(&whole[..n]).is_err(), "{n} of {} bytes", whole.len());
        }
        let mut longer = whole.clone();
        longer.insert(whole.len() - DIGEST, 0);
        assert!(Bindings::read(&longer).unwrap_err().contains("1 bytes behind"));
        assert!(Bindings::read(b"VSH4").unwrap_err().contains("tag"));
    }

    /// Any single word of it changed to a huge one: an answer, no panic and no memory for a list that cannot be there.
    #[test]
    fn a_wrong_word_anywhere_is_survived() {
        let whole = full().written();
        for at in 4..whole.len() - 3 {
            for v in [u32::MAX, 0x8000_0000, 0x4000_0001, 256, 64] {
                let mut data = whole.clone();
                data[at..at + 4].copy_from_slice(&v.to_le_bytes());
                let _ = Bindings::read(&data);
            }
        }
    }

    #[test]
    fn what_is_not_understood_is_refused_with_its_reason() {
        let refused = |change: &dyn Fn(&mut Data), why: &str| {
            let mut d = full();
            change(&mut d);
            let said = d.read().expect_err(why);
            assert!(said.contains(why), "{said:?} for {why:?}");
        };
        refused(&|d| d.stage = 3, "stage number 3");
        refused(&|d| d.code = vec![1], "code inside");
        refused(&|d| d.words[0][2] = 4, "source of kind 4");
        refused(&|d| d.words[1][3] = 2, "source of kind 2 at 2");
        refused(&|d| d.words[1][0] = 0, "word 0 of the constants twice");
        refused(&|d| d.words[1][0] = 64, "out of reach");
        refused(&|d| d.words[0][1] = 256, "a root parameter numbered 256");
        refused(&|d| d.indexed = vec![[0; 5]], "chosen by a root constant");
        refused(&|d| d.flags = 2, "flags 0x2");
        refused(&|d| d.halves[0][1] = 9, "word 9 of a table");
        refused(&|d| d.slot_views[0][1] = u32::MAX, "places the program works out");
        // A register and its entry belong together, in each direction.
        refused(&|d| d.roots[0].push(130), "with entries for [128, 129]");
        refused(&|d| d.cbvs.truncate(1), "with entries for [128]");
        refused(&|d| d.roots[1].push(200), "with entries for [128, 129]");
        refused(&|d| d.roots[1].push(3), "twice");
        refused(&|d| d.roots[1].push(255), "twice");
        refused(&|d| d.roots[2].push(128), "with entries for []");
        // Views: rising registers, a shape there is, a shift of their own.
        refused(&|d| d.srvs.swap(0, 1), "behind a higher register");
        refused(&|d| d.srvs[1][3] = 12, "shape 12");
        refused(&|d| d.srvs[1][3] = 0, "shape 0");
        refused(&|d| d.srvs[1][3] = 0x142, "a view's shape numbered 322");
        // (The raw views of both kinds share the sixteen places: without the base u0 takes that of t0.)
        refused(&|d| (d.shift_base, d.uavs[0][3]) = (0, 11), "a raw view's shift, which another has");
        refused(&|d| d.srvs[3] = [16, 2, 6, 11], "no place for its shift");
        refused(&|d| d.raw_srvs[1][0] = 144, "with entries for [128, 144]");
        refused(&|d| d.bundle = 5, "5 views of 4");
        refused(&|d| d.samplers[1][0] = 2, "1 samplers from s2 on");
        refused(&|d| d.samplers[1][3] = 0, "0 samplers");
    }

    /// A program that traces rays through two structures and looks up the corners of what it hits in one of them.
    pub(crate) fn tracing() -> Data {
        let mut d = Data::of(COMPUTE);
        d.words = vec![[0, 1, TABLE, 0], [1, 1, ADDRESS, 8], [2, 1, ADDRESS_HIGH, 8]];
        d.roots = [vec![], vec![128, 248, 249, 252], vec![6, 248, 254]];
        d.raw_srvs = vec![[128, 1, 9, 0], [248, 1, 1, 1], [249, 1, 4, 0]];
        d
    }

    #[test]
    fn structures_for_rays_stand_among_the_raw_buffers() {
        let b = tracing().read().unwrap();
        assert_eq!(b.structures, [Structure { register: 248, slot: 1, entry: 1, places: true }, Structure { register: 249, slot: 1, entry: 4, places: false }]);
        assert_eq!(b.raw_srvs, [RawBuffer { register: 128, slot: 1, entry: 9, max_bytes: 0 }]);
        // Neither they nor the pool are root views of the title's; the shared views are asked for as ever.
        assert_eq!((&b.root_srvs[..], &b.root_uavs[..], b.system), (&[][..], &[6u8][..], true));
        assert_eq!(b.words[1..], [(1, Source::Address { slot: 1, entry: 1, high: false }), (2, Source::Address { slot: 1, entry: 1, high: true })]);

        let refused = |change: &dyn Fn(&mut Data), why: &str| {
            let mut d = tracing();
            change(&mut d);
            let said = d.read().expect_err(why);
            assert!(said.contains(why), "{said:?} for {why:?}");
        };
        refused(&|d| d.raw_srvs[1][3] = 2, "a structure for rays that wants 2");
        // The registers have to be there for each, and for nothing else.
        refused(&|d| d.raw_srvs.truncate(2), "with entries for [128, 248]");
        refused(&|d| d.roots[1].retain(|&t| t != 248), "with entries for [128, 248, 249]");
        refused(&|d| d.roots[2].retain(|&u| u != 254), "with entries for [248, 254]");
        refused(&|d| d.raw_srvs[1][3] = 0, "with entries for []");
        // An address out of the middle of a record is no word we know.
        let mut d = tracing();
        d.words[1][3] = 9;
        assert_eq!(d.read().unwrap().words[1], (1, Source::Other(0x101)));
    }

    #[test]
    fn a_raw_buffer_past_the_sixteen_shifts_is_refused() {
        let mut d = Data::of(MESH);
        (d.roots[1], d.raw_srvs) = (vec![144], vec![[144, 2, 0, 16]]);
        assert!(d.read().unwrap_err().contains("place 16"));
    }
}
