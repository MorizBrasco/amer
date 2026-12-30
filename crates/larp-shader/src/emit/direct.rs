//! (12-19, M5 step 2) The decode a translated program will run to turn a
//! record of the game's own descriptor table into the word a table's list
//! holds for the entry, written as plain functions over numbers
//! ([`direct_word`]: nothing in them reads a heap or emits an instruction).
//! Step 3 added [`emit_direct_word`], the same decode written as
//! instructions, which the lowering uses for a table's descriptors under
//! `LARP_DIRECT_TABLES`; a test runs every form through both. It is
//! the same logic as `larp-gpu`'s `descriptor::direct::direct_decode` (the
//! CPU model that matched today's lists on every entry it could decode),
//! kept in this crate so the lowering that comes next has one reference to
//! be written and tested against, with nothing from the layer in it: the
//! layer's constants are repeated below, and a test in `larp-gpu` holds
//! each of them, and the check word, to the layer's own.
//!
//! The decode reads only what a program could: the 32 bytes of the record
//! and a [`Directory`] of numbers the host publishes in card memory (the
//! kept-view key of each table entry and of each placed-table entry, the
//! serial of the frame set that owns each staging slot, the title addresses
//! the fed heap view shows, the null slot). A key holds the generation it
//! answers above and a host slot below, so a key left behind by a view that
//! ended fails the compare and is never taken for the record's.

use super::bitcode::{Bin, Cast, V, pred};
use super::shader::{
    DIRECT_DIRECTORY_ENTRIES, DIRECT_VERIFY_ENTRIES, Shader, direct_constants_slot, direct_owner_slot, direct_placed_slot,
    direct_table_slot, flags, heap_view_slot,
};
use super::{BYTES_IN_HEAP, CONSTANTS_IN_HEAP};

/// The first dword of a record (`larp-gpu`'s `descriptor::VIEW_TAG`).
pub const VIEW_TAG: u32 = u32::from_le_bytes(*b"vVIE");
/// The kind of a record is the top two bits of its generation: 0 a table
/// entry, then these.
pub const KIND_SHIFT: u32 = 30;
pub const KIND_CONSTANT: u32 = 1;
pub const KIND_PLACED: u32 = 2;
pub const KIND_MIP: u32 = 3;
/// The generation below the kind bits.
pub const GENERATIONS: u32 = (1 << KIND_SHIFT) - 1;
/// Bits of a constant buffer view's address in its record; the 15 above are
/// its size.
pub const CONSTANT_ADDRESS_BITS: u32 = 47;
/// The flag a key's generation carries for a view of a texture (it is
/// masked off to compare with a record's generation).
pub const TEXTURE: u32 = 1 << 31;
/// The place a record carries for an entry of the placed table: the words
/// before it are the entry's number and generation.
pub const ENTRY: u32 = 0xFFFF_FE00;
/// The place a record carries for bytes of the fed heap: the words before
/// it are their length and their address.
pub const BYTES: u32 = 0xFFFF_FD00;

/// What a program can read besides the record.
pub trait Directory {
    /// Table entry `i`'s key: the generation it answers (with [`TEXTURE`])
    /// above, its host slot below; 0 none.
    fn table_key(&self, i: u32) -> u64;
    /// The same for an entry of the placed table.
    fn placed_key(&self, entry: u32) -> u64;
    /// The first staging slot's heap index and the serial of the frame set
    /// that owns staging slot `slot` (0 none); none past the region.
    fn frame_owner(&self, slot: u32) -> Option<(u32, u64)>;
    /// The title addresses the fed heap view shows.
    fn fed_range(&self) -> Option<(u64, u64)>;
    /// The host slot of no view.
    fn null_slot(&self) -> u32;
}

/// The forms of record the decode tells apart (as `direct::Form`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Form {
    Plain,
    PlacedEntry,
    MipEntry,
    Bytes,
    Frame,
    Constant,
    NoRecord,
    PlacedNothing,
    MipNothing,
    Other,
}

/// Why a record cannot be decoded from what a program reads (as
/// `direct::Why`): the program takes the null slot and the host counts it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Why {
    KeyStale,
    PlacedKeyStale,
    CheckFails,
    SetEnded,
    OutsideFed,
    ConstantsElsewhere,
    NothingCarried,
    Other,
}

/// The check word a record of words `i`, `generation` carries for the
/// carried words `slot`, `serial`, `position`: what a program computes to
/// know the carried words are the record's own. A 64-bit multiply and
/// xor-shift mix, bit for bit `larp-gpu`'s `stage::carried_words`.
pub fn check_of(i: u32, generation: u32, slot: u32, serial: u64, position: u32) -> u32 {
    let w0 = u64::from(generation) << 32 | u64::from(i);
    let w1 = u64::from(slot) | (serial & 0xFFFF_FFFF) << 32;
    let w2 = (serial >> 32) | u64::from(position) << 32;
    let mut h = w0.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ w1.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h = (h ^ (h >> 30)).wrapping_mul(0x94D0_49BB_1331_11EB) ^ w2;
    h = (h ^ (h >> 27)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    ((h ^ (h >> 31)) >> 32) as u32 | 1
}

/// Where `len` bytes at title address `address` lie in the fed heap view,
/// in 16-byte units.
fn in_fed(dir: &impl Directory, address: u64, len: u64) -> Option<u32> {
    let (start, end) = dir.fed_range()?;
    (address >= start && address.saturating_add(len) <= end && (address - start).is_multiple_of(16))
        .then(|| ((address - start) / 16) as u32)
}

/// Whether key `key` answers for records of `generation`.
fn answers(key: u64, generation: u32) -> bool {
    key != 0 && (key >> 32) as u32 & !TEXTURE == generation
}

/// The word a program takes for the 32-byte record `words` (as the heap
/// holds it: four little-endian qwords): a host view slot, or the fed-heap
/// form (`BYTES_IN_HEAP` or `CONSTANTS_IN_HEAP` with the offset in 16-byte
/// units), the same word the lists hold; and the form of record it was. A
/// record that is no view takes the null slot.
pub fn direct_word(words: [u64; 4], dir: &impl Directory) -> (Form, Result<u32, Why>) {
    // Dword `k` of the record.
    let w = |k: usize| (words[k / 2] >> (32 * (k % 2))) as u32;
    let (tag, i, generation) = (w(0), w(1), w(2));
    let [c0, c1, c2, position, check] = [w(3), w(4), w(5), w(6), w(7)];
    if tag != VIEW_TAG {
        return (Form::NoRecord, Ok(dir.null_slot()));
    }
    let kind = generation >> KIND_SHIFT;
    if kind == KIND_CONSTANT {
        let bits = u64::from(generation & GENERATIONS) << 32 | u64::from(i);
        let address = bits & ((1u64 << CONSTANT_ADDRESS_BITS) - 1);
        let code = (bits >> CONSTANT_ADDRESS_BITS) as u32;
        let size = if code >> 14 == 0 { code } else { (code & 0x3fff) << 8 };
        let word = (address != 0 && size != 0)
            .then(|| in_fed(dir, address, u64::from(size)))
            .flatten()
            .map(|units| CONSTANTS_IN_HEAP | units)
            .ok_or(Why::ConstantsElsewhere);
        return (Form::Constant, word);
    }
    if kind == 0 {
        let key = dir.table_key(i);
        return (Form::Plain, if answers(key, generation) { Ok(key as u32) } else { Err(Why::KeyStale) });
    }
    if kind != KIND_PLACED && kind != KIND_MIP {
        return (Form::Other, Err(Why::Other));
    }
    let mip = kind == KIND_MIP;
    if check == 0 {
        return (if mip { Form::MipNothing } else { Form::PlacedNothing }, Err(Why::NothingCarried));
    }
    if position == ENTRY && c2 == 0 {
        let form = if mip { Form::MipEntry } else { Form::PlacedEntry };
        if check_of(i, generation, c0, u64::from(c1), ENTRY) != check {
            return (form, Err(Why::CheckFails));
        }
        let key = dir.placed_key(c0);
        return (form, if answers(key, c1) { Ok(key as u32) } else { Err(Why::PlacedKeyStale) });
    }
    if mip {
        return (Form::Other, Err(Why::Other));
    }
    let serial = u64::from(c1) | u64::from(c2) << 32;
    if position == BYTES {
        // The words before the place are the length and the address.
        if check_of(i, generation, c0, serial, BYTES) != check {
            return (Form::Bytes, Err(Why::CheckFails));
        }
        let word = in_fed(dir, serial, u64::from(c0))
            .map(|units| BYTES_IN_HEAP | units)
            .ok_or(Why::OutsideFed);
        return (Form::Bytes, word);
    }
    if position == ENTRY || serial == 0 {
        return (Form::Other, Err(Why::Other));
    }
    if check_of(i, generation, c0, serial, position) != check {
        return (Form::Frame, Err(Why::CheckFails));
    }
    let word = match dir.frame_owner(c0) {
        Some((base, owner)) if owner == serial => base.checked_add(c0).ok_or(Why::SetEnded),
        _ => Err(Why::SetEnded),
    };
    (Form::Frame, word)
}

/// (12-19, M5 step 3) The instructions the program runs for [`direct_word`]:
/// `record` is the byte of the fed heap view (`i32`) the 32-byte record
/// begins at; the result is the `i32` the table's list would hold for the
/// entry, which everything downstream of a table read takes as it is.
///
/// **No branches.** The decode is written as selects over loads that are all
/// made: a read through a view at an offset past its end gives zero (the
/// views have a size), and a zero record has no tag, so every path that cannot
/// be decoded ends at the null slot, as [`direct_word`] returns it. This keeps
/// the block the program is in (`self.cur` of the lowering) the block it was.
/// The price is seven loads where a branching decode would make two to four;
/// a shared decode, or a branch on the record's kind, is for a measurement
/// to ask for.
///
/// Every index the program takes from the record is held below
/// [`DIRECT_DIRECTORY_ENTRIES`] before it is made an offset (one that is not
/// loads entry 0 and is thrown away by the select that follows), so no offset
/// wraps onto another entry's bytes or reaches far past a view (a read
/// that is not bounded faults some hosts: see `Shader::op`'s clamp).
///
/// The one thing [`direct_word`] says that this does not: a fed range that is
/// not made (`end` is 0) takes no bytes or constants (the model's `None`).
pub(crate) fn emit_direct_word(s: &mut Shader, c: usize, record: V) -> V {
    emit_direct_word_at(s, c, record, None)
}

/// (12-20, M5 step 8) [`emit_direct_word`], with `sample` the address the program computed for the record
/// (`record` is it less its low five bits): given, and with `LARP_DIRECT_VERIFY_GPU` on, the decode also
/// stores what it decoded to the verify ring, to an entry its record's place picks, if bit 0 of `sample` is set
/// (the host sets it, for each table, of a draw it samples: a dword offset has no bit 0), else to the ring's
/// sink entry. The store is made in the block the decode is in, with no branch, so the program's blocks are
/// what they were. The word returned is the same.
pub(crate) fn emit_direct_word_at(s: &mut Shader, c: usize, record: V, sample: Option<V>) -> V {
    s.flags |= flags::INT64;
    let fed_view = s.fixed_raw_view(c, heap_view_slot());
    let table_view = s.fixed_raw_view(c, direct_table_slot());
    let placed_view = s.fixed_raw_view(c, direct_placed_slot());
    let owner_view = s.fixed_raw_view(c, direct_owner_slot());
    let constants_view = s.fixed_raw_view(c, direct_constants_slot());
    let mut e = Emit { s, c };
    let (zero, sixteen) = (e.k(0), e.k(16));
    // The record's eight dwords, then the four qwords of constants.
    let second = e.bin(Bin::Add, record, sixteen);
    let (first, rest) = (e.load(fed_view, record, 15, false), e.load(fed_view, second, 15, false));
    let w = [first[0], first[1], first[2], first[3], rest[0], rest[1], rest[2], rest[3]];
    let [tag, i, generation, c0, c1, c2, position, check] = w;
    let (low, high) = (e.load(constants_view, zero, 15, true), e.load(constants_view, sixteen, 15, true));
    let (base, null) = (low[0], low[2]);
    let (fed_start, fed_end) = (e.join(high[0], high[1]), e.join(high[2], high[3]));

    let tag_ok = {
        let want = e.k(VIEW_TAG);
        e.cmp(pred::EQ, tag, want)
    };
    let kind = {
        let shift = e.k(KIND_SHIFT);
        e.bin(Bin::LShr, generation, shift)
    };
    let is_kind = |e: &mut Emit, n: u32| {
        let n = e.k(n);
        e.cmp(pred::EQ, kind, n)
    };
    let is_plain = is_kind(&mut e, 0);
    let is_constant = is_kind(&mut e, KIND_CONSTANT);
    let is_placed = is_kind(&mut e, KIND_PLACED);
    // Placed or mip: the two kinds that carry words of their own.
    let is_carrying = {
        let (one, top) = (e.k(1), e.k(KIND_PLACED >> 1));
        let half = e.bin(Bin::LShr, kind, one);
        e.cmp(pred::EQ, half, top)
    };

    // A plain table entry: its key, if it answers the record's generation.
    let (in_table, key_lo, key_hi) = e.keyed(table_view, i);
    let answers_i = e.answers(key_lo, key_hi, generation);
    let plain_ok = e.and(in_table, answers_i);

    // A constant buffer view: its address and size are in the record's own
    // bits, and it must lie in the fed heap view.
    let generation_bits = {
        let mask = e.k(GENERATIONS);
        e.and(generation, mask)
    };
    let address_high = {
        let mask = e.k((1 << (CONSTANT_ADDRESS_BITS - 32)) - 1);
        e.and(generation_bits, mask)
    };
    let address = e.join(i, address_high);
    let code = {
        let shift = e.k(CONSTANT_ADDRESS_BITS - 32);
        e.bin(Bin::LShr, generation_bits, shift)
    };
    let size = {
        let (fourteen, low_bits, eight) = (e.k(14), e.k(0x3fff), e.k(8));
        let scale = e.bin(Bin::LShr, code, fourteen);
        let small = e.cmp(pred::EQ, scale, zero);
        let units = e.bin(Bin::And, code, low_bits);
        let scaled = e.bin(Bin::Shl, units, eight);
        e.sel(small, code, scaled)
    };
    let zero64 = e.k64(0);
    let size64 = e.zext(size);
    let (constant_fed, constant_units) = e.in_fed(address, size64, fed_start, fed_end);
    let constant_ok = {
        let (placed, sized) = (e.cmp(pred::NE, address, zero64), e.cmp(pred::NE, size, zero));
        let both = e.and(placed, sized);
        e.and(both, constant_fed)
    };
    let constant_word = {
        let flag = e.k(CONSTANTS_IN_HEAP);
        e.bin(Bin::Or, flag, constant_units)
    };

    // A placed record: the check word binds what it carries, one check for
    // its three forms (the entry's carried words are its entry and
    // generation: the serial's high dword is 0).
    let serial = e.join(c1, c2);
    let computed = e.check_of(i, generation, c0, c1, c2, position);
    let checked = {
        let (same, carried) = (e.cmp(pred::EQ, computed, check), e.cmp(pred::NE, check, zero));
        e.and(same, carried)
    };
    let (at_entry, at_bytes) = {
        let (entry, bytes) = (e.k(ENTRY), e.k(BYTES));
        (e.cmp(pred::EQ, position, entry), e.cmp(pred::EQ, position, bytes))
    };
    let entry_form = {
        let high_zero = e.cmp(pred::EQ, c2, zero);
        e.and(at_entry, high_zero)
    };
    let (not_entry, not_at_bytes, not_at_entry) = (e.not(entry_form), e.not(at_bytes), e.not(at_entry));
    // (a mip record carries an entry or nothing it can use)
    let placed_other = e.and(not_entry, is_placed);

    // ... an entry of the placed table.
    let (in_placed, placed_lo, placed_hi) = e.keyed(placed_view, c0);
    let answers_c1 = e.answers(placed_lo, placed_hi, c1);
    let entry_ok = {
        let (form, seen) = (e.and(entry_form, checked), e.and(in_placed, answers_c1));
        e.and(form, seen)
    };

    // ... bytes of the fed heap view, `c0` of them from title address `serial`.
    let len64 = e.zext(c0);
    let (bytes_fed, bytes_units) = e.in_fed(serial, len64, fed_start, fed_end);
    let bytes_ok = {
        let form = e.and(placed_other, at_bytes);
        let form = e.and(form, checked);
        e.and(form, bytes_fed)
    };
    let bytes_word = {
        let flag = e.k(BYTES_IN_HEAP);
        e.bin(Bin::Or, flag, bytes_units)
    };

    // ... a staging slot `c0` of a frame set, while the set `serial` owns it.
    let (in_owners, owner_lo, owner_hi) = e.keyed(owner_view, c0);
    let owner = e.join(owner_lo, owner_hi);
    let owns = e.cmp(pred::EQ, owner, serial);
    let frame_word = e.bin(Bin::Add, base, c0);
    let no_wrap = e.cmp(pred::IUGE, frame_word, base);
    let frame_ok = {
        let serial_set = {
            let any = e.bin(Bin::Or, c1, c2);
            e.cmp(pred::NE, any, zero)
        };
        let form = e.and(placed_other, not_at_bytes);
        let form = e.and(form, not_at_entry);
        let form = e.and(form, serial_set);
        let form = e.and(form, checked);
        let held = e.and(in_owners, owns);
        let held = e.and(held, no_wrap);
        e.and(form, held)
    };

    // The first form that decodes, else the null slot.
    let carrying = e.and(tag_ok, is_carrying);
    let (frame_ok, bytes_ok, entry_ok) = (e.and(carrying, frame_ok), e.and(carrying, bytes_ok), e.and(carrying, entry_ok));
    let (plain_ok, constant_ok) = {
        let tagged_plain = e.and(tag_ok, is_plain);
        let tagged_constant = e.and(tag_ok, is_constant);
        (e.and(tagged_plain, plain_ok), e.and(tagged_constant, constant_ok))
    };
    let word = e.sel(frame_ok, frame_word, null);
    let word = e.sel(bytes_ok, bytes_word, word);
    let word = e.sel(entry_ok, placed_lo, word);
    let word = e.sel(constant_ok, constant_word, word);
    let word = e.sel(plain_ok, key_lo, word);
    if let Some(sample) = sample.filter(|_| super::direct_verify_gpu_enabled()) {
        e.report(sample, record, [i, generation], word);
    }
    word
}

/// The instructions of [`emit_direct_word`], in one block.
struct Emit<'a> {
    s: &'a mut Shader,
    c: usize,
}

impl Emit<'_> {
    fn k(&mut self, v: u32) -> V {
        self.s.m.i32(v)
    }

    fn k64(&mut self, v: u64) -> V {
        let t = self.s.m.int(64);
        self.s.m.int_const(t, v as i64)
    }

    fn bin(&mut self, op: Bin, a: V, b: V) -> V {
        self.s.m.bin(self.c, op, a, b)
    }

    fn and(&mut self, a: V, b: V) -> V {
        self.bin(Bin::And, a, b)
    }

    fn not(&mut self, a: V) -> V {
        let yes = self.s.m.bool(true);
        self.bin(Bin::Xor, a, yes)
    }

    fn cmp(&mut self, p: u8, a: V, b: V) -> V {
        self.s.m.cmp(self.c, p, a, b)
    }

    fn sel(&mut self, cond: V, a: V, b: V) -> V {
        self.s.m.select(self.c, cond, a, b)
    }

    fn zext(&mut self, v: V) -> V {
        let t = self.s.m.int(64);
        self.s.m.cast(self.c, Cast::ZExt, v, t)
    }

    fn trunc(&mut self, v: V) -> V {
        let t = self.s.t.i32;
        self.s.m.cast(self.c, Cast::Trunc, v, t)
    }

    /// The verify ring's store ([`emit_direct_word_at`]): the entry `record >> 5` picks of
    /// [`DIRECT_VERIFY_ENTRIES`] (past the sink entry 0), or the sink where bit 0 of `sample` is clear;
    /// it gets the record's byte with bit 0 set, the `word` decoded, and the record's `i` and generation.
    fn report(&mut self, sample: V, record: V, [i, generation]: [V; 2], word: V) {
        let (zero, one, five, four) = (self.k(0), self.k(1), self.k(5), self.k(4));
        let marked = self.bin(Bin::And, sample, one);
        let sampled = self.cmp(pred::NE, marked, zero);
        let place = self.bin(Bin::LShr, record, five);
        let mask = self.k(DIRECT_VERIFY_ENTRIES - 1);
        let place = self.and(place, mask);
        // (past entry 0, the sink)
        let entry = self.bin(Bin::Add, place, one);
        let byte = self.bin(Bin::Shl, entry, four);
        let at = self.sel(sampled, byte, zero);
        let first = self.bin(Bin::Or, record, one);
        self.s.direct_verify_report(self.c, at, [first, word, i, generation]);
    }

    /// The `i64` of dwords `lo` and `hi`.
    fn join(&mut self, lo: V, hi: V) -> V {
        let (lo, hi) = (self.zext(lo), self.zext(hi));
        let shift = self.k64(32);
        let hi = self.bin(Bin::Shl, hi, shift);
        self.bin(Bin::Or, lo, hi)
    }

    /// The dwords of a read through raw view `view` at byte `at` (as many as
    /// `mask` has bits). `safe` says `at` is proven below 2^31 - 64.
    fn load(&mut self, view: V, at: V, mask: u8, safe: bool) -> Vec<V> {
        let r = self.s.raw_buffer_load_i32(self.c, view, at, mask, 4, safe);
        (0..mask.count_ones()).map(|lane| self.s.m.extract(self.c, r, lane)).collect()
    }

    /// The key at `index` of the directory at `view`: whether the index lies
    /// in it, and its two dwords (the entry 0's where it does not).
    fn keyed(&mut self, view: V, index: V) -> (V, V, V) {
        let limit = self.k(DIRECT_DIRECTORY_ENTRIES);
        let inside = self.cmp(pred::IULT, index, limit);
        let zero = self.k(0);
        let held = self.sel(inside, index, zero);
        let three = self.k(3);
        let at = self.bin(Bin::Shl, held, three);
        let key = self.load(view, at, 3, true);
        (inside, key[0], key[1])
    }

    /// Whether the key of dwords `lo`, `hi` answers a record of `generation`
    /// (as `answers`): it is not 0 and carries that generation, the texture flag aside.
    fn answers(&mut self, lo: V, hi: V, generation: V) -> V {
        let zero = self.k(0);
        let any = self.bin(Bin::Or, lo, hi);
        let some = self.cmp(pred::NE, any, zero);
        let clear = self.k(!TEXTURE);
        let seen = self.and(hi, clear);
        let same = self.cmp(pred::EQ, seen, generation);
        self.and(some, same)
    }

    /// Whether `len` bytes at title address `address` (`i64`s) lie in the fed
    /// heap view `start..end`, and where, in 16-byte units (as `in_fed`).
    fn in_fed(&mut self, address: V, len: V, start: V, end: V) -> (V, V) {
        let zero = self.k64(0);
        let made = self.cmp(pred::NE, end, zero);
        let after = self.cmp(pred::IUGE, address, start);
        let last = self.bin(Bin::Add, address, len);
        let no_wrap = self.cmp(pred::IUGE, last, address);
        let before = self.cmp(pred::IULE, last, end);
        let rel = self.bin(Bin::Sub, address, start);
        let (fifteen, four) = (self.k64(15), self.k64(4));
        let off = self.and(rel, fifteen);
        let aligned = self.cmp(pred::EQ, off, zero);
        let inside = self.and(made, after);
        let inside = self.and(inside, no_wrap);
        let inside = self.and(inside, before);
        let inside = self.and(inside, aligned);
        let units = self.bin(Bin::LShr, rel, four);
        (inside, self.trunc(units))
    }

    /// [`check_of`] of dwords: `i`, `generation`, the carried `slot` and
    /// serial (`serial_lo`, `serial_hi`) and `position`.
    fn check_of(&mut self, i: V, generation: V, slot: V, serial_lo: V, serial_hi: V, position: V) -> V {
        let (w0, w1, w2) = (self.join(i, generation), self.join(slot, serial_lo), self.join(serial_hi, position));
        let [k0, k1, k2] = [0x9E37_79B9_7F4A_7C15, 0xBF58_476D_1CE4_E5B9, 0x94D0_49BB_1331_11EB].map(|k| self.k64(k));
        let (a, b) = (self.bin(Bin::Mul, w0, k0), self.bin(Bin::Mul, w1, k1));
        let h = self.bin(Bin::Xor, a, b);
        let mix = |e: &mut Self, h: V, by: u64| {
            let by = e.k64(by);
            let moved = e.bin(Bin::LShr, h, by);
            e.bin(Bin::Xor, h, moved)
        };
        let h = mix(self, h, 30);
        let h = self.bin(Bin::Mul, h, k2);
        let h = self.bin(Bin::Xor, h, w2);
        let h = mix(self, h, 27);
        let h = self.bin(Bin::Mul, h, k0);
        let h = mix(self, h, 31);
        let top = self.k64(32);
        let top = self.bin(Bin::LShr, h, top);
        let word = self.trunc(top);
        let one = self.k(1);
        self.bin(Bin::Or, word, one)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[derive(Default)]
    struct Dir {
        table: HashMap<u32, u64>,
        placed: HashMap<u32, u64>,
        owners: HashMap<u32, u64>,
        fed: Option<(u64, u64)>,
        base: u32,
        region: u32,
    }

    impl Directory for Dir {
        fn table_key(&self, i: u32) -> u64 {
            self.table.get(&i).copied().unwrap_or(0)
        }
        fn placed_key(&self, entry: u32) -> u64 {
            self.placed.get(&entry).copied().unwrap_or(0)
        }
        fn frame_owner(&self, slot: u32) -> Option<(u32, u64)> {
            (slot < self.region).then(|| (self.base, self.owners.get(&slot).copied().unwrap_or(0)))
        }
        fn fed_range(&self) -> Option<(u64, u64)> {
            self.fed
        }
        fn null_slot(&self) -> u32 {
            77
        }
    }

    const NULL: u32 = 77;

    fn dir() -> Dir {
        Dir { fed: Some((0x1000_0000, 0x1001_0000)), base: 500, region: 64, ..Dir::default() }
    }

    fn record(dwords: [u32; 8]) -> [u64; 4] {
        std::array::from_fn(|k| u64::from(dwords[2 * k]) | u64::from(dwords[2 * k + 1]) << 32)
    }

    fn view(i: u32, generation: u32, carried: [u32; 5]) -> [u64; 4] {
        record([VIEW_TAG, i, generation, carried[0], carried[1], carried[2], carried[3], carried[4]])
    }

    fn key(generation: u32, slot: u32) -> u64 {
        u64::from(generation) << 32 | u64::from(slot)
    }

    fn entry_record(kind: u32, i: u32, generation: u32, entry: u32, entry_generation: u32) -> [u64; 4] {
        let g = kind << KIND_SHIFT | generation;
        view(i, g, [entry, entry_generation, 0, ENTRY, check_of(i, g, entry, u64::from(entry_generation), ENTRY)])
    }

    #[test]
    fn a_record_without_the_tag_takes_the_null_slot() {
        let mut r = view(1, 5, [0; 5]);
        r[0] ^= 1;
        assert_eq!(direct_word(r, &dir()), (Form::NoRecord, Ok(NULL)));
        assert_eq!(direct_word([0; 4], &dir()), (Form::NoRecord, Ok(NULL)));
    }

    #[test]
    fn a_plain_entry_takes_its_key_when_the_generation_answers() {
        let mut d = dir();
        d.table.insert(9, key(5, 1234));
        assert_eq!(direct_word(view(9, 5, [0; 5]), &d), (Form::Plain, Ok(1234)));
        // The texture flag is not part of the generation.
        d.table.insert(9, key(5 | TEXTURE, 1234));
        assert_eq!(direct_word(view(9, 5, [0; 5]), &d), (Form::Plain, Ok(1234)));
    }

    #[test]
    fn a_plain_entry_with_no_key_or_another_generation_is_stale() {
        let mut d = dir();
        assert_eq!(direct_word(view(9, 5, [0; 5]), &d), (Form::Plain, Err(Why::KeyStale)));
        d.table.insert(9, key(6, 1234));
        assert_eq!(direct_word(view(9, 5, [0; 5]), &d), (Form::Plain, Err(Why::KeyStale)));
        d.table.insert(9, key(5, 1234));
        assert_eq!(direct_word(view(9, 5, [0; 5]), &d).1, Ok(1234));
        // Cleared by a forget: the key is 0 again.
        d.table.insert(9, 0);
        assert_eq!(direct_word(view(9, 5, [0; 5]), &d), (Form::Plain, Err(Why::KeyStale)));
    }

    #[test]
    fn a_placed_or_mip_record_that_carries_an_entry_reads_the_placed_key() {
        let mut d = dir();
        d.placed.insert(40, key(3 | TEXTURE, 900));
        assert_eq!(direct_word(entry_record(KIND_PLACED, 7, 11, 40, 3), &d), (Form::PlacedEntry, Ok(900)));
        assert_eq!(direct_word(entry_record(KIND_MIP, 7, 11, 40, 3), &d), (Form::MipEntry, Ok(900)));
        // The entry ended ([`left`]: the key cleared, or given out again at
        // another generation).
        d.placed.insert(40, key(4, 901));
        assert_eq!(
            direct_word(entry_record(KIND_PLACED, 7, 11, 40, 3), &d),
            (Form::PlacedEntry, Err(Why::PlacedKeyStale))
        );
        d.placed.insert(40, 0);
        assert_eq!(
            direct_word(entry_record(KIND_MIP, 7, 11, 40, 3), &d),
            (Form::MipEntry, Err(Why::PlacedKeyStale))
        );
    }

    #[test]
    fn carried_words_that_fail_their_check_are_not_taken() {
        let mut d = dir();
        d.placed.insert(40, key(3, 900));
        let mut r = entry_record(KIND_PLACED, 7, 11, 40, 3);
        r[3] ^= 1 << 32; // the check word
        assert_eq!(direct_word(r, &d), (Form::PlacedEntry, Err(Why::CheckFails)));
        // The record's own generation changed under the check.
        let mut r = entry_record(KIND_PLACED, 7, 11, 40, 3);
        r[1] ^= 1;
        assert_eq!(direct_word(r, &d), (Form::PlacedEntry, Err(Why::CheckFails)));
        // A check of another record's words.
        let g = KIND_PLACED << KIND_SHIFT | 11;
        let other = check_of(8, g, 40, 3, ENTRY);
        let r = view(7, g, [40, 3, 0, ENTRY, other]);
        assert_eq!(direct_word(r, &d), (Form::PlacedEntry, Err(Why::CheckFails)));
    }

    #[test]
    fn placed_and_mip_records_that_carry_nothing_need_a_lookup() {
        let d = dir();
        let p = view(7, KIND_PLACED << KIND_SHIFT | 11, [0; 5]);
        let m = view(7, KIND_MIP << KIND_SHIFT | 11, [0; 5]);
        assert_eq!(direct_word(p, &d), (Form::PlacedNothing, Err(Why::NothingCarried)));
        assert_eq!(direct_word(m, &d), (Form::MipNothing, Err(Why::NothingCarried)));
    }

    fn bytes_record(i: u32, generation: u32, at: u64, len: u32) -> [u64; 4] {
        let g = KIND_PLACED << KIND_SHIFT | generation;
        view(i, g, [len, at as u32, (at >> 32) as u32, BYTES, check_of(i, g, len, at, BYTES)])
    }

    #[test]
    fn a_bytes_record_names_its_place_in_the_fed_heap() {
        let d = dir();
        assert_eq!(
            direct_word(bytes_record(2, 4, 0x1000_0040, 256), &d),
            (Form::Bytes, Ok(BYTES_IN_HEAP | 4))
        );
        // To the last byte of the view.
        assert_eq!(direct_word(bytes_record(2, 4, 0x1000_FF00, 256), &d).1, Ok(BYTES_IN_HEAP | 0xFF0));
        // Past its end, before its start, off 16 bytes: outside.
        for at in [0x1000_FF10u64, 0x0FFF_FFF0, 0x1000_0008] {
            assert_eq!(direct_word(bytes_record(2, 4, at, 256), &d), (Form::Bytes, Err(Why::OutsideFed)));
        }
        // No fed heap view yet.
        let none = Dir { fed: None, ..dir() };
        assert_eq!(direct_word(bytes_record(2, 4, 0x1000_0040, 256), &none).1, Err(Why::OutsideFed));
        // A bad check.
        let mut r = bytes_record(2, 4, 0x1000_0040, 256);
        r[3] ^= 1 << 32; // the check word
        assert_eq!(direct_word(r, &d), (Form::Bytes, Err(Why::CheckFails)));
    }

    fn frame_record(i: u32, generation: u32, slot: u32, serial: u64, position: u32) -> [u64; 4] {
        let g = KIND_PLACED << KIND_SHIFT | generation;
        view(i, g, [slot, serial as u32, (serial >> 32) as u32, position, check_of(i, g, slot, serial, position)])
    }

    #[test]
    fn a_frame_record_takes_its_staging_slot_while_its_set_owns_it() {
        let mut d = dir();
        let serial = 0x1_0000_0003u64;
        d.owners.insert(5, serial);
        assert_eq!(direct_word(frame_record(2, 4, 5, serial, 9), &d), (Form::Frame, Ok(505)));
        // Another set owns the slot, or none: the set ended.
        d.owners.insert(5, serial + 1);
        assert_eq!(direct_word(frame_record(2, 4, 5, serial, 9), &d), (Form::Frame, Err(Why::SetEnded)));
        d.owners.insert(5, 0);
        assert_eq!(direct_word(frame_record(2, 4, 5, serial, 9), &d), (Form::Frame, Err(Why::SetEnded)));
        // A slot past the region.
        d.owners.insert(64, serial);
        assert_eq!(direct_word(frame_record(2, 4, 64, serial, 9), &d), (Form::Frame, Err(Why::SetEnded)));
        // A bad check does not reach the owner.
        d.owners.insert(5, serial);
        let mut r = frame_record(2, 4, 5, serial, 9);
        r[3] ^= 1 << 32;
        assert_eq!(direct_word(r, &d), (Form::Frame, Err(Why::CheckFails)));
        // A base past the heap's index range does not wrap.
        d.base = u32::MAX;
        assert_eq!(direct_word(frame_record(2, 4, 5, serial, 9), &d), (Form::Frame, Err(Why::SetEnded)));
    }

    fn constant_record(address: u64, code: u32) -> [u64; 4] {
        let bits = address | u64::from(code) << CONSTANT_ADDRESS_BITS;
        view(bits as u32, KIND_CONSTANT << KIND_SHIFT | (bits >> 32) as u32, [0; 5])
    }

    #[test]
    fn a_constant_record_names_its_bytes_in_the_fed_heap() {
        let d = dir();
        // A size under 2^14 is bytes; above, its code is in units of 256.
        assert_eq!(direct_word(constant_record(0x1000_0100, 64), &d), (Form::Constant, Ok(CONSTANTS_IN_HEAP | 16)));
        assert_eq!(
            direct_word(constant_record(0x1000_0100, 1 << 14 | 2), &d),
            (Form::Constant, Ok(CONSTANTS_IN_HEAP | 16))
        );
        // Over the end by a byte.
        assert_eq!(
            direct_word(constant_record(0x1000_FFD0, 64), &d),
            (Form::Constant, Err(Why::ConstantsElsewhere))
        );
        // Null, empty, outside.
        for (address, code) in [(0, 64), (0x1000_0100, 0), (0x2000_0000, 64)] {
            assert_eq!(
                direct_word(constant_record(address, code), &d),
                (Form::Constant, Err(Why::ConstantsElsewhere))
            );
        }
    }

    #[test]
    fn records_of_no_form_the_decode_knows_are_other() {
        let d = dir();
        let g = KIND_PLACED << KIND_SHIFT | 11;
        // A mip record that carries no entry.
        let m = KIND_MIP << KIND_SHIFT | 11;
        assert_eq!(direct_word(view(7, m, [3, 4, 5, 6, 1]), &d), (Form::Other, Err(Why::Other)));
        // A placed record at an entry's place whose high word is not 0.
        assert_eq!(direct_word(view(7, g, [3, 4, 5, ENTRY, 1]), &d), (Form::Other, Err(Why::Other)));
        // A frame record with no serial.
        assert_eq!(direct_word(view(7, g, [3, 0, 0, 6, 1]), &d), (Form::Other, Err(Why::Other)));
    }

    #[test]
    fn the_check_word_is_never_zero_and_depends_on_every_input() {
        let base = check_of(1, 2, 3, 4, 5);
        assert_ne!(base, 0);
        assert_eq!(base & 1, 1);
        for other in [
            check_of(9, 2, 3, 4, 5),
            check_of(1, 9, 3, 4, 5),
            check_of(1, 2, 9, 4, 5),
            check_of(1, 2, 3, 9, 5),
            check_of(1, 2, 3, 4 | 1 << 32, 5),
            check_of(1, 2, 3, 4, 9),
        ] {
            assert_ne!(other, base);
        }
    }

    // (12-19, M5 step 3) The emitted decode against the model above: each
    // case is run through [`direct_word`] and through the instructions
    // [`emit_direct_word`] writes (evaluated, over what the card would show),
    // and both must give the same word, the null slot where the model has none.

    /// The byte of the fed heap view the record lies at in these tests.
    const RECORD_AT: u32 = 0x40;

    /// What a program reads at `byte` of the view at heap slot `slot`: the
    /// fed heap view holds `record` at [`RECORD_AT`] and zeros elsewhere, the
    /// directories hold `d`'s keys and owners as the layer publishes them, and
    /// a view answers zero past its end.
    fn card(d: &Dir, record: [u64; 4], slot: u32, byte: u32) -> u32 {
        let dword = |q: u64| (q >> (32 * (byte / 4 % 2))) as u32;
        let keyed = |m: &HashMap<u32, u64>, entries: u32| {
            if byte / 8 < entries { m.get(&(byte / 8)).copied().map_or(0, dword) } else { 0 }
        };
        if slot == heap_view_slot() {
            let at = byte.wrapping_sub(RECORD_AT);
            if at < 32 { dword(record[(at / 8) as usize]) } else { 0 }
        } else if slot == direct_table_slot() {
            keyed(&d.table, DIRECT_DIRECTORY_ENTRIES)
        } else if slot == direct_placed_slot() {
            keyed(&d.placed, DIRECT_DIRECTORY_ENTRIES)
        } else if slot == direct_owner_slot() {
            keyed(&d.owners, d.region)
        } else if slot == direct_constants_slot() {
            let (start, end) = d.fed.unwrap_or((0, 0));
            let constants = [u64::from(d.base), u64::from(NULL), start, end];
            if byte < 32 { dword(constants[(byte / 8) as usize]) } else { 0 }
        } else {
            panic!("a read through slot {slot}")
        }
    }

    /// The word the instructions give for `record` over `d`.
    fn emitted(d: &Dir, record: [u64; 4]) -> u32 {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let at = s.m.i32(RECORD_AT);
        let word = emit_direct_word(&mut s, entry, at);
        s.m.evaluate(word, &|slot, byte| card(d, record, slot, byte)) as u32
    }

    /// Checks the instructions give the model's word (the null slot for a
    /// record it cannot decode) and that the model finds `form`; the model's
    /// answer.
    fn agrees(d: &Dir, record: [u64; 4], form: Form) -> Result<u32, Why> {
        let (found, model) = direct_word(record, d);
        assert_eq!(found, form);
        assert_eq!(emitted(d, record), model.unwrap_or(NULL), "{found:?} {model:?}");
        model
    }

    #[test]
    fn the_emitted_decode_reads_only_the_fixed_views() {
        let mut s = Shader::new(false);
        let entry = s.entry;
        let at = s.m.i32(RECORD_AT);
        let word = emit_direct_word(&mut s, entry, at);
        let mut d = dir();
        d.table.insert(9, key(5, 1234));
        let touched = std::cell::RefCell::new(std::collections::BTreeSet::new());
        let got = s.m.evaluate(word, &|slot, byte| {
            touched.borrow_mut().insert(slot);
            card(&d, view(9, 5, [0; 5]), slot, byte)
        });
        assert_eq!(got, 1234);
        let mut fixed = vec![
            heap_view_slot(),
            direct_table_slot(),
            direct_placed_slot(),
            direct_owner_slot(),
            direct_constants_slot(),
        ];
        fixed.sort_unstable();
        // (12-20: a subset, not all five: the evaluation reads only the
        // views a given answer depends on; what matters is that nothing
        // outside the fixed views is read.)
        let touched = touched.into_inner();
        assert!(!touched.is_empty());
        assert!(touched.iter().all(|t| fixed.contains(t)), "touched {touched:?}, fixed {fixed:?}");
        // The 64-bit check word needs it, and nothing reads a list (`t252`
        // would be a binding the evaluation above cannot make).
        assert_ne!(s.flags & flags::INT64, 0);
        assert_ne!(s.flags & flags::RAW_BUFFERS, 0);
    }

    #[test]
    fn the_emitted_decode_takes_the_null_slot_for_no_record() {
        let mut r = view(1, 5, [0; 5]);
        r[0] ^= 1;
        assert_eq!(agrees(&dir(), r, Form::NoRecord), Ok(NULL));
        assert_eq!(agrees(&dir(), [0; 4], Form::NoRecord), Ok(NULL));
    }

    #[test]
    fn the_emitted_decode_takes_a_plain_entrys_key() {
        let mut d = dir();
        assert_eq!(agrees(&d, view(9, 5, [0; 5]), Form::Plain), Err(Why::KeyStale));
        d.table.insert(9, key(5, 1234));
        assert_eq!(agrees(&d, view(9, 5, [0; 5]), Form::Plain), Ok(1234));
        d.table.insert(9, key(5 | TEXTURE, 1234));
        assert_eq!(agrees(&d, view(9, 5, [0; 5]), Form::Plain), Ok(1234));
        // Another generation, a key cleared, an index past the directory.
        d.table.insert(9, key(6, 1234));
        assert_eq!(agrees(&d, view(9, 5, [0; 5]), Form::Plain), Err(Why::KeyStale));
        d.table.insert(9, 0);
        assert_eq!(agrees(&d, view(9, 5, [0; 5]), Form::Plain), Err(Why::KeyStale));
        d.table.insert(0, key(5, 4321));
        // (entry 0 is what an index held to the directory's bounds would read:
        // it is not taken for an index past them)
        assert_eq!(agrees(&d, view(DIRECT_DIRECTORY_ENTRIES, 5, [0; 5]), Form::Plain), Err(Why::KeyStale));
        assert_eq!(agrees(&d, view(0x2000_0000, 5, [0; 5]), Form::Plain), Err(Why::KeyStale));
    }

    #[test]
    fn the_emitted_decode_takes_a_placed_or_mip_entrys_key() {
        let mut d = dir();
        d.placed.insert(40, key(3 | TEXTURE, 900));
        assert_eq!(agrees(&d, entry_record(KIND_PLACED, 7, 11, 40, 3), Form::PlacedEntry), Ok(900));
        assert_eq!(agrees(&d, entry_record(KIND_MIP, 7, 11, 40, 3), Form::MipEntry), Ok(900));
        d.placed.insert(40, key(4, 901));
        assert_eq!(
            agrees(&d, entry_record(KIND_PLACED, 7, 11, 40, 3), Form::PlacedEntry),
            Err(Why::PlacedKeyStale)
        );
        d.placed.insert(40, 0);
        assert_eq!(agrees(&d, entry_record(KIND_MIP, 7, 11, 40, 3), Form::MipEntry), Err(Why::PlacedKeyStale));
        // An entry past the directory is not the entry its wrapped offset names.
        d.placed.insert(0, key(3, 902));
        let far = DIRECT_DIRECTORY_ENTRIES;
        assert_eq!(
            agrees(&d, entry_record(KIND_PLACED, 7, 11, far, 3), Form::PlacedEntry),
            Err(Why::PlacedKeyStale)
        );
    }

    #[test]
    fn the_emitted_decode_refuses_carried_words_that_fail_their_check() {
        let mut d = dir();
        d.placed.insert(40, key(3, 900));
        let mut r = entry_record(KIND_PLACED, 7, 11, 40, 3);
        r[3] ^= 1 << 32;
        assert_eq!(agrees(&d, r, Form::PlacedEntry), Err(Why::CheckFails));
        let mut r = entry_record(KIND_PLACED, 7, 11, 40, 3);
        r[1] ^= 1;
        assert_eq!(agrees(&d, r, Form::PlacedEntry), Err(Why::CheckFails));
        let g = KIND_PLACED << KIND_SHIFT | 11;
        let other = check_of(8, g, 40, 3, ENTRY);
        assert_eq!(agrees(&d, view(7, g, [40, 3, 0, ENTRY, other]), Form::PlacedEntry), Err(Why::CheckFails));
    }

    #[test]
    fn the_emitted_decode_takes_the_null_slot_where_a_placed_record_carries_nothing() {
        let d = dir();
        let p = view(7, KIND_PLACED << KIND_SHIFT | 11, [0; 5]);
        let m = view(7, KIND_MIP << KIND_SHIFT | 11, [0; 5]);
        assert_eq!(agrees(&d, p, Form::PlacedNothing), Err(Why::NothingCarried));
        assert_eq!(agrees(&d, m, Form::MipNothing), Err(Why::NothingCarried));
    }

    #[test]
    fn the_emitted_decode_names_the_bytes_of_a_bytes_record() {
        let d = dir();
        assert_eq!(agrees(&d, bytes_record(2, 4, 0x1000_0040, 256), Form::Bytes), Ok(BYTES_IN_HEAP | 4));
        assert_eq!(agrees(&d, bytes_record(2, 4, 0x1000_FF00, 256), Form::Bytes), Ok(BYTES_IN_HEAP | 0xFF0));
        for at in [0x1000_FF10u64, 0x0FFF_FFF0, 0x1000_0008] {
            assert_eq!(agrees(&d, bytes_record(2, 4, at, 256), Form::Bytes), Err(Why::OutsideFed));
        }
        // An address that wraps the 64 bits is outside, not a wrapped one inside.
        assert_eq!(agrees(&d, bytes_record(2, 4, u64::MAX - 15, 256), Form::Bytes), Err(Why::OutsideFed));
        let none = Dir { fed: None, ..dir() };
        assert_eq!(agrees(&none, bytes_record(2, 4, 0x1000_0040, 256), Form::Bytes), Err(Why::OutsideFed));
        let mut r = bytes_record(2, 4, 0x1000_0040, 256);
        r[3] ^= 1 << 32;
        assert_eq!(agrees(&d, r, Form::Bytes), Err(Why::CheckFails));
    }

    #[test]
    fn the_emitted_decode_takes_a_frame_records_slot_while_its_set_owns_it() {
        let mut d = dir();
        let serial = 0x1_0000_0003u64;
        d.owners.insert(5, serial);
        assert_eq!(agrees(&d, frame_record(2, 4, 5, serial, 9), Form::Frame), Ok(505));
        d.owners.insert(5, serial + 1);
        assert_eq!(agrees(&d, frame_record(2, 4, 5, serial, 9), Form::Frame), Err(Why::SetEnded));
        d.owners.insert(5, 0);
        assert_eq!(agrees(&d, frame_record(2, 4, 5, serial, 9), Form::Frame), Err(Why::SetEnded));
        d.owners.insert(64, serial);
        assert_eq!(agrees(&d, frame_record(2, 4, 64, serial, 9), Form::Frame), Err(Why::SetEnded));
        d.owners.insert(5, serial);
        let mut r = frame_record(2, 4, 5, serial, 9);
        r[3] ^= 1 << 32;
        assert_eq!(agrees(&d, r, Form::Frame), Err(Why::CheckFails));
        d.base = u32::MAX;
        assert_eq!(agrees(&d, frame_record(2, 4, 5, serial, 9), Form::Frame), Err(Why::SetEnded));
    }

    #[test]
    fn the_emitted_decode_names_the_bytes_of_a_constant_record() {
        let d = dir();
        assert_eq!(agrees(&d, constant_record(0x1000_0100, 64), Form::Constant), Ok(CONSTANTS_IN_HEAP | 16));
        assert_eq!(
            agrees(&d, constant_record(0x1000_0100, 1 << 14 | 2), Form::Constant),
            Ok(CONSTANTS_IN_HEAP | 16)
        );
        assert_eq!(agrees(&d, constant_record(0x1000_FFD0, 64), Form::Constant), Err(Why::ConstantsElsewhere));
        for (address, code) in [(0, 64), (0x1000_0100, 0), (0x2000_0000, 64)] {
            assert_eq!(
                agrees(&d, constant_record(address, code), Form::Constant),
                Err(Why::ConstantsElsewhere)
            );
        }
        // No fed heap view made yet.
        let none = Dir { fed: None, ..dir() };
        assert_eq!(agrees(&none, constant_record(0x1000_0100, 64), Form::Constant), Err(Why::ConstantsElsewhere));
    }

    #[test]
    fn the_emitted_decode_takes_the_null_slot_for_records_of_no_form_it_knows() {
        let d = dir();
        let g = KIND_PLACED << KIND_SHIFT | 11;
        let m = KIND_MIP << KIND_SHIFT | 11;
        assert_eq!(agrees(&d, view(7, m, [3, 4, 5, 6, 1]), Form::Other), Err(Why::Other));
        assert_eq!(agrees(&d, view(7, g, [3, 4, 5, ENTRY, 1]), Form::Other), Err(Why::Other));
        assert_eq!(agrees(&d, view(7, g, [3, 0, 0, 6, 1]), Form::Other), Err(Why::Other));
    }

    // (12-20, M5 step 8) The verify ring write: made only with its switch and a sample address, and the word
    // the decode returns is the same with it.

    /// The word the instructions give for `record` over `d`, with the ring write asked for as `ring` says,
    /// and the flag a store through the ring's writable view puts in the program's flags.
    fn emitted_with_ring(d: &Dir, record: [u64; 4], ring: bool) -> (u32, u64) {
        crate::emit::with_direct_verify_gpu(ring, || {
            let mut s = Shader::new(false);
            let entry = s.entry;
            let at = s.m.i32(RECORD_AT);
            let sample = s.m.i32(RECORD_AT | 1);
            let word = emit_direct_word_at(&mut s, entry, at, Some(sample));
            let got = s.m.evaluate(word, &|slot, byte| card(d, record, slot, byte)) as u32;
            (got, s.flags & flags::UAVS_AT_EVERY_STAGE)
        })
    }

    #[test]
    fn the_ring_write_is_made_only_with_its_switch_and_leaves_the_word_as_it_was() {
        let mut d = dir();
        d.table.insert(9, key(5, 1234));
        let r = view(9, 5, [0; 5]);
        let (off, flag_off) = emitted_with_ring(&d, r, false);
        let (on, flag_on) = emitted_with_ring(&d, r, true);
        assert_eq!((off, on), (1234, 1234));
        // A store through a writable view of the ring says so in the program's flags; off, nothing does.
        assert_eq!(flag_off, 0);
        assert_ne!(flag_on, 0);
        // No sample address given (the form the decode's own tests use): no store, with the switch on too.
        let none = crate::emit::with_direct_verify_gpu(true, || {
            let mut s = Shader::new(false);
            let entry = s.entry;
            let at = s.m.i32(RECORD_AT);
            let _ = emit_direct_word_at(&mut s, entry, at, None);
            s.flags & flags::UAVS_AT_EVERY_STAGE
        });
        assert_eq!(none, 0);
    }

    #[test]
    fn a_ring_entry_reads_back_as_written_and_an_empty_one_reads_as_none() {
        use crate::emit::shader::direct_verify_read;
        assert_eq!(direct_verify_read([0; 4]), None);
        // The record's byte (on 32 bytes) with bit 0 set, the word, the record's dword 1, its generation.
        assert_eq!(direct_verify_read([0x1241, 77, 9, 5]), Some((0x1240, 77, 9, 5)));
        assert_eq!(crate::emit::direct_verify_slot(), crate::emit::heap_view_slot() + 7);
        assert!(crate::emit::DIRECT_VERIFY_FIXED_SLOTS > crate::emit::DIRECT_FIXED_SLOTS);
    }
}
