//! `LARP_FED_VIEWS_SHARED=1` (12-19, M5 toward fully native stages): raw
//! views of fed-heap bytes made once and shared by every list.
//!
//! A table entry whose record carries bytes of the fed heap (the card copy of
//! the title's graphics heap, one buffer that lives as long as the run) is
//! read through a raw view of that range. The draw path made such a view in a
//! single slot of each list that read it (`raw_fed_new`, about 1,600 a frame
//! in the city): the same descriptor written again per command list, which a
//! PC renderer makes once. Here the view is made once in a block of slots
//! reserved from the heap's dynamic slots, and found again by its range. The
//! per-list part stays per list: the list's hold of the range it reads
//! (`hold_fed_once`), which the fed heap's in-place writes go by.
//!
//! A slot is given to another range only once no draw state holds it (a
//! state holds a slot from its first use until its list's flight has landed:
//! `release`) and its view has gone unused for [`REUSE_FRAMES`] presents (the
//! oldest first). Presents alone are not enough: a deferred or waiting list
//! can still read the slot after four of them. With every slot fresh or held,
//! the caller falls back to a list's own slot.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

/// Slots reserved per view heap.
const SLOTS: u32 = 1 << 14;
/// Presents a view must go unused before its slot takes another range.
const REUSE_FRAMES: u64 = 4;

/// Whether the shared views are on.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("LARP_FED_VIEWS_SHARED").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(slots = SLOTS, "fed-heap raw views: made once and shared by all lists (LARP_FED_VIEWS_SHARED=1)");
        }
        on
    })
}

/// One heap's block: its first slot, each slot's range and last use, and
/// where the search for a slot to reuse goes on from.
struct Block {
    first: u32,
    map: HashMap<Key, (u32, u32)>,
    owners: Vec<Option<(Key, u64, Option<ID3D12Resource>)>>,
    /// (12-19) Draw states that hold each slot: a state holds a slot from
    /// its first use until its list's flight has landed. A slot with holds
    /// is never given to another range, whatever its age in presents.
    refs: Vec<u32>,
    hand: usize,
}

/// The slots one draw state holds, as (view heap key, slot), each once.
pub(crate) type Held = crate::host::FastSet<(usize, u32)>;

/// What a shared raw view shows: fed-heap bytes by title address and
/// length, or a range of a card buffer (the buffer by its interface
/// pointer, the byte offset, the length); a raw view of either is the same
/// descriptor whoever reads it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    Fed(u64, u32),
    Raw(usize, u64, u64),
    /// A typed `R32_UINT` view of a card buffer range.
    Typed(usize, u64, u64),
}

static BLOCKS: Mutex<Vec<(usize, Block)>> = Mutex::new(Vec::new());
/// Since the last line: views found, views made, misses with every slot fresh,
/// slots not reused because a draw state still held them.
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A draw state's list has landed (or the state is dropped): let go of every
/// slot it held, so they may be given to other ranges.
pub(crate) fn release(held: &mut Held) {
    if held.is_empty() {
        return;
    }
    let mut blocks = BLOCKS.lock().unwrap_or_else(|e| e.into_inner());
    for (heap_key, slot) in held.drain() {
        if let Some((_, block)) = blocks.iter_mut().find(|(k, _)| *k == heap_key)
            && let Some(refs) = slot.checked_sub(block.first).and_then(|i| block.refs.get_mut(i as usize))
        {
            *refs = refs.saturating_sub(1);
        }
    }
}

/// The shared raw view of fed-heap range `(at, len)` in view heap `heap_key`
/// (`host`): its slot and the bias the program adds (as the caller's own
/// view gives). `make` writes the view at a slot. None: no block (the heap
/// gave no slots) or every slot is fresh; the caller makes its own.
pub(crate) fn view(
    heap_key: usize,
    host: &crate::descriptor::host::HostHeap,
    key: Key,
    bias: u32,
    keep: Option<ID3D12Resource>,
    held: &mut Held,
    make: impl FnOnce(u32),
) -> Option<(u32, u32)> {
    let now = crate::queue::presented();
    let mut blocks = BLOCKS.lock().unwrap_or_else(|e| e.into_inner());
    let block = match blocks.iter().position(|(k, _)| *k == heap_key) {
        Some(i) => &mut blocks[i].1,
        None => {
            let (first, n) = host.dynamic_batch(SLOTS, SLOTS)?;
            if n < SLOTS {
                return None;
            }
            tracing::info!(first, slots = n, "fed-heap raw views: a block of slots reserved in a view heap");
            blocks.push((
                heap_key,
                Block {
                    first,
                    map: HashMap::new(),
                    owners: (0..SLOTS).map(|_| None).collect(),
                    refs: vec![0; SLOTS as usize],
                    hand: 0,
                },
            ));
            &mut blocks.last_mut()?.1
        }
    };
    if let Some(&(slot, b)) = block.map.get(&key) {
        if let Some(owner) = block.owners[(slot - block.first) as usize].as_mut() {
            owner.1 = now;
        }
        if held.insert((heap_key, slot)) {
            block.refs[(slot - block.first) as usize] += 1;
        }
        STATS[0].fetch_add(1, Relaxed);
        return Some((slot, b));
    }
    // A free slot, or one whose view went unused for long enough and that no
    // draw state holds (a list that read it may still wait or run).
    let n = block.owners.len();
    let mut found = None;
    let mut refused = false;
    for step in 0..n {
        let i = (block.hand + step) % n;
        match block.owners[i] {
            None => {
                found = Some(i);
                break;
            }
            Some((_, last, _)) if last + REUSE_FRAMES <= now => {
                if block.refs[i] == 0 {
                    found = Some(i);
                    break;
                }
                refused = true;
            }
            _ => {}
        }
    }
    if refused {
        STATS[3].fetch_add(1, Relaxed);
    }
    let Some(i) = found else {
        STATS[2].fetch_add(1, Relaxed);
        return None;
    };
    block.hand = (i + 1) % n;
    if let Some((old, _, _)) = block.owners[i].take() {
        block.map.remove(&old);
    }
    let slot = block.first + i as u32;
    make(slot);
    // (The buffer a range view shows is held while the slot shows it.)
    block.owners[i] = Some((key, now, keep));
    block.map.insert(key, (slot, bias));
    if held.insert((heap_key, slot)) {
        block.refs[i] += 1;
    }
    STATS[1].fetch_add(1, Relaxed);
    Some((slot, bias))
}

/// For the frame-rate line: views found and made a frame, and misses.
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let [found, made, full, refused] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed));
    tracing::info!(
        "fed-heap raw views shared (LARP_FED_VIEWS_SHARED), a frame: {:.0} found, {:.0} made, {:.1} with every slot fresh, {:.1} makes that passed over a slot a list still holds",
        found as f64 / frames,
        made as f64 / frames,
        full as f64 / frames,
        refused as f64 / frames
    );
}
