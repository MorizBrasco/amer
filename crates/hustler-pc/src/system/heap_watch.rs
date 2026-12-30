//! Another trap for tests (`LARP_PC_HEAP_CHECK=2`), one that changes nothing of what the game does: it writes down for every small block of the
//! game's heaps who took it and who gave it back, and looks at a block whenever it changes hands. One that is given back twice, one that is
//! handed out although somebody has it, and one that was written to after it had been given back (its first word says where the next free block
//! is) are told with everybody who had to do with it. (`heap_check` keeps what was given back from being used again, and so it hides what goes
//! wrong only when it is.)
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::OnceLock;
use std::time::Instant;

use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
use windows_sys::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;

/// The two functions every small block goes through, by their first instructions: a pool's first free block, and a block back to its pool.
const TAKE: usize = 0x4DA_C530;
const GIVE: usize = 0x540_ABB0;
const ENTRY: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];

/// A pool has its blocks in chunks of 16 KiB, each with a head: `{the first free block's place u32, how many are free u16, changes u16}`, ….
const CHUNK: usize = 16 << 10;
/// Of a pool's: how many blocks a chunk has, and how large they are.
const POOL_BLOCKS: usize = 0xB0;
const POOL_SIZE: usize = 0xB2;

const CALLERS: usize = 7;
const REPORTS: u64 = 40;
/// Callers in our own library, told apart from those in the game.
const OURS: u32 = 1 << 31;

const TAKEN: u32 = 1;
const FREE: u32 = 2;

#[derive(Default)]
struct Block {
    state: AtomicU32,
    /// Milliseconds since the trap was set.
    when: AtomicU32,
    took: [AtomicU32; CALLERS],
    gave: [AtomicU32; CALLERS],
}

/// What is known of one chunk's blocks.
struct Chunk {
    at: usize,
    form: Form,
    blocks: Box<[Block]>,
}

/// How a pool divides its chunks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Form {
    size: usize,
    count: usize,
}

impl Form {
    /// # Safety
    /// `pool` is one of the heaps' pools.
    unsafe fn of(pool: usize) -> Form {
        // SAFETY: the two numbers never change.
        unsafe { Form { size: usize::from(((pool + POOL_SIZE) as *const u16).read()), count: usize::from(((pool + POOL_BLOCKS) as *const u16).read()) } }
    }

    /// Which block begins there, counted from the chunk's beginning.
    fn block(self, place: usize) -> Option<usize> {
        let step = self.size & self.size.wrapping_neg();
        let from = (0x2F + step) & !(step.max(1) - 1);
        let at = place.checked_sub(from)?;
        (at.checked_rem(self.size)? == 0 && at / self.size < self.count).then(|| at / self.size)
    }
}

/// By the chunk's address. (The heaps lie together: two chunks for the same place are not to be expected; the later one would win.)
static CHUNKS: [AtomicPtr<Chunk>; 1 << 20] = [const { AtomicPtr::new(std::ptr::null_mut()) }; 1 << 20];

fn known(chunk: usize) -> Option<&'static Chunk> {
    let entry = CHUNKS[chunk / CHUNK % CHUNKS.len()].load(Acquire);
    // SAFETY: what was put in there is never taken away.
    (unsafe { entry.as_ref() }).filter(|c| c.at == chunk)
}

fn chunk(at: usize, form: Form) -> &'static Chunk {
    if let Some(chunk) = known(at).filter(|c| c.form == form) {
        return chunk;
    }
    let entry = &CHUNKS[at / CHUNK % CHUNKS.len()];
    let before = entry.load(Acquire);
    let made = Box::into_raw(Box::new(Chunk { at, form, blocks: (0..form.count).map(|_| Block::default()).collect() }));
    match entry.compare_exchange(before, made, AcqRel, Acquire) {
        // SAFETY: just made, and never taken away.
        Ok(_) => unsafe { &*made },
        // SAFETY: nobody saw ours; the other one is never taken away.
        Err(other) => unsafe {
            drop(Box::from_raw(made));
            &*other
        },
    }
}

type Callers = [u32; CALLERS];

fn callers() -> Callers {
    let mut found = [std::ptr::null_mut::<c_void>(); CALLERS];
    // SAFETY: the addresses go into a list of ours. (Ourselves and our caller left out.)
    unsafe { RtlCaptureStackBackTrace(2, CALLERS as u32, found.as_mut_ptr(), std::ptr::null_mut()) };
    let (game, ours) = (super::base(), our_own());
    found.map(|at| match at as usize {
        0 => 0,
        at if at.wrapping_sub(game) < 0xB0_6D000 => (at - game) as u32,
        at if at.wrapping_sub(ours) < 64 << 20 => (at - ours) as u32 | OURS,
        _ => u32::MAX,
    })
}

/// Where our own library is mapped.
fn our_own() -> usize {
    static AT: OnceLock<usize> = OnceLock::new();
    *AT.get_or_init(|| {
        let mut module = std::ptr::null_mut();
        // SAFETY: asks for the library an address of its own belongs to.
        unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, our_own as *const () as *const u16, &mut module) };
        module as usize
    })
}

fn told(callers: &[AtomicU32; CALLERS]) -> String {
    named(callers.each_ref().map(|c| c.load(Relaxed)))
}

fn named(callers: Callers) -> String {
    let all: Vec<String> = callers.iter().take_while(|&&at| at != 0).map(|&at| if at == u32::MAX { "?".into() } else if at & OURS != 0 { format!("ours+{:x}", at & !OURS) } else { format!("+{at:x}") }).collect();
    if all.is_empty() { "nobody we saw".into() } else { all.join(" < ") }
}

fn now() -> u32 {
    static SET: OnceLock<Instant> = OnceLock::new();
    SET.get_or_init(Instant::now).elapsed().as_millis() as u32
}

impl Block {
    fn changes(&self, state: u32, by: &Callers) {
        let list = if state == TAKEN { &self.took } else { &self.gave };
        list.iter().zip(by).for_each(|(to, &from)| to.store(from, Relaxed));
        self.when.store(now(), Relaxed);
    }

    fn whose(&self) -> &'static str {
        match self.state.load(Relaxed) {
            TAKEN => "is somebody's",
            FREE => "is free",
            _ => "was not seen yet",
        }
    }

    fn history(&self) -> String {
        format!("taken by {}; given back by {}; the later of the two {} ms before", told(&self.took), told(&self.gave), now().saturating_sub(self.when.load(Relaxed)))
    }
}

/// The words a block consists of.
///
/// # Safety
/// `block` has `bytes` bytes that may be read.
unsafe fn words(block: usize, bytes: usize) -> String {
    // SAFETY: as said.
    let all = unsafe { std::slice::from_raw_parts(block as *const u64, bytes / 8) };
    all.iter().take(16).map(|w| format!("{w:x}")).collect::<Vec<_>>().join(" ")
}

/// A block has just come from its pool: what is wrong with it?
///
/// # Safety
/// `pool` is one of the heaps' pools, and `block` what it has handed out to `by` just now.
unsafe fn taken(pool: usize, block: usize, by: &Callers) -> Option<String> {
    // SAFETY: a pool.
    let form = unsafe { Form::of(pool) };
    let (at, place) = (block & !(CHUNK - 1), block & (CHUNK - 1));
    let Some(index) = form.block(place) else {
        return Some(format!("the pool of {} bytes hands out {block:#x}, where no block of it begins, to {}", form.size, named(*by)));
    };
    let blocks = &chunk(at, form).blocks;
    let mine = &blocks[index];
    // SAFETY: the block is the caller's alone, and what stands in it is still what the pool read there; the head is always there.
    let (next, head) = unsafe { ((block as *const u32).read_volatile() as usize, (at as *const u64).read_volatile()) };
    let before = mine.state.swap(TAKEN, AcqRel);
    let wrong = if before == TAKEN {
        Some("is handed out although somebody has it")
    } else if next != 0 && form.block(next).is_none() || next == 0 && head as u32 == 0 && (head >> 32) as u16 != 0 {
        Some("was written to after it had been given back")
    } else {
        None
    };
    let said = wrong.map(|wrong| {
        // SAFETY: as above.
        let holds = unsafe { words(block, form.size) };
        // (Somebody who writes behind the end of theirs writes into the next one.)
        let neighbour = index.checked_sub(1).map_or_else(String::new, |i| {
            // SAFETY: the block before this one, in the same chunk.
            format!("; the one before it {}: {}, it holds {}", blocks[i].whose(), blocks[i].history(), unsafe { words(block - form.size, form.size) })
        });
        format!("a block of {} bytes at {block:#x} {wrong}: {}; it holds {holds}; now taken by {}{neighbour}", form.size, mine.history(), named(*by))
    });
    mine.changes(TAKEN, by);
    said
}

/// A block is about to go back to its pool: is it one that may?
///
/// # Safety
/// `pool` is one of the heaps' pools, and `block` what `by` gives back to it.
unsafe fn given(pool: usize, block: usize, by: &Callers) -> Option<String> {
    // SAFETY: a pool.
    let form = unsafe { Form::of(pool) };
    let (at, place) = (block & !(CHUNK - 1), block & (CHUNK - 1));
    let Some(index) = form.block(place) else {
        return Some(format!("{block:#x}, where no block of the pool of {} bytes begins, is given back by {}", form.size, named(*by)));
    };
    let mine = &chunk(at, form).blocks[index];
    if mine.state.swap(FREE, AcqRel) == FREE {
        return Some(format!("a block of {} bytes at {block:#x} is given back twice: {}; now by {}", form.size, mine.history(), named(*by)));
    }
    mine.changes(FREE, by);
    None
}

static TAKE_WAS: AtomicUsize = AtomicUsize::new(0);
static GIVE_WAS: AtomicUsize = AtomicUsize::new(0);
static FOUND: AtomicU64 = AtomicU64::new(0);

/// How often blocks changed hands, counted by threads so that they do not wait for each other over it.
#[repr(align(64))]
struct Count(AtomicU64);
static HANDS: [Count; 64] = [const { Count(AtomicU64::new(0)) }; 64];

fn say(wrong: Option<String>) -> bool {
    // SAFETY: a plain question.
    let thread = unsafe { GetCurrentThreadId() };
    HANDS[thread as usize / 4 % HANDS.len()].0.fetch_add(1, Relaxed);
    let Some(wrong) = wrong else { return false };
    if FOUND.fetch_add(1, Relaxed) < REPORTS {
        tracing::error!("heap watch: thread {thread}: {wrong}");
    }
    true
}

extern "system" fn take(pool: usize) -> usize {
    // SAFETY: what stands in the place is the heaps' own function, as `detour` moved it.
    let was: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(TAKE_WAS.load(Relaxed)) };
    let block = was(pool);
    if block != 0 {
        // SAFETY: the pool's block, handed out just now.
        say(unsafe { taken(pool, block, &callers()) });
    }
    block
}

extern "system" fn give(pool: usize, block: usize) {
    // SAFETY: a block given to one of the heaps' pools.
    if say(unsafe { given(pool, block, &callers()) }) {
        // (It stays out of the list, which it would have broken.)
        return;
    }
    // SAFETY: as in `take`.
    let was: extern "system" fn(usize, usize) = unsafe { std::mem::transmute(GIVE_WAS.load(Relaxed)) };
    was(pool, block);
}

/// What is known of the small block an address lies in, for the report of a crash.
fn about(address: usize) -> Option<String> {
    let chunk = known(address & !(CHUNK - 1))?;
    let from = chunk.form.block(address & (CHUNK - 1)).map_or_else(|| (0..chunk.form.size).find_map(|back| chunk.form.block((address & (CHUNK - 1)).checked_sub(back)?)), Some)?;
    let block = &chunk.blocks[from];
    Some(format!("a block of {} bytes that {}: {}", chunk.form.size, block.whose(), block.history()))
}

pub(super) fn line() -> Option<String> {
    let hands = || HANDS.iter().map(|c| c.0.load(Relaxed)).sum::<u64>();
    (TAKE_WAS.load(Relaxed) != 0).then(|| format!("heap watch: blocks changed hands {} times, {} wrong", hands(), FOUND.load(Relaxed)))
}

/// Sets the trap if the tests ask for it.
///
/// # Safety
/// `base` is where the game's program is mapped, of the build this is for, and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if std::env::var("LARP_PC_HEAP_CHECK").is_ok_and(|value| value == "2") {
        now();
        // SAFETY: the two functions, by their first instructions, which `detour` compares.
        unsafe {
            larp_loader::detour(base + TAKE, &ENTRY, &[], take as *const () as usize, &TAKE_WAS).map_err(|e| format!("the heap watch: {e}"))?;
            larp_loader::detour(base + GIVE, &ENTRY, &[], give as *const () as usize, &GIVE_WAS).map_err(|e| format!("the heap watch: {e}"))?;
        }
        larp_loader::tell_about_memory(about);
        tracing::info!("heap watch: set; who takes and who gives back every small block is written down");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pool with one chunk, as the engine makes them.
    struct Pool {
        pool: Vec<u64>,
        chunk: usize,
        _memory: Vec<u64>,
    }

    impl Pool {
        fn new(size: u16, count: u16) -> Pool {
            let memory = vec![0u64; 2 * CHUNK / 8];
            let chunk = (memory.as_ptr() as usize).next_multiple_of(CHUNK);
            let mut pool = vec![0u64; 0xB8 / 8];
            pool[POOL_BLOCKS / 8] = u64::from(count) | u64::from(size) << 16;
            Pool { pool, chunk, _memory: memory }
        }

        fn at(&self) -> usize {
            self.pool.as_ptr() as usize
        }

        fn write(&self, place: usize, word: u64) {
            // SAFETY: inside the chunk's memory.
            unsafe { ((self.chunk + place) as *mut u64).write(word) };
        }

        fn take(&self, place: usize, by: u32) -> Option<String> {
            // SAFETY: a pool and a chunk of the test's.
            unsafe { taken(self.at(), self.chunk + place, &[by, 0, 0, 0, 0, 0, 0]) }
        }

        fn give(&self, place: usize, by: u32) -> Option<String> {
            // SAFETY: as above.
            unsafe { given(self.at(), self.chunk + place, &[by, 0, 0, 0, 0, 0, 0]) }
        }
    }

    #[test]
    fn blocks_begin_where_the_engine_lays_them() {
        // (What its function that divides a chunk computes: the first at the next multiple of the size's lowest bit behind the head.)
        for (size, first) in [(8, 0x30), (24, 0x30), (48, 0x30), (112, 0x30), (32, 0x40), (96, 0x40), (64, 0x40), (128, 0x80)] {
            let form = Form { size, count: 4 };
            assert_eq!(form.block(first), Some(0), "{size}");
            assert_eq!(form.block(first + 3 * size), Some(3));
            for place in [0, first - 8, first + 4, first + 4 * size] {
                assert_eq!(form.block(place), None, "{size} {place:#x}");
            }
        }
        assert_eq!(Form { size: 0, count: 0 }.block(0x40), None);
    }

    #[test]
    fn a_block_that_goes_from_hand_to_hand_is_right() {
        let pool = Pool::new(112, 100);
        pool.write(0x30, 0x30 + 112);
        assert_eq!(pool.take(0x30, 0x111), None);
        // (What its owner writes there is their own business.)
        pool.write(0x30, 0xDEAD_BEEF);
        assert_eq!(pool.give(0x30, 0x222), None);
        pool.write(0x30, 0);
        assert_eq!(pool.take(0x30, 0x333), None);
        let said = about(pool.chunk + 0x38).unwrap();
        assert!(said.contains("112 bytes that is somebody's: taken by +333; given back by +222"), "{said}");
        assert_eq!(about(pool.chunk + 0x10), None);
    }

    #[test]
    fn what_was_done_to_a_block_that_was_nobodys_is_told() {
        let pool = Pool::new(24, 600);
        assert_eq!(pool.take(0x30, 0x1), None);
        assert_eq!(pool.give(0x30, 0x2), None);
        pool.write(0x30, 0x829D8);
        let said = pool.take(0x30, 0x3).unwrap();
        assert!(said.contains("written to after it had been given back: taken by +1; given back by +2"), "{said}");
        assert!(said.contains("it holds 829d8 0 0; now taken by +3"), "{said}");

        // Somebody wrote behind the end of the block before it.
        assert_eq!(pool.take(0x48, 0x7), None);
        assert_eq!(pool.give(0x48, 0x8), None);
        pool.write(0x48, 0x1_0000_829D);
        assert!(pool.take(0x48, 0x9).unwrap().contains("; the one before it is somebody's: taken by +3; given back by +2;"));

        // The list ends although the head says there are more.
        assert_eq!(pool.give(0x30, 0x4), None);
        pool.write(0x30, 0);
        pool.write(0, 5 << 32);
        assert!(pool.take(0x30, 0x5).unwrap().contains("written to after"));
        // (And the pool gives the chunk's own beginning away next.)
        assert!(pool.take(0, 0x6).unwrap().contains("where no block of it begins"));
    }

    #[test]
    fn a_block_given_back_twice_or_handed_out_twice_is_told() {
        let pool = Pool::new(48, 300);
        assert_eq!(pool.take(0x60, 0xA), None);
        assert!(pool.take(0x60, 0xB).unwrap().contains("although somebody has it: taken by +a; given back by nobody we saw"));
        assert_eq!(pool.give(0x60, 0xC), None);
        let said = pool.give(0x60, OURS | 0xD).unwrap();
        assert!(said.contains("given back twice: taken by +b; given back by +c;") && said.ends_with("now by ours+d"), "{said}");
        assert!(pool.give(0x68, 0xE).unwrap().contains("where no block of the pool of 48 bytes begins"));
    }
}
