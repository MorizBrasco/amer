// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Darner / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! More room for the engine's jobs.
//!
//! A job is written down in a pool of 448 places before it goes into a queue, and has its place until it is done. Who finds none free looks again, 10,000
//! times in about a second, and then the engine stops itself, at +0x54a19. While something large is loaded, the workers make models and each starts jobs of
//! its own on the way.
//!
//! The pool has four times the places now (capped below the 2,048-job queue size). Most jobs somebody waits for take a place in a second pool as well, where
//! the engine stops itself at once if none is free (+0x54d4e): that one has four times as many, too. Both numbers are read from the engine's pool list first.
//! Opt out with `LARP_JOB_ROOM=0`.
//!
//! Adapted from Darner (`v2026.12.30.01`, commit `284e2daf`, GPL-3.0-or-later).

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};

/// Where the engine asks its list of pools how many places the jobs have, and how many what is waited for.
const JOBS_AT: usize = 0x05B7_B100;
const JOBS_ASKS: [u8; 5] = [0xE8, 0x3B, 0x3E, 0x55, 0xFF];
const WAITED_AT: usize = 0x05B7_B080;
const WAITED_ASKS: [u8; 5] = [0xE8, 0xBB, 0x3E, 0x55, 0xFF];
/// The look into that list: the list, its length, the pool's name as a number, what is said if it is not there.
const LIST: usize = 0x050C_EF40;
type Places = unsafe extern "system" fn(*const usize, u32, u32, u32) -> u32;

/// As many times the places.
const TIMES: u32 = 4;
/// Never more jobs than a queue holds, with some to spare.
const QUEUE: u32 = 2000;
/// A handle has 17 bits for the place; the last two numbers mean something else.
const HANDLE: u32 = 0x1_FFFE;

/// Where the engine has the pools' addresses.
const JOBS: usize = 0x0764_A8F0;
const WAITED: usize = 0x098F_14E8;

static BASE: AtomicUsize = AtomicUsize::new(0);
/// The most of each seen in use at the start of a frame.
static MOST: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// How many places a pool gets that would have `own`. Never fewer.
fn room(own: u32, most: u32) -> u32 {
    own.saturating_mul(TIMES).min(most).max(own)
}

unsafe extern "system" fn jobs(list: *const usize, length: u32, name: u32, without: u32) -> u32 {
    // SAFETY: the engine's own function, with what it was called with.
    room(unsafe { ask(list, length, name, without) }, QUEUE)
}

unsafe extern "system" fn waited(list: *const usize, length: u32, name: u32, without: u32) -> u32 {
    // SAFETY: as above.
    room(unsafe { ask(list, length, name, without) }, HANDLE - 1)
}

unsafe fn ask(list: *const usize, length: u32, name: u32, without: u32) -> u32 {
    // SAFETY: `install` stored the base before the engine could call; the function there has this signature.
    unsafe { std::mem::transmute::<usize, Places>(BASE.load(Acquire) + LIST)(list, length, name, without) }
}

/// Once a frame.
pub(crate) fn look() {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return;
    }
    for (pool, most) in [JOBS, WAITED].into_iter().zip(&MOST) {
        // SAFETY: the base `install` was given.
        if let Some((used, _)) = unsafe { super::object_room::used(base, pool) } {
            most.fetch_max(used, Relaxed);
        }
    }
}

/// How full they are, for the log.
pub(crate) fn line() -> Option<String> {
    let base = BASE.load(Relaxed);
    if base == 0 {
        return None;
    }
    // SAFETY: the base `install` was given.
    let [jobs, waited] = [JOBS, WAITED].map(|pool| unsafe { super::object_room::used(base, pool) });
    let ((now, of), (held, room)) = (jobs?, waited?);
    let [most, held_most] = [&MOST[0], &MOST[1]].map(|m| m.load(Relaxed));
    Some(format!(
        "the engine's jobs written down: {now} of {of}, at most {} when a frame began; waited for: {held} of {room}, at most {}",
        most.max(now),
        held_most.max(held)
    ))
}

/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if !super::enabled("LARP_JOB_ROOM") {
        tracing::info!("the engine: room for its jobs: disabled via LARP_JOB_ROOM=0");
        return Ok(());
    }
    BASE.store(base, Release);
    // (What is waited for first: more jobs with no more of those would only end the game elsewhere.)
    for (at, asks, ours) in [(WAITED_AT, &WAITED_ASKS, waited as *const () as usize), (JOBS_AT, &JOBS_ASKS, jobs as *const () as usize)] {
        // SAFETY: by contract; the bytes are compared, and ours take and give what the engine's does.
        match unsafe { larp_loader::call_site(base + at, asks, ours) } {
            // (A mod's own change stays, as with the other pools. Without the one for what is waited for the jobs keep their number.)
            Err(larp_loader::DetourError::OtherCode(_)) => {
                tracing::warn!("the engine: room for its jobs: something, a mod perhaps, has changed the place at +{at:#x} before us; that stays, ours is left out");
                return Ok(());
            }
            done => done.map_err(|e| format!("the engine: room for its jobs at +{at:#x}: {e}"))?,
        }
    }
    tracing::info!("the engine: room for its jobs: in place (4x pool cap, LARP_JOB_ROOM=0 disables)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pool_gets_more_places_and_never_fewer() {
        assert_eq!(room(448, QUEUE), 1792);
        // More jobs than a queue holds would write over those that wait in it.
        assert_eq!(room(900, QUEUE), 2000);
        const { assert!(QUEUE < 2048) };
        // What the engine wants stays, also where that is more.
        assert_eq!(room(3000, QUEUE), 3000);
        assert_eq!(room(0, QUEUE), 0);
        // Both call sites point directly to `LIST` (`0x050C_EF40`).
        for (at, bytes) in [(JOBS_AT, JOBS_ASKS), (WAITED_AT, WAITED_ASKS)] {
            assert_eq!(bytes[0], 0xE8);
            let rel = i32::from_le_bytes(bytes[1..].try_into().unwrap());
            assert_eq!((at + 5).wrapping_add_signed(rel as isize), LIST);
        }
    }
}
