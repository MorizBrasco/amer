//! A frame of the loading screens that the engine would stop itself in, now and then (`int3` at +0x31F50, a few seconds after the start).
//!
//! The render thread draws the loading screens while other threads do the steps of the start, and nothing orders the two. Three of the steps come in
//! this order in every start:
//!
//! 1. the global constants get their first values: every group of them is marked as changed, for every thread (a word of marks for each);
//! 2. an object is made that the loading screens' frame updates as soon as it is there;
//! 3. about a second later the frame heaps are laid out. Until then they have no memory.
//!
//! The update binds a global table, and that takes memory for the constants from frame heap 1 if they are marked. The begin of every frame applies
//! what is marked and clears the marks, so a frame that began after step 1 asks for nothing. A frame that began before step 1 and comes to the update
//! after step 2 finds the marks, asks the heap that has nothing yet, and the engine breaks. The two steps are 0.15 ms apart, and a frame needs 0.1 ms
//! from its begin to there: it takes a frame that is held up at that point. On `prior-base` that were 2 of 243 starts on one PC (issue #94).
//!
//! So: when the heap has no memory yet and this thread's constants are marked, the engine's own function applies them first, as the begin of the next
//! frame would. In every other frame nothing is done. `LARP_LOADING_GUARD=0` leaves the engine as it is.
use std::sync::OnceLock;

use super::known;

/// What is read and called, as addresses in the running program.
#[derive(Clone, Copy)]
struct Places {
    /// How far frame heap 1 is filled (eight bytes): nought until it is laid out.
    heap: usize,
    /// The marks: a u32 for each slot. A thread's slot is its index byte and its flag byte together.
    marks: usize,
    /// The mark of the constants the update takes from the heap.
    marked: u32,
    /// In the thread's block: those two bytes, and its graphics context.
    index_at: usize,
    flag_at: usize,
    context_at: usize,
    /// The engine's functions: the one that applies what is marked, and the update.
    apply_marked: usize,
    update: usize,
}

static PLACES: OnceLock<Places> = OnceLock::new();

fn wanted(says: Option<&str>) -> bool {
    says.is_none_or(|s| s.trim() != "0")
}

impl Places {
    /// The context whose constants have to be applied first. None: this frame is like any other. (Without a context the update binds nothing.)
    ///
    /// # Safety
    /// The places are the running program's, and `block` is the calling thread's block of its data.
    unsafe fn at_risk(&self, block: usize) -> Option<u64> {
        // SAFETY: by contract.
        unsafe {
            if (self.heap as *const u64).read_volatile() != 0 {
                return None;
            }
            let byte = |at: usize| usize::from(((block + at) as *const u8).read());
            let slot = byte(self.index_at) + byte(self.flag_at);
            let marks = (self.marks as *const u32).add(slot).read_volatile();
            let context = ((block + self.context_at) as *const u64).read();
            (marks & self.marked != 0 && context != 0).then_some(context)
        }
    }

    /// # Safety
    /// See [`Self::at_risk`]; the object and `on` are what the engine gave.
    unsafe fn update(&self, block: usize, object: u64, on: u64) -> u64 {
        // SAFETY: by contract. (A thread without a block has no marks either.)
        let context = if block == 0 { None } else { unsafe { self.at_risk(block) } };
        if let Some(context) = context {
            // SAFETY: the engine's function, on the thread whose context it is, as the begin of its frame calls it.
            let apply: extern "system" fn(u64) = unsafe { std::mem::transmute(self.apply_marked) };
            apply(context);
            tracing::info!(
                "the engine: a frame of the loading screens began before the constants had their first values: they are applied first (it would have stopped at +0x31f50)"
            );
        }
        // SAFETY: the engine's function.
        let update: extern "system" fn(u64, u64) -> u64 = unsafe { std::mem::transmute(self.update) };
        update(object, on)
    }
}

/// In place of the loading screens' call of the update.
extern "system" fn updating(object: u64, on: u64) -> u64 {
    let places = PLACES.get().expect("set before the call was aimed here");
    // SAFETY: the running program's places, and what the engine gave.
    unsafe { places.update(super::thread_block(), object, on) }
}

/// After the recording threads have their tables ([`super::threads::recording_threads`]), which moves the marks.
///
/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static larp_game::hooks::Hooks) -> Result<(), String> {
    if !wanted(std::env::var("LARP_LOADING_GUARD").ok().as_deref()) {
        tracing::info!("the engine: LARP_LOADING_GUARD=0: a rare stop in the loading screens stays");
        return Ok(());
    }
    let f = known(hooks.loading_frame, "the loading screens' frame")?;
    let heaps = &known(hooks.heap_events.as_ref(), "the frame heaps")?.frame_heaps;
    let threads = known(hooks.subrender, "the recording threads")?;
    let to = i32::from_le_bytes([f.update.bytes[1], f.update.bytes[2], f.update.bytes[3], f.update.bytes[4]]);
    PLACES.get_or_init(|| Places {
        heap: base + heaps.state + size_of::<u64>(),
        marks: super::threads::marks_of_constants(threads, base),
        marked: f.marked,
        index_at: threads.index_at,
        flag_at: threads.flag_at,
        context_at: f.context_at,
        apply_marked: base + f.apply_marked,
        update: (base + f.update.rva + f.update.bytes.len()).wrapping_add_signed(to as isize),
    });
    // SAFETY: by contract; the bytes are compared, and `updating` has the update's signature.
    unsafe { larp_loader::call_site(base + f.update.rva, &f.update.bytes, updating as *const () as usize) }
        .map_err(|e| format!("the engine: the loading screens' frame at +{:#x}: {e}", f.update.rva))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAP_MARK: u32 = 8;
    const OTHER_MARKS: u32 = 0x1FFF & !HEAP_MARK;

    /// A game in small: one thread's TLS block, the marks
    /// of its six slots, frame heap 1's cursors, and what was called.
    struct Game {
        block: [u64; 4],
        marks: [u32; 6],
        heap: u64,
        slot: usize,
        called: Vec<&'static str>,
        stopped: bool,
    }

    /// As the game's: every mark of the thread is cleared.
    extern "system" fn apply_marked(context: u64) {
        // SAFETY: the tests' context is the game they made.
        let t = unsafe { &mut *(context as *mut Game) };
        t.called.push("apply");
        t.marks[t.slot] = 0;
    }

    /// As the game's: with the constants marked it asks the heap, and stops
    /// the game when the heap has no memory.
    extern "system" fn update(object: u64, on: u64) -> u64 {
        // SAFETY: the tests' object is the game they made.
        let t = unsafe { &mut *(object as *mut Game) };
        t.called.push("update");
        t.stopped |= t.marks[t.slot] & HEAP_MARK != 0 && t.heap == 0;
        on + 41
    }

    impl Game {
        /// A thread with these index and flag bytes, whose slot is their sum.
        fn new(index: u8, flag: u8) -> Box<Self> {
            let slot = usize::from(index) + usize::from(flag);
            let mut t = Box::new(Game { block: [0; 4], marks: [0; 6], heap: 0, slot, called: Vec::new(), stopped: false });
            t.block[0] = u64::from(index);
            t.block[1] = u64::from(flag);
            t.block[2] = &raw mut *t as u64;
            t
        }

        /// One frame's update, through the guard.
        fn frame(&mut self) -> u64 {
            let places = Places {
                heap: &raw const self.heap as usize,
                marks: self.marks.as_ptr() as usize,
                marked: HEAP_MARK,
                index_at: 0,
                flag_at: 8,
                context_at: 16,
                apply_marked: apply_marked as *const () as usize,
                update: update as *const () as usize,
            };
            let object = &raw mut *self as u64;
            // SAFETY: the places are this game's, its functions as above.
            unsafe { places.update(self.block.as_ptr() as usize, object, 1) }
        }
    }

    /// The start that stops the game: the constants changed under the
    /// frame, the object is there, the heaps are not laid out.
    #[test]
    fn a_frame_the_constants_changed_under_applies_them_first() {
        let mut t = Game::new(0, 0);
        t.marks = [HEAP_MARK | OTHER_MARKS; 6];
        assert_eq!(t.frame(), 42, "the update's own answer, for the game's own argument");
        assert_eq!(t.called, ["apply", "update"]);
        assert!(!t.stopped);
    }

    /// Every other start: the frame's begin has cleared the marks.
    #[test]
    fn a_frame_with_nothing_marked_is_the_engines_own() {
        let mut t = Game::new(0, 0);
        assert_eq!(t.frame(), 42);
        assert_eq!(t.called, ["update"]);
    }

    /// Marks that take no memory from the heap are left to the game.
    #[test]
    fn other_marks_are_left_alone() {
        let mut t = Game::new(0, 0);
        t.marks = [OTHER_MARKS; 6];
        t.frame();
        assert_eq!(t.called, ["update"]);
        assert_eq!(t.marks, [OTHER_MARKS; 6]);
    }

    /// A thread without a graphics context binds nothing: nothing to apply.
    #[test]
    fn without_a_context_nothing_is_applied() {
        let mut t = Game::new(0, 0);
        t.marks = [HEAP_MARK; 6];
        t.block[2] = 0;
        assert_eq!(t.frame(), 42);
        assert_eq!(t.called, ["update"]);
    }

    /// Once the heaps are laid out the bind gets its memory from there.
    #[test]
    fn after_the_layout_the_call_is_the_engines_own() {
        let mut t = Game::new(0, 0);
        t.marks = [HEAP_MARK; 6];
        t.heap = 0x120_0000 << 32;
        t.frame();
        assert_eq!(t.called, ["update"]);
        assert!(!t.stopped);
    }

    /// The marks are the thread's own: index byte plus flag byte.
    #[test]
    fn the_marks_are_those_of_the_threads_slot() {
        for (index, flag) in [(0, 0), (0, 1), (2, 1), (4, 1)] {
            let slot = usize::from(index + flag);
            let mut own = Game::new(index, flag);
            own.marks[slot] = HEAP_MARK;
            own.frame();
            assert_eq!(own.called, ["apply", "update"], "slot {slot}");
            assert!(!own.stopped);
            let mut others = Game::new(index, flag);
            others.marks = [HEAP_MARK; 6];
            others.marks[slot] = 0;
            others.frame();
            assert_eq!(others.called, ["update"], "slot {slot}, marks of the others");
        }
    }

    #[test]
    fn only_a_nought_turns_it_off() {
        for on in [None, Some(""), Some("1"), Some("off")] {
            assert!(wanted(on), "{on:?}");
        }
        assert!(!wanted(Some("0")) && !wanted(Some(" 0 ")));
    }
}
