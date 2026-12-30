//! Who waits for whom (`LARP_PC_RENDER_LABELS=1`, a tool): the engine's waits, and what it has the card write behind its work, by address and
//! value; and when our submission gives them to the card, and the card is through with them. A `shot` of a scene writes the last of them down
//! (`<shot>-labels.txt`), with the words of the engine's fences.
//!
//! What the submission of ours has to know (`docs/PC_RENDER.md`, "Submission") is which of the words that somebody waits for the card writes, on
//! which queue, whether their values only ever grow, and which the processor writes.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use super::files::word;
use crate::title::get;

/// So many are kept.
const KEPT: usize = 60_000;
/// The frame the engine records.
const FRAME: usize = 0xA94_37AC;
/// Its batches: the graphics queue's, and where it keeps those of the compute queues.
const GRAPHICS_BATCH: usize = 0x75E_0E98;
const COMPUTE_BATCHES: [usize; 4] = [0x689_29D8, 0x689_29E0, 0x689_29E8, 0x689_29F0];

struct Event {
    at: Instant,
    frame: u32,
    what: &'static str,
    ctx: usize,
    address: u64,
    value: u64,
    /// What lay at the address then.
    there: Option<u64>,
}

static ALL: Mutex<VecDeque<Event>> = Mutex::new(VecDeque::new());

#[inline]
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_PC_RENDER_LABELS").is_ok_and(|v| v.trim() == "1"))
}

/// The engine is about to put this into one of its lists.
///
/// # Safety
/// The image at `base` is the build the places are for.
pub(super) unsafe fn note(base: usize, what: &'static str, ctx: usize, address: u64, value: Option<u64>) {
    // SAFETY: the caller's.
    let frame = unsafe { get::<u32>(base + FRAME) };
    keep(Event { at: Instant::now(), frame, what, ctx, address, value: value.unwrap_or(frame.into()), there: word(address) });
}

/// Something our submission does with the queue `which`. (Costs nothing when nobody asked for it.)
#[inline]
pub(super) fn went(what: &'static str, which: usize, address: u64, value: u64) {
    if on() {
        keep(Event { at: Instant::now(), frame: 0, what, ctx: which, address, value, there: None });
    }
}

fn keep(e: Event) {
    let mut all = ALL.lock().unwrap_or_else(|e| e.into_inner());
    if all.len() == KEPT {
        all.pop_front();
    }
    all.push_back(e);
}

/// All of it as text.
///
/// # Safety
/// As [`note`].
pub(super) unsafe fn text(base: usize) -> String {
    /// A fence's method that says where its word is, by its place in the table.
    const WORD_OF: usize = 0x60;
    let mut text = String::new();
    // SAFETY: the caller's: the engine's five batches, each with its fence, which lives as long as the game.
    unsafe {
        let batches = COMPUTE_BATCHES.iter().map(|b| get::<usize>(base + b));
        for (id, batch) in std::iter::once(base + GRAPHICS_BATCH).chain(batches).enumerate() {
            let fence = if batch == 0 { 0 } else { get::<usize>(batch + 0x10) };
            if fence == 0 {
                continue;
            }
            let word_of = std::mem::transmute::<usize, extern "system" fn(usize) -> u64>(get::<usize>(get::<usize>(fence) + WORD_OF));
            let at = word_of(fence);
            text.push_str(&format!("FENCE {id} word {at:#x} is {:x?} next {:#x}\n", word(at), get::<u64>(batch + 0x30)));
        }
    }
    let all = ALL.lock().unwrap_or_else(|e| e.into_inner());
    let Some(first) = all.front().map(|e| e.at) else { return text };
    for e in all.iter() {
        let (at, there) = ((e.at - first).as_micros(), e.there.map_or("-".into(), |t| format!("{t:#x}")));
        text.push_str(&format!("{at} f{} {:x} {} {:#x} {:#x} there {there}\n", e.frame, e.ctx, e.what, e.address, e.value));
    }
    text
}
