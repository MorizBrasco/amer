//! A trap for tests (`LARP_PC_HEAP_CHECK=1`): who writes into memory the game has given back already? What goes back to the game's main heap is
//! filled with a pattern and kept for a while; a block that is not as it was filled when its time is over was written to by somebody who had
//! no business there any more, and the log says what was written, and who had given the block back.
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;

use super::tasks::lock;

/// The main heap, and its function that takes a block back: its first whole instructions.
const HEAP: usize = 0xAAD_45B0;
const GIVE_BACK: usize = 0x4DE_7F20;
const ENTRY: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xEC, 0x28];
/// The heap's small blocks lie in chunks of 16 KiB, which this finds.
const CHUNK_OF: usize = 0x4C10;

const PATTERN: u8 = 0xDB;
/// Blocks above that go back at once.
const LARGEST: usize = 64 << 10;
/// What is kept at most, in each of the queues.
const QUEUES: usize = 16;
const KEPT_BLOCKS: usize = 24 << 10;
const KEPT_BYTES: usize = 6 << 20;
const CALLERS: usize = 14;
const REPORTS: u64 = 60;

type GiveBack = extern "system" fn(usize, *mut u8);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

struct Kept {
    at: usize,
    bytes: usize,
    when: Instant,
    by: [usize; CALLERS],
}

#[derive(Default)]
struct Queue {
    kept: VecDeque<Kept>,
    bytes: usize,
}

static KEPT: [Mutex<Queue>; QUEUES] = [const { Mutex::new(Queue { kept: VecDeque::new(), bytes: 0 }) }; QUEUES];
static LOOKED_AT: AtomicU64 = AtomicU64::new(0);
static FOUND: AtomicU64 = AtomicU64::new(0);

/// The bytes that are not the pattern: from where to where.
fn written(block: &[u8]) -> Option<(usize, usize)> {
    let first = block.iter().position(|&b| b != PATTERN)?;
    let last = block.iter().rposition(|&b| b != PATTERN)?;
    Some((first, last + 1))
}

/// Four bytes at a time, as numbers of either kind.
fn shown(bytes: &[u8]) -> String {
    let words = bytes.chunks_exact(4).take(12).map(|w| {
        let word = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        let number = f32::from_bits(word);
        if (1e-6..1e7).contains(&number.abs()) { format!("{word:08x}({number})") } else { format!("{word:08x}") }
    });
    words.collect::<Vec<_>>().join(" ")
}

fn look(kept: &Kept, base: usize) {
    LOOKED_AT.fetch_add(1, Relaxed);
    // SAFETY: a block of the heap's that is kept from it until after this.
    let block = unsafe { std::slice::from_raw_parts(kept.at as *const u8, kept.bytes) };
    let Some((from, to)) = written(block) else { return };
    if FOUND.fetch_add(1, Relaxed) >= REPORTS {
        return;
    }
    let by: Vec<String> = kept.by.iter().take_while(|&&at| at != 0).map(|&at| place(at, base)).collect();
    tracing::error!(
        "heap trap: {} bytes at {:#x}, given back {} ms before, have new bytes {from:#x}..{to:#x}: {}; given back by {}",
        kept.bytes,
        kept.at,
        kept.when.elapsed().as_millis(),
        shown(&block[from & !3..to.next_multiple_of(4).min(block.len())]),
        by.join(" ")
    );
}

fn place(at: usize, base: usize) -> String {
    match at.checked_sub(base) {
        Some(rva) if rva < 0xB0_6D000 => format!("+{rva:x}"),
        _ => format!("{at:#x}"),
    }
}

extern "system" fn give_back(heap: usize, block: *mut u8) {
    // SAFETY: what stands in the place is the heap's own function, as `detour` moved it.
    let original: GiveBack = unsafe { std::mem::transmute(ORIGINAL.load(Relaxed)) };
    let base = super::base();
    // SAFETY: the program's own memory, and a block its heap handed out.
    let bytes = unsafe {
        if block.is_null() || heap != ((base + HEAP) as *const usize).read() {
            return original(heap, block);
        }
        let chunk_of: extern "system" fn(usize, usize, *mut u8) -> usize = std::mem::transmute(base + CHUNK_OF);
        match chunk_of(((heap + 0x1290) as *const usize).read(), ((heap + 0x1298) as *const usize).read(), block) {
            0 => (block.sub(0xC).cast::<u32>().read_unaligned() & !1) as usize,
            chunk => usize::from(((chunk + 0x20) as *const u16).read()),
        }
    };
    if bytes == 0 || bytes > LARGEST {
        return original(heap, block);
    }
    let mut by = [0; CALLERS];
    // SAFETY: the block is nobody's from here on; the callers' addresses go into a list of ours.
    unsafe {
        RtlCaptureStackBackTrace(1, CALLERS as u32, by.as_mut_ptr().cast::<*mut c_void>(), std::ptr::null_mut());
        block.write_bytes(PATTERN, bytes);
    }
    let at = block as usize;
    let mut over = Vec::new();
    {
        let mut queue = lock(&KEPT[(at >> 4) * 0x9E37 >> 7 & (QUEUES - 1)]);
        queue.bytes += bytes;
        queue.kept.push_back(Kept { at, bytes, when: Instant::now(), by });
        while queue.kept.len() > KEPT_BLOCKS || queue.bytes > KEPT_BYTES {
            let Some(oldest) = queue.kept.pop_front() else { break };
            queue.bytes -= oldest.bytes;
            over.push(oldest);
        }
    }
    for kept in over {
        look(&kept, base);
        original(heap, kept.at as *mut u8);
    }
}

/// How many were looked at and how many were written to, if the trap is set.
pub(super) fn line() -> Option<String> {
    (ORIGINAL.load(Relaxed) != 0).then(|| format!("heap trap: {} blocks looked at, {} written to", LOOKED_AT.load(Relaxed), FOUND.load(Relaxed)))
}

/// Sets the trap if the tests ask for it.
///
/// # Safety
/// `base` is where the game's program is mapped, of the build this is for, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if std::env::var("LARP_PC_HEAP_CHECK").is_ok_and(|value| value == "1") {
        // SAFETY: the function, by its first instructions, which `detour` compares.
        unsafe { larp_loader::detour(base + GIVE_BACK, &ENTRY, &[], give_back as *const () as usize, &ORIGINAL) }.map_err(|e| format!("the heap trap: {e}"))?;
        tracing::info!("heap trap: set; what the game gives back is kept for a while and looked at");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_written_is_found_and_shown() {
        let mut block = [PATTERN; 24];
        assert_eq!(written(&block), None);
        block[4..8].copy_from_slice(&(-0.5f32).to_le_bytes());
        // (The number's lowest bytes are zeros: written, too.)
        assert_eq!(written(&block), Some((4, 8)));
        assert_eq!(shown(&block[4..8]), "bf000000(-0.5)");
        assert_eq!(place(0x1_4000_1234, 0x1_4000_0000), "+1234");
        assert_eq!(place(0x7FF9_0000_0000, 0x1_4000_0000), "0x7ff900000000");
    }
}
