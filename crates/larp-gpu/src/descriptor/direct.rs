//! `LARP_DIRECT_VERIFY=1` (12-19, M5 direct table read, measurement only): a
//! CPU model of the decoder a shader would run to turn a record of the
//! game's own descriptor table into a host view slot, held against the word
//! the layer's per-draw list stored for the same entry. Nothing here changes
//! what is drawn: the switch off costs one cached flag at each entry.
//!
//! The model reads only what a shader could: the 32 bytes of the record
//! (`vVIE`, `i`, `generation`, carried words 0..4) and a [`Directory`] of
//! numbers published by number: the kept-view key of each table entry and of
//! each placed-table entry (generation above, host slot below), the serial
//! of the frame set that owns each staging slot, the title addresses the
//! fed heap view shows, and the null slot. The layer already keeps each of
//! these as one atomic word where it makes or ends a view
//! (`stage::put_kept`, `forgot`, `left`, the frame sets' owner words), so
//! [`Published`] reads those words and a card-side copy would be written
//! where they are, versioned by the generation in the key.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use super::{CONSTANT, CONSTANT_ADDRESS_BITS, KIND_SHIFT, MIP, PLACED, VIEW_TAG, directory, host::HostHeap, payload, stage};
use crate::pipeline::host::{DirectRefusal, Plan, record_base};

/// Whether the model runs.
#[inline]
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_DIRECT_VERIFY").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("direct table decode: a CPU model of the shader's decoder held against the lists (LARP_DIRECT_VERIFY=1)");
        }
        on
    })
}

/// What a shader could read besides the record.
pub(crate) trait Directory {
    /// Table entry `i`'s key: the generation it answers (with the texture
    /// flag, bit 31) above, its host slot below; 0 none.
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

/// (12-19, M5 step 7) `LARP_DIRECT_TABLES=1` (off by default): a pipeline gets a twin whose programs
/// decode their tables from the game's own records, and a draw whose tables all decode binds it and builds
/// no lists. Read once from the environment (a translation made under `with_direct_tables` in a test does
/// not move it); it also asks for the card's directory ([`directory::enabled`]), which the decode reads.
#[inline]
pub(crate) fn tables_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_DIRECT_TABLES").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("direct table decode: draws whose tables decode bind programs that read no lists (LARP_DIRECT_TABLES=1)");
        }
        on
    })
}

/// The layer's own published words, as of now.
pub(crate) struct Published {
    fed: Option<(u64, u64)>,
    null: u32,
}

impl Published {
    /// The words of view heap `host`: its fed range and null slot, with the layer's keys.
    pub(crate) fn of(host: &HostHeap) -> Self {
        Self { fed: host.heap_range(), null: host.title_null() }
    }
}

impl Directory for Published {
    fn table_key(&self, i: u32) -> u64 {
        stage::published_table_key(i)
    }

    fn placed_key(&self, entry: u32) -> u64 {
        stage::published_placed_key(entry)
    }

    fn frame_owner(&self, slot: u32) -> Option<(u32, u64)> {
        stage::published_owner(slot)
    }

    fn fed_range(&self) -> Option<(u64, u64)> {
        self.fed
    }

    fn null_slot(&self) -> u32 {
        self.null
    }
}

/// The forms of record the decoder tells apart ([`FORMS`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Form {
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

pub(crate) const FORMS: [&str; 10] = [
    "plain (table entry)",
    "placed, carries an entry",
    "mip, carries an entry",
    "placed, carries fed-heap bytes",
    "placed, carries a per-frame slot",
    "inline constants",
    "no record",
    "placed, nothing carried",
    "mip, nothing carried",
    "other",
];

/// Why a record cannot be decoded from what a shader reads ([`WHYS`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Why {
    KeyStale,
    PlacedKeyStale,
    CheckFails,
    SetEnded,
    OutsideFed,
    ConstantsElsewhere,
    NothingCarried,
    Other,
}

pub(crate) const WHYS: [&str; 8] = [
    "no kept view for the entry's generation",
    "no kept view for the placed entry's generation",
    "carried words fail their check",
    "frame set ended",
    "bytes outside the fed heap view",
    "constants null or outside the fed heap view",
    "nothing carried (needs a lookup by the record's words)",
    "other",
];

/// Where `len` bytes at title address `address` lie in the fed heap view, in
/// 16-byte units, as `HostHeap::heap_view` says it.
fn in_fed(dir: &impl Directory, address: u64, len: u64) -> Option<u32> {
    let (start, end) = dir.fed_range()?;
    (address >= start && address.saturating_add(len) <= end && (address - start).is_multiple_of(16))
        .then(|| ((address - start) / 16) as u32)
}

/// Whether table key `key` answers for records of `generation`.
fn answers(key: u64, generation: u32) -> bool {
    key != 0 && (key >> 32) as u32 & !stage::TEXTURE == generation
}

/// The word a shader would take for the 32-byte record `words`: a host view
/// slot, or the fed-heap form (`BYTES_IN_HEAP` or `CONSTANTS_IN_HEAP` with
/// the offset in 16-byte units), the same word the lists hold; and the form
/// of record it was. `.ok()` of the second is the plain Option answer.
pub(crate) fn direct_decode(words: [u64; 4], dir: &impl Directory) -> (Form, Result<u32, Why>) {
    // Dword `k` of the record.
    let w = |k: usize| (words[k / 2] >> (32 * (k % 2))) as u32;
    let (tag, i, generation) = (w(0), w(1), w(2));
    let [c0, c1, c2, position, check] = [w(3), w(4), w(5), w(6), w(7)];
    if tag != VIEW_TAG {
        return (Form::NoRecord, Ok(dir.null_slot()));
    }
    let kind = generation >> KIND_SHIFT;
    if kind == CONSTANT {
        let bits = payload(i, generation);
        let address = bits & ((1u64 << CONSTANT_ADDRESS_BITS) - 1);
        let code = (bits >> CONSTANT_ADDRESS_BITS) as u32;
        let size = if code >> 14 == 0 { code } else { (code & 0x3fff) << 8 };
        let word = (address != 0 && size != 0)
            .then(|| in_fed(dir, address, u64::from(size)))
            .flatten()
            .map(|units| larp_shader::emit::CONSTANTS_IN_HEAP | units)
            .ok_or(Why::ConstantsElsewhere);
        return (Form::Constant, word);
    }
    if kind == 0 {
        let key = dir.table_key(i);
        return (Form::Plain, if answers(key, generation) { Ok(key as u32) } else { Err(Why::KeyStale) });
    }
    if kind != PLACED && kind != MIP {
        return (Form::Other, Err(Why::Other));
    }
    let mip = kind == MIP;
    if check == 0 {
        return (if mip { Form::MipNothing } else { Form::PlacedNothing }, Err(Why::NothingCarried));
    }
    if position == stage::ENTRY && c2 == 0 {
        let form = if mip { Form::MipEntry } else { Form::PlacedEntry };
        if stage::check_of(i, generation, c0, u64::from(c1), stage::ENTRY) != check {
            return (form, Err(Why::CheckFails));
        }
        let key = dir.placed_key(c0);
        return (form, if answers(key, c1) { Ok(key as u32) } else { Err(Why::PlacedKeyStale) });
    }
    if mip {
        return (Form::Other, Err(Why::Other));
    }
    let serial = u64::from(c1) | u64::from(c2) << 32;
    if position == stage::BYTES {
        // The words before the place are the length and the address.
        if stage::check_of(i, generation, c0, serial, stage::BYTES) != check {
            return (Form::Bytes, Err(Why::CheckFails));
        }
        let word = in_fed(dir, serial, u64::from(c0))
            .map(|units| larp_shader::emit::BYTES_IN_HEAP | units)
            .ok_or(Why::OutsideFed);
        return (Form::Bytes, word);
    }
    if position == stage::ENTRY || serial == 0 {
        return (Form::Other, Err(Why::Other));
    }
    if stage::check_of(i, generation, c0, serial, position) != check {
        return (Form::Frame, Err(Why::CheckFails));
    }
    let word = match dir.frame_owner(c0) {
        Some((base, owner)) if owner == serial => base.checked_add(c0).ok_or(Why::SetEnded),
        _ => Err(Why::SetEnded),
    };
    (Form::Frame, word)
}

/// Columns of a form's row: decoded equal, decoded different, today's entry
/// was no lookup (a single slot of the list's own: work at every use), then
/// one per [`WHYS`].
const EQUAL: usize = 0;
const DIFFERENT: usize = 1;
const TODAY_WORK: usize = 2;
const WHY0: usize = 3;
static CELLS: [[AtomicU64; WHY0 + WHYS.len()]; FORMS.len()] =
    [const { [const { AtomicU64::new(0) }; WHY0 + WHYS.len()] }; FORMS.len()];

/// The first mismatches said.
const SAMPLES: u32 = 16;
static SAID: AtomicU32 = AtomicU32::new(0);

/// How the card's copy of the directory answers for a record, against what
/// the layer's own published words answer ([`compare_card`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Agreement {
    /// The same form and the same word or reason.
    Same,
    /// Another answer: a store that did not reach the card, or one in flight.
    Different,
    /// The record names an entry past the card's buffers: nothing to compare.
    Outside,
}

/// (12-19, `LARP_DIRECT_DIRECTORY`) The decode of `record` over the card's
/// copy of the directory, held against `expected`, the decode over the
/// layer's own words ([`direct_decode`] with [`Published`], or any other
/// [`Directory`]). The two read different memory, so the compare also
/// covers what the card was told: the keys, the owners, the null slot, the
/// first staging slot and the fed heap view's range.
pub(crate) fn compare_card(
    record: [u64; 4],
    expected: &(Form, Result<u32, Why>),
    card: &directory::Card,
) -> Agreement {
    let dir = directory::CardDirectory::new(card);
    let on_card = direct_decode(record, &dir);
    if dir.outside.get() {
        Agreement::Outside
    } else if on_card == *expected {
        Agreement::Same
    } else {
        Agreement::Different
    }
}

/// Entries decoded over the card's copy a frame: the same, another answer, past
/// the card's buffers.
static CARD_CELLS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The first card mismatches said.
static CARD_SAID: AtomicU32 = AtomicU32::new(0);

/// The list stored `word` for the entry whose record is `record`: decode the
/// record as a shader would and count how it compares. `lookup`: the list's
/// word is a staged slot, the null slot or a place in the fed heap (an
/// entry no work is owed for at each use), the ones a direct read could take.
pub(crate) fn compare(host: &HostHeap, record: [u64; 4], word: u32, lookup: bool) {
    let dir = Published::of(host);
    let (form, got) = direct_decode(record, &dir);
    // With the directory on card-side too (`LARP_DIRECT_DIRECTORY`): the
    // same decode over its copy of the words, whatever the list holds.
    if let Some(card) = directory::card() {
        let expected = (form, got);
        let agreement = compare_card(record, &expected, card);
        CARD_CELLS[agreement as usize].fetch_add(1, Relaxed);
        if agreement == Agreement::Different && CARD_SAID.fetch_add(1, Relaxed) < SAMPLES {
            tracing::warn!(
                form = FORMS[form as usize],
                words = format_args!("{:#018x} {:#018x} {:#018x} {:#018x}", record[0], record[1], record[2], record[3]),
                layer = ?expected.1,
                "direct table decode: the card's copy of the directory answers differently from the layer's words (the first 16 are said)"
            );
        }
    }
    let row = &CELLS[form as usize];
    if !lookup {
        row[TODAY_WORK].fetch_add(1, Relaxed);
        return;
    }
    match got {
        Ok(slot) if slot == word => {
            row[EQUAL].fetch_add(1, Relaxed);
        }
        Ok(slot) => {
            row[DIFFERENT].fetch_add(1, Relaxed);
            if SAID.fetch_add(1, Relaxed) < SAMPLES {
                tracing::warn!(
                    form = FORMS[form as usize],
                    words = format_args!("{:#018x} {:#018x} {:#018x} {:#018x}", record[0], record[1], record[2], record[3]),
                    expected = format_args!("{word:#x}"),
                    got = format_args!("{slot:#x}"),
                    "direct table decode: the shader's decode differs from the list's word (the first 16 are said)"
                );
            }
        }
        Err(why) => {
            row[WHY0 + why as usize].fetch_add(1, Relaxed);
        }
    }
}

/// (12-19, M5 step 7) Why a draw whose pipeline has a direct twin is bound as the listed pipeline is
/// ([`FALLBACKS`]): the first reason found, as `phase` counts them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Fallback {
    /// The pipeline has no twin that decodes its tables (no program of it has the form).
    NoTwin,
    /// The card's directory is not made (the decode would read nothing).
    NoDirectory,
    /// No view heap is bound, or it has no host copy.
    NoViewHeap,
    /// The fed heap view is not made: no record to read.
    NoFedRange,
    /// A stage of the twin is one the listed form serves ([`DirectRefusal`]).
    Refused(DirectRefusal),
    /// A table nothing described (the list would be refused too: the draw is dropped there).
    Undescribed,
    /// A table, or entries the stage reads of it, outside the fed heap view, or off its 32-byte step.
    OutsideFed,
    /// A buffer view named by its bytes' place where the program takes the dword as a slot alone.
    BytesAsSlot,
    /// An entry the decode cannot answer from what the card holds.
    Entry(Why),
    /// (12-19, M5 ensure pass) A kept view the stage names that the ensure pass could not make or find as a
    /// staged view (a view of a record the list makes at a single slot of its own, a refused view, no
    /// upload, no view at all): the lists give it a word of its own the card's directory does not hold.
    NotMade,
}

/// The reasons of [`Fallback`], by [`Fallback::index`].
pub(crate) const FALLBACKS: [&str; 11 + WHYS.len()] = [
    "the pipeline has no direct twin",
    "no directory on the card",
    "no view heap",
    "no fed heap view",
    "a stage reads lists still",
    "a stage picks entries by a root constant",
    "a stage moves halves of views",
    "a table nothing described",
    "table or entries outside the fed heap view",
    "bytes named by place read as a slot",
    WHYS[0],
    WHYS[1],
    WHYS[2],
    WHYS[3],
    WHYS[4],
    WHYS[5],
    WHYS[6],
    WHYS[7],
    "a kept view the stage names could not be made as a staged one",
];

impl Fallback {
    /// The place of the reason in [`FALLBACKS`].
    pub(crate) fn index(self) -> usize {
        match self {
            Self::NoTwin => 0,
            Self::NoDirectory => 1,
            Self::NoViewHeap => 2,
            Self::NoFedRange => 3,
            Self::Refused(DirectRefusal::ReadsLists | DirectRefusal::NotDirect) => 4,
            Self::Refused(DirectRefusal::Indexed) => 5,
            Self::Refused(DirectRefusal::Halves) => 6,
            Self::Undescribed => 7,
            Self::OutsideFed => 8,
            Self::BytesAsSlot => 9,
            Self::Entry(why) => 10 + why as usize,
            Self::NotMade => 10 + WHYS.len(),
        }
    }
}

/// What a draw's bind knows of the table at one root parameter of a stage.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Seen {
    /// The title set no table there: the program reads 0, as it does in the listed form.
    NotATable,
    /// A table of another heap (the samplers'): bound by the sampler path, with no list or record.
    OtherHeap,
    /// A view table nothing described.
    Undescribed,
    /// A described view table at this title address.
    Table(u64),
}

/// (12-19, M5 step 7) Whether the tables of one direct stage all decode: the first reason they do not,
/// or, in `bases`, each view table's user-data dword by root parameter ([`record_base`], the table's
/// records' byte in the fed heap view), the way a listed stage's `made` holds its lists'.
///
/// What is checked is what the lists would have been made of, from what a program reads:
/// - the card's directory is made (`published`) and the fed heap view shows records;
/// - the plan has nothing a decode cannot do ([`Plan::direct_binds`]);
/// - each table of the view heap is described and its records, up to the last entry the stage
///   names, lie in the fed heap view on its 32-byte step;
/// - each entry the stage names decodes ([`direct_decode`]) to a word, not a reason, over the
///   published keys. An entry that has no record at all decodes to the null slot, as the list holds it.
///
/// Promoted views are not looked at: the draw resolves them as it does today, the translation that
/// still binds them being the plain one. `bases` is as it was left where this says no.
pub(crate) fn stage_decodable(
    dir: &impl Directory,
    published: bool,
    plan: &Plan,
    seen: impl Fn(u8) -> Seen,
    record: impl Fn(u8, u64, u32) -> [u64; 4],
    bases: &mut Vec<(u8, u32)>,
) -> Result<(), Fallback> {
    if let Err(refusal) = plan.direct_binds() {
        return Err(Fallback::Refused(refusal));
    }
    if !published {
        return Err(Fallback::NoDirectory);
    }
    let Some((start, end)) = dir.fed_range() else {
        return Err(Fallback::NoFedRange);
    };
    let first = bases.len();
    for table in &plan.tables {
        let address = match seen(table.slot) {
            Seen::NotATable | Seen::OtherHeap => continue,
            Seen::Undescribed => {
                bases.truncate(first);
                return Err(Fallback::Undescribed);
            }
            Seen::Table(address) => address,
        };
        let reach = table.named.len() as u32;
        let Some(base) = record_base(address, start, end, reach) else {
            bases.truncate(first);
            return Err(Fallback::OutsideFed);
        };
        for (k, kind) in table.named.iter().enumerate() {
            if kind.is_none() {
                continue;
            }
            let k = k as u32;
            let (form, word) = direct_decode(record(table.slot, address, k), dir);
            if let Err(why) = word {
                bases.truncate(first);
                return Err(Fallback::Entry(why));
            }
            // The list holds a place in the fed heap for bytes named by it only where the program takes
            // them so (`slot_views`): a program that takes the dword as a slot alone was given a single
            // slot of the list's own there, which the card's directory does not hold.
            let by_slot = table.every_slot || table.slot_bits.get(k as usize / 64).is_some_and(|w| w & 1 << (k % 64) != 0);
            if form == Form::Bytes && by_slot {
                bases.truncate(first);
                return Err(Fallback::BytesAsSlot);
            }
        }
        bases.push((table.slot, base));
    }
    Ok(())
}

/// For the frame-rate line, with the phase report: per record form, entries
/// a frame decoded equal, different, not decodable (by reason), and those
/// whose list word was work at every use; zeroed.
pub(crate) fn line(frames: f64) {
    if !enabled() || frames <= 0.0 {
        return;
    }
    let mut text = Vec::new();
    let mut all = [0u64; 3];
    for (form, row) in CELLS.iter().enumerate() {
        let n: [u64; WHY0 + WHYS.len()] = std::array::from_fn(|k| row[k].swap(0, Relaxed));
        let not_decodable: u64 = n[WHY0..].iter().sum();
        let total = n[EQUAL] + n[DIFFERENT] + n[TODAY_WORK] + not_decodable;
        if total == 0 {
            continue;
        }
        all[0] += n[EQUAL];
        all[1] += n[DIFFERENT];
        all[2] += not_decodable;
        let why: Vec<String> = (0..WHYS.len())
            .filter(|&k| n[WHY0 + k] > 0)
            .map(|k| format!("{} {:.0}", WHYS[k], n[WHY0 + k] as f64 / frames))
            .collect();
        text.push(format!(
            "{}: {:.0} equal, {:.0} different, {:.0} work at every use, {:.0} not decodable [{}]",
            FORMS[form],
            n[EQUAL] as f64 / frames,
            n[DIFFERENT] as f64 / frames,
            n[TODAY_WORK] as f64 / frames,
            not_decodable as f64 / frames,
            why.join(", ")
        ));
    }
    let [same, different, outside] = CARD_CELLS.each_ref().map(|c| c.swap(0, Relaxed));
    if same + different + outside > 0 {
        tracing::info!(
            "direct table decode (LARP_DIRECT_DIRECTORY), entries a frame decoded over the card's copy of the keys: \
             {:.0} as over the layer's words, {:.0} otherwise, {:.0} past the card's buffers",
            same as f64 / frames,
            different as f64 / frames,
            outside as f64 / frames
        );
    }
    if let Some([table, placed, owners]) = directory::scan() {
        tracing::info!(
            "direct table decode (LARP_DIRECT_DIRECTORY), words the card's copy holds against the layer's (held, differing): \
             table keys {}/{}, placed keys {}/{}, frame set owners {}/{}",
            table.0,
            table.1,
            placed.0,
            placed.1,
            owners.0,
            owners.1
        );
    }
    if !text.is_empty() {
        tracing::info!(
            "direct table decode (LARP_DIRECT_VERIFY), entries a frame: {:.0} equal, {:.0} different, {:.0} not decodable; by record form: {}",
            all[0] as f64 / frames,
            all[1] as f64 / frames,
            all[2] as f64 / frames,
            text.join("; ")
        );
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use larp_shader::emit::direct as shader;

    use super::*;
    use crate::descriptor::GENERATIONS;
    use crate::descriptor::directory::Which;

    /// Numbers a decoder reads, as a map (both decoders' [`Directory`]).
    #[derive(Default)]
    struct Model {
        table: HashMap<u32, u64>,
        placed: HashMap<u32, u64>,
        owners: HashMap<u32, u64>,
        fed: Option<(u64, u64)>,
        base: u32,
        region: u32,
        null: u32,
    }

    impl Directory for Model {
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
            self.null
        }
    }

    impl shader::Directory for Model {
        fn table_key(&self, i: u32) -> u64 {
            Directory::table_key(self, i)
        }
        fn placed_key(&self, entry: u32) -> u64 {
            Directory::placed_key(self, entry)
        }
        fn frame_owner(&self, slot: u32) -> Option<(u32, u64)> {
            Directory::frame_owner(self, slot)
        }
        fn fed_range(&self) -> Option<(u64, u64)> {
            self.fed
        }
        fn null_slot(&self) -> u32 {
            self.null
        }
    }

    const SERIAL: u64 = 0x1_0000_0003;
    const FED: (u64, u64) = (0x1000_0000, 0x1001_0000);

    fn key(generation: u32, slot: u32) -> u64 {
        u64::from(generation) << 32 | u64::from(slot)
    }

    fn model() -> Model {
        let mut m = Model { fed: Some(FED), base: 500, region: 64, null: 77, ..Model::default() };
        m.table.insert(9, key(5, 1234));
        m.table.insert(10, key(5 | stage::TEXTURE, 1300));
        m.placed.insert(40, key(3 | stage::TEXTURE, 900));
        m.owners.insert(5, SERIAL);
        m
    }

    fn record(d: [u32; 8]) -> [u64; 4] {
        std::array::from_fn(|k| u64::from(d[2 * k]) | u64::from(d[2 * k + 1]) << 32)
    }

    fn view(i: u32, generation: u32, c: [u32; 5]) -> [u64; 4] {
        record([VIEW_TAG, i, generation, c[0], c[1], c[2], c[3], c[4]])
    }

    /// One record of each shape the decoder tells apart, good and bad.
    fn records() -> Vec<[u64; 4]> {
        let (placed, mip) = (PLACED << KIND_SHIFT | 11, MIP << KIND_SHIFT | 11);
        let check = stage::check_of;
        let entry = |g: u32, i: u32, e: u32, eg: u32| {
            view(i, g, [e, eg, 0, stage::ENTRY, check(i, g, e, u64::from(eg), stage::ENTRY)])
        };
        let bytes = |at: u64, len: u32| {
            view(2, placed, [len, at as u32, (at >> 32) as u32, stage::BYTES, check(2, placed, len, at, stage::BYTES)])
        };
        let frame = |slot: u32, serial: u64| {
            view(2, placed, [slot, serial as u32, (serial >> 32) as u32, 9, check(2, placed, slot, serial, 9)])
        };
        let constant = |address: u64, code: u32| {
            let bits = address | u64::from(code) << CONSTANT_ADDRESS_BITS;
            view(bits as u32, CONSTANT << KIND_SHIFT | (bits >> 32) as u32, [0; 5])
        };
        let mut bad = entry(placed, 7, 40, 3);
        bad[3] ^= 1 << 32;
        vec![
            [0; 4],
            view(9, 5, [0; 5]),
            view(9, 6, [0; 5]),
            view(10, 5, [0; 5]),
            view(11, 5, [0; 5]),
            entry(placed, 7, 40, 3),
            entry(mip, 7, 40, 3),
            entry(placed, 7, 40, 4),
            entry(placed, 7, 41, 3),
            bad,
            view(7, placed, [0; 5]),
            view(7, mip, [0; 5]),
            view(7, mip, [3, 4, 5, 6, 1]),
            view(7, placed, [3, 4, 5, stage::ENTRY, 1]),
            view(7, placed, [3, 0, 0, 6, 1]),
            bytes(0x1000_0040, 256),
            bytes(0x1000_FF00, 256),
            bytes(0x1000_FF10, 256),
            bytes(0x1000_0008, 256),
            frame(5, SERIAL),
            frame(5, SERIAL + 1),
            frame(6, SERIAL),
            frame(64, SERIAL),
            constant(0x1000_0100, 64),
            constant(0x1000_0100, 1 << 14 | 2),
            constant(0x1000_FFD0, 64),
            constant(0, 64),
            constant(0x2000_0000, 64),
        ]
    }

    #[test]
    fn the_shaders_constants_and_check_word_are_the_layers() {
        assert_eq!(shader::VIEW_TAG, VIEW_TAG);
        assert_eq!(shader::KIND_SHIFT, KIND_SHIFT);
        assert_eq!(shader::KIND_CONSTANT, CONSTANT);
        assert_eq!(shader::KIND_PLACED, PLACED);
        assert_eq!(shader::KIND_MIP, MIP);
        assert_eq!(shader::GENERATIONS, GENERATIONS);
        assert_eq!(shader::CONSTANT_ADDRESS_BITS, CONSTANT_ADDRESS_BITS);
        assert_eq!(shader::TEXTURE, stage::TEXTURE);
        assert_eq!(shader::ENTRY, stage::ENTRY);
        assert_eq!(shader::BYTES, stage::BYTES);
        for i in [0, 1, 0xdead_beef] {
            for generation in [1, 0x2000_0005, 0xBFFF_FFFF] {
                for slot in [0, 7, u32::MAX] {
                    for serial in [0, 1, 0x1_0000_0003, u64::MAX] {
                        for position in [0, 9, stage::ENTRY, stage::BYTES] {
                            assert_eq!(
                                shader::check_of(i, generation, slot, serial, position),
                                stage::check_of(i, generation, slot, serial, position)
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_translators_decode_answers_as_the_model() {
        let m = model();
        let mut forms = std::collections::BTreeSet::new();
        for r in records() {
            let ours = direct_decode(r, &m);
            let theirs = shader::direct_word(r, &m);
            assert_eq!(format!("{ours:?}"), format!("{theirs:?}"), "record {r:x?}");
            forms.insert(format!("{:?}", ours.0));
        }
        // Every form the model tells apart is among the records.
        assert_eq!(forms.len(), FORMS.len(), "{forms:?}");
        // A few answers said outright.
        let all = records();
        assert_eq!(direct_decode(all[1], &m).1, Ok(1234));
        assert_eq!(direct_decode(all[2], &m).1, Err(Why::KeyStale));
        assert_eq!(direct_decode(all[3], &m).1, Ok(1300));
        assert_eq!(direct_decode(all[5], &m).1, Ok(900));
        assert_eq!(direct_decode(all[9], &m).1, Err(Why::CheckFails));
        assert_eq!(direct_decode(all[19], &m).1, Ok(505));
    }

    /// A card holding what `m` holds.
    fn card_of(m: &Model) -> directory::Card {
        let card = directory::Card::in_memory(64, 64);
        for (&i, &k) in &m.table {
            card.set_key(Which::Table, i, k);
        }
        for (&i, &k) in &m.placed {
            card.set_key(Which::Placed, i, k);
        }
        for (&slot, &owner) in &m.owners {
            card.set_owner(slot, owner);
        }
        card.set_constants(m.base, m.null, m.fed.unwrap_or((0, 0)));
        card
    }

    #[test]
    fn the_card_answers_as_the_layers_words_for_every_form() {
        let m = model();
        let card = card_of(&m);
        for r in records() {
            let expected = direct_decode(r, &m);
            assert_eq!(compare_card(r, &expected, &card), Agreement::Same, "record {r:x?}");
        }
    }

    #[test]
    fn a_card_that_missed_a_store_is_told_from_one_that_did_not() {
        let m = model();
        let card = card_of(&m);
        let plain = view(9, 5, [0; 5]);
        // A key the layer cleared that the card still holds.
        let mut cleared = model();
        cleared.table.insert(9, 0);
        assert_eq!(compare_card(plain, &direct_decode(plain, &cleared), &card), Agreement::Different);
        // An owner moved.
        card.set_owner(5, SERIAL + 1);
        let frame = records()[19];
        assert_eq!(compare_card(frame, &direct_decode(frame, &m), &card), Agreement::Different);
        card.set_owner(5, SERIAL);
        // A placed key: the texture flag is not part of the generation; another generation is.
        card.set_key(Which::Placed, 40, key(3, 900));
        let entry = records()[5];
        assert_eq!(compare_card(entry, &direct_decode(entry, &m), &card), Agreement::Same);
        card.set_key(Which::Placed, 40, key(4, 900));
        assert_eq!(compare_card(entry, &direct_decode(entry, &m), &card), Agreement::Different);
        // A fed heap range the card was not told.
        card.set_constants(m.base, m.null, (0, 0));
        let constant = records()[23];
        assert_eq!(compare_card(constant, &direct_decode(constant, &m), &card), Agreement::Different);
        // An entry past the card's buffers is no mismatch.
        let far = view(1 << 20, 5, [0; 5]);
        assert_eq!(compare_card(far, &direct_decode(far, &m), &card), Agreement::Outside);
    }

    // (12-19, M5 step 7) Whether a draw's tables decode: each way a draw falls back to the lists.

    use crate::pipeline::host::fixtures::plan_reading;

    /// A table the draw reads, at this title address, 0x100 into the fed heap view.
    const TABLE: u64 = FED.0 + 0x100;

    fn placed_kind() -> u32 {
        PLACED << KIND_SHIFT | 11
    }

    /// The records of that table: entries 0 and 1 views the model holds keys for, 2 one it holds none
    /// for, 3 fed-heap bytes, 4 a placed entry whose check fails, the rest no record at all.
    fn table_records(_root: u8, table: u64, k: u32) -> [u64; 4] {
        if table != TABLE {
            return [0; 4];
        }
        match k {
            0 => view(9, 5, [0; 5]),
            1 => view(10, 5, [0; 5]),
            2 => view(11, 5, [0; 5]),
            3 => {
                let (at, len) = (FED.0 + 0x40, 256);
                let placed = placed_kind();
                view(2, placed, [len, at as u32, (at >> 32) as u32, stage::BYTES, stage::check_of(2, placed, len, at, stage::BYTES)])
            }
            4 => {
                let placed = placed_kind();
                let mut bad = view(7, placed, [40, 3, 0, stage::ENTRY, stage::check_of(7, placed, 40, 3, stage::ENTRY)]);
                bad[3] ^= 1 << 32;
                bad
            }
            _ => [0; 4],
        }
    }

    /// Asks whether a draw reading `plan` with its table `seen` decodes, over the model's words; the
    /// bases it leaves, from a vector that began with one entry of another stage's.
    fn asked(plan: &Plan, seen: Seen, m: &Model, published: bool) -> (Result<(), Fallback>, Vec<(u8, u32)>) {
        let mut bases = vec![(9u8, 99u32)];
        let answer = stage_decodable(m, published, plan, |_| seen, table_records, &mut bases);
        (answer, bases)
    }

    #[test]
    fn a_stage_whose_entries_all_decode_takes_its_tables_record_base() {
        let m = model();
        let plan = plan_reading(&[0, 1], true, |_| {});
        let (answer, bases) = asked(&plan, Seen::Table(TABLE), &m, true);
        assert_eq!(answer, Ok(()));
        // Its own table after the other stage's: the byte its records begin at in the fed heap view.
        assert_eq!(bases, [(9, 99), (0, 0x100)]);
        // An entry with no record at all is the null slot, as the list holds it.
        let (answer, _) = asked(&plan_reading(&[0, 5], true, |_| {}), Seen::Table(TABLE), &m, true);
        assert_eq!(answer, Ok(()));
        // A root that is no table, or a table of the sampler heap, is no concern of the decode: no base.
        for seen in [Seen::NotATable, Seen::OtherHeap] {
            assert_eq!(asked(&plan, seen, &m, true), (Ok(()), vec![(9, 99)]), "{seen:?}");
        }
        // A bytes record a program takes by its place decodes (it is a slot alone that it cannot be).
        assert_eq!(asked(&plan_reading(&[3], true, |_| {}), Seen::Table(TABLE), &m, true).0, Ok(()));
    }

    #[test]
    fn each_thing_that_cannot_decode_is_a_reason_to_bind_the_lists_and_leaves_the_bases() {
        use larp_shader::emit::{EVERY_ENTRY, SLOT_TABLES};
        let m = model();
        let table = Seen::Table(TABLE);
        let kept = vec![(9u8, 99u32)];
        let fails = |plan: &Plan, seen: Seen, m: &Model, published: bool, why: Fallback| {
            assert_eq!(asked(plan, seen, m, published), (Err(why), kept.clone()), "{why:?}");
        };
        // The stage itself: a listed one, one that reads a list still, entries picked by a root constant,
        // halves of views.
        fails(&plan_reading(&[0], false, |_| {}), table, &m, true, Fallback::Refused(DirectRefusal::NotDirect));
        let lists = plan_reading(&[0], true, |h| h.root_srvs.push(SLOT_TABLES));
        fails(&lists, table, &m, true, Fallback::Refused(DirectRefusal::ReadsLists));
        let indexed = plan_reading(&[0], true, |h| {
            h.root_indexed_views.push(larp_shader::resource::RootIndexedView {
                table_slot: 0,
                constant_slot: 1,
                constant_dword: 0,
                byte_offset: 0,
                shift: 5,
            });
        });
        fails(&indexed, table, &m, true, Fallback::Refused(DirectRefusal::Indexed));
        let halves = plan_reading(&[0], true, |h| h.half_views.push((0, 8)));
        fails(&halves, table, &m, true, Fallback::Refused(DirectRefusal::Halves));
        // What the card holds: no directory made, no fed heap view.
        let plan = plan_reading(&[0, 1], true, |_| {});
        fails(&plan, table, &m, false, Fallback::NoDirectory);
        let unfed = Model { fed: None, ..model() };
        fails(&plan, table, &unfed, true, Fallback::NoFedRange);
        // The table: nothing described it; before the view, past it, off its 32-byte step, or whose
        // entries the stage reads reach past its end (entry 1 of two, in the last 32 bytes).
        fails(&plan, Seen::Undescribed, &m, true, Fallback::Undescribed);
        for address in [FED.0 - 32, FED.1, TABLE + 16, FED.1 - 32] {
            fails(&plan, Seen::Table(address), &m, true, Fallback::OutsideFed);
        }
        // An entry that has no answer: no kept view of its generation, and a check that fails.
        fails(&plan_reading(&[0, 2], true, |_| {}), table, &m, true, Fallback::Entry(Why::KeyStale));
        fails(&plan_reading(&[4], true, |_| {}), table, &m, true, Fallback::Entry(Why::CheckFails));
        // A key the layer cleared that the draw's table still names.
        let mut cleared = model();
        cleared.table.insert(9, 0);
        fails(&plan, table, &cleared, true, Fallback::Entry(Why::KeyStale));
        // Bytes named by their place, where the program takes the dword as a slot alone: every entry of
        // the table, or that one.
        let every = plan_reading(&[3], true, |h| h.slot_views.push((0, EVERY_ENTRY)));
        fails(&every, table, &m, true, Fallback::BytesAsSlot);
        let one = plan_reading(&[3], true, |h| h.slot_views.push((0, 3)));
        fails(&one, table, &m, true, Fallback::BytesAsSlot);
        let other = plan_reading(&[3], true, |h| h.slot_views.push((0, 2)));
        assert_eq!(asked(&other, table, &m, true).0, Ok(()));
    }

    #[test]
    fn every_reason_has_a_place_in_the_phase_table_of_its_own() {
        let whys = [
            Why::KeyStale,
            Why::PlacedKeyStale,
            Why::CheckFails,
            Why::SetEnded,
            Why::OutsideFed,
            Why::ConstantsElsewhere,
            Why::NothingCarried,
            Why::Other,
        ];
        let mut all = vec![
            Fallback::NoTwin,
            Fallback::NoDirectory,
            Fallback::NoViewHeap,
            Fallback::NoFedRange,
            Fallback::Refused(DirectRefusal::ReadsLists),
            Fallback::Refused(DirectRefusal::Indexed),
            Fallback::Refused(DirectRefusal::Halves),
            Fallback::Undescribed,
            Fallback::OutsideFed,
            Fallback::BytesAsSlot,
        ];
        all.extend(whys.map(Fallback::Entry));
        all.push(Fallback::NotMade);
        assert_eq!(all.len(), FALLBACKS.len());
        let places: std::collections::BTreeSet<usize> = all.iter().map(|f| f.index()).collect();
        assert_eq!(places.len(), all.len());
        assert_eq!(places.last(), Some(&(FALLBACKS.len() - 1)));
        for why in whys {
            assert_eq!(FALLBACKS[Fallback::Entry(why).index()], WHYS[why as usize]);
        }
        // The listed stage of a twin is not told apart from one that reads lists still.
        assert_eq!(Fallback::Refused(DirectRefusal::NotDirect).index(), Fallback::Refused(DirectRefusal::ReadsLists).index());
    }
}
