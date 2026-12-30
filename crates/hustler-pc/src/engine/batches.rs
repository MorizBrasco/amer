//! Room for more batches of a frame's work than the console's version needs.
//!
//! Whoever cuts work into many jobs takes a note for the batch from a pool that is made once, at the start. The last of its jobs to end gives it
//! back. When there is none left the engine stops itself (+0x8F67E7). It has as many as a console needs, whose workers always have their processors.
//! On a PC that is busy with something else batches last longer, and a screen share alone has ended a game so.
//!
//! So the pool is made larger: the one place that asks how large it is to be gets a multiple of the engine's number. `LARP_JOBPOOL_SCALE=<2 to 64>`
//! says which, 4 without it; `0` or `1` leaves it as the engine has it. A note is 38.5 KB.
//!
//! (Found and first made in Lumice/warp-linux, by way of larp-zen3; in the earlier layer in `jobpool.rs`.)
use std::sync::atomic::{AtomicUsize, Ordering::*};

/// The call that asks how large the pool is to be, and the engine's function it is to: that knows it for all of its pools.
const ASKS: usize = 0x05AD_A160;
const CALL: [u8; 5] = [0xE8, 0xDB, 0x4D, 0x5F, 0xFF];
const SIZES: usize = 0x050C_EF40;
/// This pool's name there.
const POOL: u32 = 0x2B86_8553;
/// The size of a note.
const NOTE: u64 = 0x9660;

const USUAL: u32 = 4;
const MOST_TIMES: u32 = 64;
/// (154 MiB of them. The engine could number far more.)
const MOST: u32 = 4096;

type Sizes = extern "system" fn(usize, u32, u32, u32) -> u32;
static ENGINES: AtomicUsize = AtomicUsize::new(0);

/// How many times as large the player wants the pool; an error: that is no number.
fn times(text: Option<&str>) -> Result<u32, String> {
    let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) else { return Ok(USUAL) };
    if text.eq_ignore_ascii_case("off") {
        return Ok(1);
    }
    text.parse::<u32>().map(|n| n.clamp(1, MOST_TIMES)).map_err(|_| format!("LARP_JOBPOOL_SCALE={text} is no number from 0 to {MOST_TIMES}; it is {USUAL}"))
}

fn larger(notes: u32, times: u32) -> u32 {
    notes.saturating_mul(times).min(MOST).max(notes)
}

fn wanted() -> u32 {
    times(std::env::var("LARP_JOBPOOL_SCALE").ok().as_deref()).unwrap_or(USUAL)
}

/// In place of the engine's answer at that one call.
extern "system" fn size(table: usize, buckets: u32, pool: u32, usual: u32) -> u32 {
    // SAFETY: the engine's function, with its own arguments.
    let engine: Sizes = unsafe { std::mem::transmute(ENGINES.load(Acquire)) };
    let its = engine(table, buckets, pool, usual);
    if pool != POOL {
        return its;
    }
    let ours = larger(its, wanted());
    tracing::info!("the engine: room for {ours} batches of jobs at once instead of {its} ({:.1} MiB)", (u64::from(ours) * NOTE) as f64 / f64::from(1 << 20));
    ours
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    match times(std::env::var("LARP_JOBPOOL_SCALE").ok().as_deref()) {
        Ok(1) => return Ok(()),
        Ok(_) => {}
        Err(why) => tracing::warn!("{why}"),
    }
    ENGINES.store(base + SIZES, Release);
    // SAFETY: by contract; ours takes and gives what the engine's does.
    unsafe { larp_loader::call_site(base + ASKS, &CALL, size as *const () as usize) }.map_err(|e| format!("the engine: the room for batches at +{ASKS:#x}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_is_to_the_function_that_knows_the_sizes() {
        let far = i32::from_le_bytes(CALL[1..].try_into().unwrap());
        assert_eq!((ASKS + CALL.len()).wrapping_add_signed(far as isize), SIZES);
    }

    #[test]
    fn it_is_as_many_times_larger_as_the_player_says() {
        assert_eq!([None, Some(""), Some("2"), Some(" 64 "), Some("900")].map(times), [4, 4, 2, 64, 64].map(Ok));
        assert_eq!([Some("0"), Some("1"), Some("OFF")].map(times), [1; 3].map(Ok));
        assert!(times(Some("many")).is_err() && times(Some("-2")).is_err());
        // Never fewer than the engine wants, and no more than there is a use for.
        assert_eq!([larger(100, 4), larger(100, 1), larger(2000, 4), larger(5000, 4), larger(u32::MAX, 2)], [400, 100, 4096, 5000, u32::MAX]);
    }

    #[test]
    fn only_this_pool_becomes_larger() {
        extern "system" fn engine(table: usize, buckets: u32, _pool: u32, usual: u32) -> u32 {
            assert_eq!((table, buckets), (0x1234, 7));
            usual + 99
        }
        ENGINES.store(engine as *const () as usize, Release);
        assert_eq!(size(0x1234, 7, POOL ^ 1, 1), 100);
        assert_eq!(size(0x1234, 7, POOL, 1), larger(100, wanted()));
    }
}
