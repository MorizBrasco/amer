//! `LARP_DIRECT_DIRECTORY=1` (12-19, M5 step 1): the answers the layer keeps
//! for the tables' records, copied to card-visible memory as numbers, where a
//! translated program can read them (the direct table decode, `LARP_DIRECT_VERIFY`
//! holds its CPU model against today's lists: [`super::direct`]). Nothing is
//! read from here by a shader yet, and with the switch off nothing here
//! exists: no buffer is made, no view shown, and each place the layer stores
//! a key costs one load of an empty cell.
//!
//! Four buffers, each a raw view the host shows at a fixed slot of every view
//! heap past the heap view (`larp_shader::emit::direct_table_slot` and the
//! three after it):
//! - the keys of the table's entries, by entry, a qword each: the generation
//!   the entry's view answers (with the texture flag, bit 31) above, its host
//!   slot below, 0 none (`stage::Entry::key`);
//! - the same for the entries of the placed table;
//! - the serial of the frame set that owns each staging slot, 0 none
//!   (`stage::Heap::owner`);
//! - four qwords of constants: the heap index of the first staging slot, the
//!   null slot, and the first and the end title address of the fed heap view
//!   (0 and 0 until it is made).
//!
//! **Where it is written.** Where the layer stores a key or an owner word
//! (`stage::put_kept`, `forgot`, `left`, the clears of a change and of the
//! idle sweep, the frame sets' owner words), it calls [`changed`] or
//! [`owner_changed`], which copy what the layer's own word holds *now*: not the
//! value that was stored, but a read of the word after it, written, and read
//! again until it stands. A copy written late by a thread that lost a race
//! (a clear and a making at once) is so made the layer's again by the thread
//! whose store came last, and the card never holds a key the layer has not
//! held and does not still hold once the writers are done. A qword is stored
//! whole, so a reader sees an old key or a new one, never half of each.
//!
//! **Versioning.** A key carries its generation, and the decode takes it only
//! for records of that generation (`direct::answers`): a copy that is a moment
//! behind the layer's is a key of a generation that moved, which fails the
//! compare and is not taken. The directory itself is never freed (it is one
//! per process, as the loop report's buffer is). What a key names is retired
//! as today: the host slot of a view that ended waits until every list that
//! could have named it has completed (`stage::retire`, the order of lists);
//! the key is cleared first, and only then does the slot wait.
//!
//! **What this does not settle** (step 8, `LARP_DIRECT_VERIFY` on the card):
//! a program reads the directory when it *runs*, a list read the slot when it
//! was *built*; a key that moves in between is read at its new value. The
//! generation test makes that a miss (the null slot), not another record's
//! view, but a draw in flight over a view that ended after its bind is told
//! of it.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Acquire, Ordering::Release};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use super::direct::Directory;
use super::host::HostHeap;
use super::stage;

/// Whether the directory is made and kept.
#[inline]
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        // (12-19, M5 step 7) Also where `LARP_DIRECT_TABLES` is on: the programs it makes read this.
        let on = std::env::var("LARP_DIRECT_DIRECTORY").is_ok_and(|v| v.trim() == "1") || super::direct::tables_on();
        if on {
            tracing::info!("direct table decode: the layer's view keys copied to card-visible buffers (LARP_DIRECT_DIRECTORY=1)");
        }
        on
    })
}

/// Which table a key is an entry of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Which {
    /// `stage::TABLE`: the entries of the title's own tables.
    Table,
    /// `stage::PLACED_TABLE`: placed textures, mip handles, pieces.
    Placed,
}

/// Cells of the constants.
const FRAME_BASE: u32 = 0;
const NULL_SLOT: u32 = 1;
const FED_START: u32 = 2;
const FED_END: u32 = 3;

/// A copy is written again while the layer's word changes under the writer,
/// this many times at most (another writer's own copy ends it).
const SETTLE: u32 = 8;

/// `len` qwords of memory that outlives the card (see [`Card`]).
struct Words {
    ptr: *const AtomicU64,
    len: usize,
}
// SAFETY: the memory is atomics, and stays mapped while the card lives.
unsafe impl Send for Words {}
// SAFETY: as above.
unsafe impl Sync for Words {}

impl Words {
    fn cell(&self, i: u32) -> Option<&AtomicU64> {
        // SAFETY: in range of `len` qwords the card keeps mapped, 8-aligned.
        ((i as usize) < self.len).then(|| unsafe { &*self.ptr.add(i as usize) })
    }

    fn load(&self, i: u32) -> Option<u64> {
        self.cell(i).map(|c| c.load(Acquire))
    }
}

/// The buffers, held for the views shown over them.
struct Shown([ID3D12Resource; 4]);
// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Shown {}
// SAFETY: as above.
unsafe impl Sync for Shown {}

/// The card-side copy of the layer's published words.
pub(crate) struct Card {
    table: Words,
    placed: Words,
    owner: Words,
    constants: Words,
    shown: Option<Shown>,
    /// Memory behind the words when there is no buffer (the unit tests').
    _memory: Box<dyn std::any::Any + Send + Sync>,
}

static CARD: OnceLock<Option<Card>> = OnceLock::new();

/// The card's copy, if the switch is on and it was made (at the first view
/// heap, [`show`]).
#[inline]
pub(crate) fn card() -> Option<&'static Card> {
    CARD.get()?.as_ref()
}

/// The directory, made now: four buffers the CPU maps (system memory, write-back: the
/// verify mode reads them back) and shaders read, zeroed, `owners` staging slots.
fn made(owners: u32) -> Option<&'static Card> {
    CARD.get_or_init(|| {
        let host = crate::host::host()?;
        let entries = u64::from(larp_shader::emit::DIRECT_DIRECTORY_ENTRIES);
        let sizes = [entries * 8, entries * 8, u64::from(owners) * 8, 4 * 8];
        let mut made = Vec::new();
        for (size, what) in sizes.into_iter().zip(["table keys", "placed table keys", "frame set owners", "constants"]) {
            let (buffer, data) = host.shared_buffer(crate::hostmem::Pool::Bind, size)?;
            crate::host::name(&buffer, || format!("direct table decode: {what}"));
            made.push((buffer, data, (size / 8) as usize));
        }
        let words = |k: usize| Words { ptr: made[k].1.cast::<AtomicU64>().cast_const(), len: made[k].2 };
        let (table, placed, owner, constants) = (words(0), words(1), words(2), words(3));
        let shown = Shown(std::array::from_fn(|k| made[k].0.clone()));
        tracing::debug!(
            slots = ?[
                larp_shader::emit::direct_table_slot(),
                larp_shader::emit::direct_placed_slot(),
                larp_shader::emit::direct_owner_slot(),
                larp_shader::emit::direct_constants_slot(),
            ],
            "direct table decode: the directory's buffers made"
        );
        Some(Card { table, placed, owner, constants, shown: Some(shown), _memory: Box::new(()) })
    })
    .as_ref()
}

/// Shows the directory in view heap `heap` (its first dynamic slot is
/// `first_dynamic`; its staging region begins at `frame_base`, with `owners`
/// slots) at the slots shaders read, if the switch is on and the heap puts
/// them there; writes the constants only the heap knows.
pub(crate) fn show(heap: &HostHeap, first_dynamic: u32, frame_base: u32, owners: u32) {
    if !enabled() {
        return;
    }
    if first_dynamic + 3 != larp_shader::emit::direct_table_slot() {
        tracing::warn!(first_dynamic, "direct table decode: no directory in a view heap whose slots lie elsewhere");
        return;
    }
    let Some(card) = made(owners) else { return };
    if let Some(Shown(buffers)) = &card.shown {
        let slots = [
            larp_shader::emit::direct_table_slot(),
            larp_shader::emit::direct_placed_slot(),
            larp_shader::emit::direct_owner_slot(),
            larp_shader::emit::direct_constants_slot(),
        ];
        let sizes = [&card.table, &card.placed, &card.owner, &card.constants].map(|w| w.len as u64 * 8);
        for ((slot, buffer), len) in slots.into_iter().zip(buffers).zip(sizes) {
            heap.raw_at(slot, buffer, 0, len);
        }
    }
    card.write_constant(FRAME_BASE, u64::from(frame_base));
    card.write_constant(NULL_SLOT, u64::from(heap.title_null()));
}

impl Card {
    fn write_constant(&self, k: u32, v: u64) {
        if let Some(cell) = self.constants.cell(k) {
            cell.store(v, Release);
        }
    }

    /// Stores into `words[i]` what `read` (the layer's own word) gives, and
    /// again while it changes under the writer.
    fn sync(words: &Words, i: u32, read: impl Fn() -> u64) {
        let Some(cell) = words.cell(i) else { return };
        for _ in 0..SETTLE {
            let v = read();
            cell.store(v, Release);
            if read() == v {
                return;
            }
        }
    }

    /// An in-memory card for the unit tests: `entries` keys a table and
    /// `owners` staging slots.
    #[cfg(test)]
    pub(crate) fn in_memory(entries: usize, owners: usize) -> Card {
        let make = |n: usize| -> Box<[AtomicU64]> { (0..n).map(|_| AtomicU64::new(0)).collect() };
        let memory = [make(entries), make(entries), make(owners), make(4)];
        let words = |k: usize| Words { ptr: memory[k].as_ptr(), len: memory[k].len() };
        let (table, placed, owner, constants) = (words(0), words(1), words(2), words(3));
        Card { table, placed, owner, constants, shown: None, _memory: Box::new(memory) }
    }

    /// The card's copy of table entry `i`'s key (none past the buffer).
    #[cfg(test)]
    pub(crate) fn table_key(&self, i: u32) -> Option<u64> {
        self.table.load(i)
    }

    /// The same for entry `entry` of the placed table.
    #[cfg(test)]
    pub(crate) fn placed_key(&self, entry: u32) -> Option<u64> {
        self.placed.load(entry)
    }

    /// Sets the constants a test would have [`show`] and the fed heap view write.
    #[cfg(test)]
    pub(crate) fn set_constants(&self, frame_base: u32, null: u32, fed: (u64, u64)) {
        self.write_constant(FRAME_BASE, u64::from(frame_base));
        self.write_constant(NULL_SLOT, u64::from(null));
        self.write_constant(FED_START, fed.0);
        self.write_constant(FED_END, fed.1);
    }

    #[cfg(test)]
    pub(crate) fn set_owner(&self, slot: u32, owner: u64) {
        if let Some(c) = self.owner.cell(slot) {
            c.store(owner, Release);
        }
    }

    #[cfg(test)]
    pub(crate) fn set_key(&self, which: Which, i: u32, key: u64) {
        let words = match which {
            Which::Table => &self.table,
            Which::Placed => &self.placed,
        };
        if let Some(c) = words.cell(i) {
            c.store(key, Release);
        }
    }
}

/// The unit tests' card, in memory, made once for the process: the hooks
/// of `stage` write to it, as they would to the buffers.
#[cfg(test)]
pub(crate) fn install_for_test() -> &'static Card {
    CARD.get_or_init(|| Some(Card::in_memory(larp_shader::emit::DIRECT_DIRECTORY_ENTRIES as usize, 64)))
        .as_ref()
        .expect("the test card")
}

/// The layer stored table entry `i`'s key (`which`): the card's copy follows.
#[inline]
pub(super) fn changed(which: Which, i: u32) {
    let Some(card) = card() else { return };
    match which {
        Which::Table => Card::sync(&card.table, i, || stage::published_table_key(i)),
        Which::Placed => Card::sync(&card.placed, i, || stage::published_placed_key(i)),
    }
}

/// The layer stored the owner of staging slot `slot`.
#[inline]
pub(super) fn owner_changed(slot: u32) {
    let Some(card) = card() else { return };
    Card::sync(&card.owner, slot, || stage::published_owner(slot).map_or(0, |(_, owner)| owner));
}

/// The fed heap view was made: it shows title addresses `[start, end)`. The
/// end is stored last, as `HostHeap::heap_view` does: with it, the start is
/// there.
pub(crate) fn fed_changed(start: u64, end: u64) {
    let Some(card) = card() else { return };
    card.write_constant(FED_START, start);
    card.write_constant(FED_END, end);
}

/// The card's copy, read as a decoder reads what it is given
/// ([`super::direct::Directory`]). An index past a buffer reads 0, as a view
/// of a buffer's size does in a shader; `outside` says one did.
pub(crate) struct CardDirectory<'a> {
    pub(crate) card: &'a Card,
    pub(crate) outside: std::cell::Cell<bool>,
}

impl<'a> CardDirectory<'a> {
    pub(crate) fn new(card: &'a Card) -> Self {
        Self { card, outside: std::cell::Cell::new(false) }
    }

    fn read(&self, words: &Words, i: u32) -> u64 {
        words.load(i).unwrap_or_else(|| {
            self.outside.set(true);
            0
        })
    }
}

impl Directory for CardDirectory<'_> {
    fn table_key(&self, i: u32) -> u64 {
        self.read(&self.card.table, i)
    }

    fn placed_key(&self, entry: u32) -> u64 {
        self.read(&self.card.placed, entry)
    }

    fn frame_owner(&self, slot: u32) -> Option<(u32, u64)> {
        let base = self.card.constants.load(FRAME_BASE)? as u32;
        // (0: the heap has not told its staging region.)
        if base == 0 {
            return None;
        }
        Some((base, self.card.owner.load(slot)?))
    }

    fn fed_range(&self) -> Option<(u64, u64)> {
        let end = self.card.constants.load(FED_END)?;
        let start = self.card.constants.load(FED_START)?;
        (end != 0).then_some((start, end))
    }

    fn null_slot(&self) -> u32 {
        self.card.constants.load(NULL_SLOT).unwrap_or(0) as u32
    }
}

/// Entries of the card's copy that differ from the layer's words now:
/// `(checked, different)` over the table's keys, the placed table's keys
/// and the owners (an entry is checked when either side holds a word).
/// Writers at the moment of the scan make a few differ for a moment; one
/// that stays is a store that did not reach the card.
pub(crate) fn scan() -> Option<[(u64, u64); 3]> {
    let card = card()?;
    let one = |words: &Words, published: &dyn Fn(u32) -> u64| {
        let (mut checked, mut different) = (0, 0);
        for i in 0..words.len as u32 {
            let (copy, layer) = (words.load(i).unwrap_or(0), published(i));
            if copy != 0 || layer != 0 {
                checked += 1;
                different += u64::from(copy != layer);
            }
        }
        (checked, different)
    };
    Some([
        one(&card.table, &stage::published_table_key),
        one(&card.placed, &stage::published_placed_key),
        one(&card.owner, &|slot: u32| stage::published_owner(slot).map_or(0, |(_, owner)| owner)),
    ])
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering::Relaxed;

    use super::*;

    #[test]
    fn a_copy_follows_the_word_it_reads_until_it_stands() {
        let card = Card::in_memory(8, 4);
        let word = AtomicU64::new(5);
        // Changes once after the first read, as a racing clear does.
        let reads = std::cell::Cell::new(0);
        Card::sync(&card.table, 3, || {
            reads.set(reads.get() + 1);
            if reads.get() == 2 { word.store(0, Relaxed) }
            word.load(Relaxed)
        });
        assert_eq!(card.table_key(3), Some(0));
        word.store(7, Relaxed);
        Card::sync(&card.table, 3, || word.load(Relaxed));
        assert_eq!(card.table_key(3), Some(7));
    }

    #[test]
    fn indexes_past_a_buffer_are_not_written_and_read_as_zero() {
        let card = Card::in_memory(8, 4);
        Card::sync(&card.table, 8, || 9);
        Card::sync(&card.owner, 4, || 9);
        assert_eq!(card.table_key(8), None);
        let dir = CardDirectory::new(&card);
        assert!(!dir.outside.get());
        assert_eq!(dir.table_key(9), 0);
        assert!(dir.outside.get());
    }

    #[test]
    fn the_constants_are_what_a_decoder_is_told() {
        let card = Card::in_memory(8, 4);
        let dir = CardDirectory::new(&card);
        // Nothing told yet.
        assert_eq!(dir.frame_owner(1), None);
        assert_eq!(dir.fed_range(), None);
        card.set_constants(500, 77, (0x1000_0000, 0x1001_0000));
        card.set_owner(1, 9);
        assert_eq!(dir.frame_owner(1), Some((500, 9)));
        assert_eq!(dir.frame_owner(4), None);
        assert_eq!(dir.fed_range(), Some((0x1000_0000, 0x1001_0000)));
        assert_eq!(dir.null_slot(), 77);
    }
}
