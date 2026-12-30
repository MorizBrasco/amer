//! A race of the engine's in the tables of views that many threads share: each frame the first thread that binds one writes it anew, but nothing keeps
//! a second one from writing it too, while a third one already records draws with it. Here one thread writes and the others wait for it.
//!
//! (On the console the card reads such a table when it draws, long after the last of them was done. Ours takes what is in it when a draw is recorded.)
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, PoisonError};

use larp_game::hooks::Hooks;

type Bind = extern "system" fn(u64, u64) -> u64;

/// The two functions that bind such a table, for drawing and for computing.
static BINDS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
/// The engine's byte per table that says that it is written, and how many tables there are.
static WRITTEN: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
/// One for each table (the engine has 62): who waits for one table does not wait for whoever writes another. (While a table is written others are bound
/// that it is made of, and written first if need be. None is made of itself, not even by a detour, or the engine would never come to an end: so
/// nobody waits in a circle.)
static ONE: [Mutex<()>; TABLES] = [const { Mutex::new(()) }; TABLES];
const TABLES: usize = 64;
/// Tables bound before they were written, and how many of those another thread was writing.
static COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

thread_local! {
    /// The tables this thread is writing, a bit for each.
    static WRITING: Cell<u64> = const { Cell::new(0) };
}

fn bind<const N: usize>(context: u64, table: u64) -> u64 {
    // SAFETY: the function whose place this took.
    let bind: Bind = unsafe { std::mem::transmute(BINDS[N].load(Acquire)) };
    let at = table as u32 as usize;
    let written = at < WRITTEN[1].load(Relaxed)
        // SAFETY: the engine's array, which has a byte for it.
        && unsafe { ((WRITTEN[0].load(Relaxed) + at) as *const u8).read_volatile() } & 1 != 0;
    let (one, writing) = (at.min(TABLES - 1), WRITING.get());
    // (The byte is set after the last entry: such a table needs no lock.)
    if written || writing >> one & 1 != 0 {
        return bind(context, table);
    }
    let _one = ONE[one].try_lock().or_else(|_| {
        COUNTS[1].fetch_add(1, Relaxed);
        ONE[one].lock()
    });
    let _one = _one.unwrap_or_else(PoisonError::into_inner);
    COUNTS[0].fetch_add(1, Relaxed);
    WRITING.set(writing | 1 << one);
    let answer = bind(context, table);
    WRITING.set(writing);
    answer
}

extern "system" fn bind_to_draw(context: u64, table: u64) -> u64 {
    bind::<0>(context, table)
}

extern "system" fn bind_to_compute(context: u64, table: u64) -> u64 {
    bind::<1>(context, table)
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    const WHAT: &str = "the shared tables";
    let t = super::known(hooks.global_tables, WHAT)?;
    if t.blocks > TABLES {
        return Err(format!("{WHAT}: {} of them", t.blocks));
    }
    WRITTEN[0].store(base + t.written, Relaxed);
    WRITTEN[1].store(t.blocks, Relaxed);
    for (n, ours) in [bind_to_draw as *const () as usize, bind_to_compute as *const () as usize].into_iter().enumerate() {
        // SAFETY: by contract.
        unsafe { super::before(base, &t.binds[n], ours, &BINDS[n], WHAT) }?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU8, AtomicU32};
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_table_is_written_by_one_thread_and_read_by_the_others_after_it() {
        static FLAGS: [AtomicU8; 4] = [const { AtomicU8::new(0) }; 4];
        /// Of each table: how often it was written, and who is at it.
        static WRITERS: [[AtomicU32; 2]; 4] = [const { [const { AtomicU32::new(0) }; 2] }; 4];
        /// Threads that write now, and the most there were at a time.
        static AT_A_TIME: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
        extern "system" fn engine(_: u64, table: u64) -> u64 {
            let (flag, [times, now]) = (&FLAGS[table as usize], &WRITERS[table as usize]);
            if flag.load(Acquire) & 1 == 0 {
                times.fetch_add(1, Relaxed);
                assert_eq!(now.fetch_add(1, AcqRel), 0, "two threads write");
                AT_A_TIME[1].fetch_max(AT_A_TIME[0].fetch_add(1, AcqRel) + 1, AcqRel);
                std::thread::sleep(Duration::from_millis(20));
                // Writing one binds others: 0 is made of 1 and 2, and 1 of 2.
                (table + 1..3).for_each(|other| assert_eq!(bind_to_compute(0, other), other));
                AT_A_TIME[0].fetch_sub(1, AcqRel);
                now.fetch_sub(1, AcqRel);
                flag.store(1, Release);
            }
            table
        }
        BINDS.iter().for_each(|b| b.store(engine as *const () as usize, Release));
        WRITTEN[0].store(FLAGS.as_ptr() as usize, Relaxed);
        WRITTEN[1].store(4, Relaxed);
        std::thread::scope(|s| {
            for n in 0..12 {
                s.spawn(move || {
                    let table = n % 4;
                    assert_eq!(if n % 3 == 0 { bind_to_draw(0, table) } else { bind_to_compute(0, table) }, table);
                    assert_eq!(FLAGS[table as usize].load(Acquire), 1, "it came back before the table was whole");
                });
            }
        });
        assert_eq!(WRITERS.each_ref().map(|w| w[0].load(Relaxed)), [1; 4]);
        assert!(AT_A_TIME[1].load(Relaxed) >= 2, "one after the other");
        assert!(COUNTS[0].load(Relaxed) >= 4 && WRITING.get() == 0);
    }
}
