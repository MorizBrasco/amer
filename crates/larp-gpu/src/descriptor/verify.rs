//! `LARP_DIRECT_VERIFY_GPU=1` (12-20, M5 step 8, a diagnostics aid, with `LARP_DIRECT_TABLES=1`): the card's own
//! decode held against the lists.
//!
//! The direct-form programs, translated under the same switch
//! ([`larp_shader::emit::direct_verify_gpu_enabled`]), store what they decode for each table entry to a ring
//! of [`larp_shader::emit::DIRECT_VERIFY_ENTRIES`] entries of four dwords in memory the CPU maps (as the
//! loop report's buffer is, `crate::loopreport`), shown writable in every view heap at
//! [`larp_shader::emit::direct_verify_slot`]. A draw is sampled (every [`EVERY`]th direct draw, and only the
//! ones that bind the twin): the bind gives each of its tables' record base dwords bit 0 (`draw::State::direct_bases`),
//! which the program takes as the leave to store; every other draw stores to the ring's sink entry.
//!
//! An entry is chosen by where its record lies in the fed heap view (record byte / 32, modulo the ring), and
//! holds that byte, the word decoded, and the record's dword 1 and generation
//! ([`larp_shader::emit::direct_verify_read`]). So the ring needs no draw serial: the CPU, which for a sampled
//! draw built the words today's lists hold for the same entries (`draw::State::direct_verify_begin`, with the
//! bind's own functions, nothing bound) and noted them with the records' dwords ([`Expected`]), looks at
//! the entry of each record once the list the draw is in has landed ([`landed`], where the host sees the
//! list's flight come back), and counts, per form of record ([`super::direct::FORMS`]):
//! - equal: the program's word is the list's;
//! - different: it is another (the first 16 are said);
//! - not written: the entry holds nothing (the program did not run the decode, or the buffer is not shown);
//! - replaced: the entry holds another record's read (a later sampled draw of a record at the same place
//!   with another `i` or generation, or another record that shares the entry): nothing to compare.
//!
//! The bits a list puts in a word for the program's own use (the packed shift of a raw view,
//! `larp_shader::emit::SHIFT_PACK_SHIFT`) are the program's to put in and are not compared. A key that
//! moved between the lists' build and the program's run reads as different once (the generation test makes it the
//! null slot); so does a copy of the fed heap or of a directory word the card has not seen yet, which is the other
//! thing this is for.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use super::direct::{FORMS, Form};
use super::host::HostHeap;
use crate::host::host;
use crate::hostmem::Pool;

/// One draw in this many that binds the direct twin is sampled.
const EVERY: u64 = 64;

/// Entries of the ring, and its size in bytes: the sink entry, then the ring's.
const ENTRIES: usize = larp_shader::emit::DIRECT_VERIFY_ENTRIES as usize;
const BYTES: u64 = (ENTRIES as u64 + 1) * 16;

/// Sampled draws waiting for their list to land, at most (the oldest is let go past it).
const PENDING_MOST: usize = 512;

/// Whether the ring is made, shown and read: the switch, with the direct tables.
#[inline]
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_DIRECT_VERIFY_GPU").is_ok_and(|v| v.trim() == "1") && super::direct::tables_on();
        if on {
            tracing::info!(
                "direct table decode: the programs' decode held against the lists on the card, every {EVERY}th direct draw \
                 (LARP_DIRECT_VERIFY_GPU=1)"
            );
        }
        on
    })
}

/// The ring, in memory the CPU maps.
struct Made {
    buffer: ID3D12Resource,
    data: usize,
}

// SAFETY: D3D12 objects are free-threaded; `data` is a persistent mapping.
unsafe impl Send for Made {}
// SAFETY: as above.
unsafe impl Sync for Made {}

static MADE: OnceLock<Option<Made>> = OnceLock::new();

fn made() -> Option<&'static Made> {
    MADE.get_or_init(|| {
        let (buffer, data) = host()?.shared_buffer(Pool::Diagnostics, BYTES)?;
        // SAFETY: the buffer's whole mapping.
        unsafe { std::ptr::write_bytes(data, 0, BYTES as usize) };
        crate::host::name(&buffer, || "direct table decode: verify ring".into());
        tracing::debug!(slot = larp_shader::emit::direct_verify_slot(), "direct table decode: the verify ring made");
        Some(Made { buffer, data: data as usize })
    })
    .as_ref()
}

/// Shows the ring in view heap `heap` (its first dynamic slot is `first_dynamic`) at the slot programs store
/// through, if the switch is on and the heap puts the slot there.
pub(crate) fn show(heap: &HostHeap, first_dynamic: u32) {
    if !enabled() {
        return;
    }
    let slot = larp_shader::emit::direct_verify_slot();
    if first_dynamic + 7 != slot {
        tracing::warn!(first_dynamic, "direct table decode: no verify ring in a view heap whose slots lie elsewhere");
        return;
    }
    if let Some(made) = made() {
        heap.raw_uav_at(slot, &made.buffer, 0, BYTES);
    }
}

/// What today's lists hold for one entry of a sampled draw's table, with the record it was built from.
pub(crate) struct Expected {
    /// The byte of the fed heap view the record lies at.
    pub(crate) record: u32,
    /// The record's dword 1 and its generation (dword 2), as the CPU read them.
    pub(crate) i: u32,
    pub(crate) generation: u32,
    /// The word the list holds.
    pub(crate) word: u32,
    /// The form of the record, as the CPU's decode tells it.
    pub(crate) form: Form,
}

/// Sampled draws by the id of the list they are in, until it lands.
static PENDING: Mutex<Vec<(u64, Vec<Expected>)>> = Mutex::new(Vec::new());

/// Whether the direct draw now bound is one to sample.
#[inline]
pub(crate) fn sampled() -> bool {
    static DRAWS: AtomicU64 = AtomicU64::new(0);
    enabled() && DRAWS.fetch_add(1, Relaxed) % EVERY == 0
}

/// A sampled draw of list `list`: its entries' words, to be held against the ring once the list lands.
pub(crate) fn begin(list: u64, rows: Vec<Expected>) {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if pending.len() >= PENDING_MOST {
        pending.remove(0);
        CELLS_LOST.fetch_add(1, Relaxed);
    }
    pending.push((list, rows));
}

/// Columns of a form's row.
const EQUAL: usize = 0;
const DIFFERENT: usize = 1;
const NOT_WRITTEN: usize = 2;
const REPLACED: usize = 3;
static CELLS: [[AtomicU64; 4]; FORMS.len()] = [const { [const { AtomicU64::new(0) }; 4] }; FORMS.len()];
/// Sampled draws let go for want of room, a frame's worth, before their list landed.
static CELLS_LOST: AtomicU64 = AtomicU64::new(0);
/// The first differences said.
const SAMPLES: u32 = 16;
static SAID: AtomicU32 = AtomicU32::new(0);

/// The bits of a list's word the program puts in itself (a raw view's packed shift), left out of a compare.
const PACKED: u32 = 3 << larp_shader::emit::SHIFT_PACK_SHIFT;

/// How the ring's entry `d` answers for `want`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Verdict {
    Equal,
    Different,
    NotWritten,
    Replaced,
}

/// The ring's entry for the record at byte `record` of the fed heap view, as it was read.
pub(crate) fn entry_of(record: u32) -> usize {
    (record as usize >> 5 & (ENTRIES - 1)) + 1
}

/// What the entry `d` (four dwords of the ring) says of `want`.
pub(crate) fn judge(d: [u32; 4], want: &Expected) -> Verdict {
    let Some((record, word, i, generation)) = larp_shader::emit::direct_verify_read(d) else {
        return Verdict::NotWritten;
    };
    if record != want.record || i != want.i || generation != want.generation {
        return Verdict::Replaced;
    }
    if word & !PACKED == want.word & !PACKED { Verdict::Equal } else { Verdict::Different }
}

/// List `list` landed: the entries of its sampled draws are held against the ring.
pub(crate) fn landed(list: u64) {
    if !enabled() {
        return;
    }
    let Some(Some(made)) = MADE.get() else { return };
    let mine: Vec<Vec<Expected>> = {
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        if pending.is_empty() {
            return;
        }
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut *pending).into_iter().partition(|(id, _)| *id == list);
        *pending = rest;
        mine.into_iter().map(|(_, rows)| rows).collect()
    };
    let data = made.data as *const u32;
    for rows in mine {
        for want in &rows {
            let at = entry_of(want.record) * 4;
            // SAFETY: the mapping of `BYTES` bytes; a program may store to it while it is read (an entry
            // read in the middle of a store reads as another record's or as different: nothing is cleared).
            let d: [u32; 4] = std::array::from_fn(|k| unsafe { data.add(at + k).read_volatile() });
            let verdict = judge(d, want);
            let column = match verdict {
                Verdict::Equal => EQUAL,
                Verdict::Different => DIFFERENT,
                Verdict::NotWritten => NOT_WRITTEN,
                Verdict::Replaced => REPLACED,
            };
            CELLS[want.form as usize][column].fetch_add(1, Relaxed);
            if verdict == Verdict::Different && SAID.fetch_add(1, Relaxed) < SAMPLES {
                tracing::warn!(
                    form = FORMS[want.form as usize],
                    record = format_args!("{:#x}", want.record),
                    list = format_args!("{:#x}", want.word),
                    program = format_args!("{:#x}", d[1]),
                    "direct table decode: the program's decode on the card differs from the list's word (the first 16 are said)"
                );
            }
        }
    }
}

/// For the frame-rate line, with the other direct lines: per record form, entries of sampled draws a frame
/// the program decoded as the list had it, differently, never stored, and stored over; zeroed.
pub(crate) fn line(frames: f64) {
    if !enabled() || frames <= 0.0 {
        return;
    }
    let mut text = Vec::new();
    let mut all = [0u64; 4];
    for (form, row) in CELLS.iter().enumerate() {
        let n: [u64; 4] = std::array::from_fn(|k| row[k].swap(0, Relaxed));
        if n.iter().sum::<u64>() == 0 {
            continue;
        }
        for k in 0..4 {
            all[k] += n[k];
        }
        text.push(format!(
            "{}: {:.1} equal, {:.1} different, {:.1} not written, {:.1} replaced",
            FORMS[form],
            n[EQUAL] as f64 / frames,
            n[DIFFERENT] as f64 / frames,
            n[NOT_WRITTEN] as f64 / frames,
            n[REPLACED] as f64 / frames
        ));
    }
    let lost = CELLS_LOST.swap(0, Relaxed);
    if !text.is_empty() || lost > 0 {
        tracing::info!(
            "direct table decode (LARP_DIRECT_VERIFY_GPU), entries of sampled draws a frame, the program's word against the \
             list's: {:.1} equal, {:.1} different, {:.1} not written, {:.1} replaced, {lost} draws let go before their list \
             landed; by record form: {}",
            all[EQUAL] as f64 / frames,
            all[DIFFERENT] as f64 / frames,
            all[NOT_WRITTEN] as f64 / frames,
            all[REPLACED] as f64 / frames,
            text.join("; ")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want() -> Expected {
        Expected { record: 0x1240, i: 9, generation: 5, word: 1234, form: Form::Plain }
    }

    #[test]
    fn an_entry_is_judged_by_its_record_and_its_word() {
        let w = want();
        // As the program stores it: the record's byte with bit 0 set, the word, `i`, the generation.
        assert_eq!(judge([0x1241, 1234, 9, 5], &w), Verdict::Equal);
        assert_eq!(judge([0x1241, 1235, 9, 5], &w), Verdict::Different);
        // Never written, or written for another record (another place, `i` or generation).
        assert_eq!(judge([0; 4], &w), Verdict::NotWritten);
        assert_eq!(judge([0x1261, 1234, 9, 5], &w), Verdict::Replaced);
        assert_eq!(judge([0x1241, 1234, 10, 5], &w), Verdict::Replaced);
        assert_eq!(judge([0x1241, 1234, 9, 6], &w), Verdict::Replaced);
    }

    #[test]
    fn the_shift_bits_a_list_packs_in_are_not_compared() {
        let w = Expected { word: 77 | 2 << larp_shader::emit::SHIFT_PACK_SHIFT, ..want() };
        assert_eq!(judge([0x1241, 77, 9, 5], &w), Verdict::Equal);
        // A host slot is below those bits, and the heap form's flag above them.
        let w = Expected { word: larp_shader::emit::BYTES_IN_HEAP | 5, ..want() };
        assert_eq!(judge([0x1241, 5, 9, 5], &w), Verdict::Different);
        assert_eq!(judge([0x1241, larp_shader::emit::BYTES_IN_HEAP | 5, 9, 5], &w), Verdict::Equal);
    }

    #[test]
    fn a_record_has_its_entry_past_the_sink_and_within_the_ring() {
        assert_eq!(entry_of(0), 1);
        assert_eq!(entry_of(32), 2);
        // The ring wraps over its entries: one past the last is the first again; entry 0 is never named.
        assert_eq!(entry_of((ENTRIES as u32) << 5), 1);
        assert_eq!(entry_of(((ENTRIES as u32) - 1) << 5), ENTRIES);
        assert_eq!(BYTES, (ENTRIES as u64 + 1) * 16);
    }

    #[test]
    fn nothing_is_sampled_or_read_with_the_switch_off() {
        // (The unit tests run with no `LARP_DIRECT_VERIFY_GPU`.)
        assert!(!sampled());
        landed(1);
        line(1.0);
    }
}
