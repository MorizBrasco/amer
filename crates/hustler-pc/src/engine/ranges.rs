//! A race in the engine's allocator of ranges (it gives out the places of its lights' and shadows' data): the function that makes a slot as large as it
//! must be reads and changes the lists without the lock its four helpers take, and it takes the mark for "no next one" for a free piece.
//!
//! (Found by others and fixed in the open: larpcity/larp #709 by deebsy, after lobomfz/VIctory-xmem #466 by vMohammad24, GPL-3.0-or-later.)
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering::Acquire};

use larp_game::hooks::Hooks;

type Ensure = unsafe extern "system" fn(usize, u32, usize) -> usize;
type Lock = unsafe extern "system" fn(usize);

struct Locked {
    object: usize,
    lock: Lock,
    unlock: Lock,
}

static LOCKED: OnceLock<Locked> = OnceLock::new();
static ENSURE: AtomicUsize = AtomicUsize::new(0);

impl Locked {
    /// (The lock counts its owner, so the helpers may take it again inside.)
    ///
    /// # Safety
    /// `ensure` is the engine's function with its own arguments, and the lock is the one it should have taken.
    unsafe fn ensure(&self, ensure: Ensure, this: usize, size: u32, slot: usize) -> usize {
        // SAFETY: by contract.
        unsafe {
            (self.lock)(self.object);
            let answer = ensure(this, size, slot);
            (self.unlock)(self.object);
            answer
        }
    }
}

unsafe extern "system" fn ensure(this: usize, size: u32, slot: usize) -> usize {
    let locked = LOCKED.get().expect("set before this stands in its place");
    // SAFETY: the function whose place this took, and its caller's arguments.
    unsafe { locked.ensure(std::mem::transmute::<usize, Ensure>(ENSURE.load(Acquire)), this, size, slot) }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    const WHAT: &str = "the allocator of ranges";
    let r = super::known(hooks.range_allocator, WHAT)?;
    for f in [&r.lock, &r.unlock] {
        // SAFETY: in the program's code, by contract.
        if unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry {
            return Err(format!("the engine: {WHAT}: its lock at +{:#x} is another", f.rva));
        }
    }
    // SAFETY: the two functions just compared.
    let [lock, unlock] = [&r.lock, &r.unlock].map(|f| unsafe { std::mem::transmute::<usize, Lock>(base + f.rva) });
    LOCKED.set(Locked { object: base + r.lock_object, lock, unlock }).map_err(|_| format!("the engine: {WHAT} is changed already"))?;
    // SAFETY: by contract.
    unsafe {
        super::before(base, &r.slot_ensure, ensure as *const () as usize, &ENSURE, WHAT)?;
        super::change(base, r.is_free_node_head.rva, r.is_free_node_head.old, r.is_free_node_head.new, WHAT)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn the_lock_is_held_over_the_whole_function() {
        static SEEN: Mutex<Vec<(&str, usize)>> = Mutex::new(Vec::new());
        unsafe extern "system" fn lock(object: usize) {
            SEEN.lock().unwrap().push(("lock", object));
        }
        unsafe extern "system" fn unlock(object: usize) {
            SEEN.lock().unwrap().push(("unlock", object));
        }
        unsafe extern "system" fn ensure(this: usize, size: u32, slot: usize) -> usize {
            SEEN.lock().unwrap().push(("ensure", this + size as usize + slot));
            7
        }
        // SAFETY: functions of the test's.
        let answer = unsafe { Locked { object: 0x42, lock, unlock }.ensure(ensure, 100, 20, 3) };
        assert_eq!((answer, &*SEEN.lock().unwrap()), (7, &vec![("lock", 0x42), ("ensure", 123), ("unlock", 0x42)]));
    }
}
