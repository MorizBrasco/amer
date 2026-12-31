// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Where a destination or marker goes that is set on the title's map.
//!
//! On the press the title asks the GPU what its 3D map shows under the cursor
//! (the request: `0x1422da890`, the cursor in pixels) and reads the answer two
//! frames later (`0x142a65a80`), which a console's GPU has written by then.
//! Here the answer is later: the buffer still holds that of a few presses
//! before, and the marker went there.
//!
//! So the place is worked out on the press, with the cast that the title makes
//! each frame for what the cursor is on (`0x142324f00`), and given as the
//! answer.
//!
//! The press's own map (its handler, caught as the press begins) gives the
//! camera, as the title takes it, so that every press is worked out, whatever
//! else follows the map and whoever handles the mouse and keyboard.
//! (From VK v0.9.2, GPL-3.0-or-later.)

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use larp_loader::callhook::{self, Regs};

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Vec4([f32; 4]);

/// The request's call in the map's input, and what it calls.
const ASK_SITE: usize = 0x232_4198;
const ASK_CALL: [u8; 5] = [0xe8, 0xf3, 0x66, 0xfb, 0xff];
const ASK: usize = 0x22d_a890;
/// The answer's call in the map's update, and what it calls.
const ANSWER_SITE: usize = 0x232_519e;
const ANSWER_CALL: [u8; 5] = [0xe8, 0x5d, 0x9a, 0x75, 0x00];
const ANSWER: usize = 0x2a7_ec00;
/// The map's press, which asks (its handler in `rcx`), and its first bytes.
const PRESS: usize = 0x232_4150;
const PRESS_ENTRY: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x50];
/// The map's camera from its handler's `+0x30`, as the press takes it.
const CAMERA_OF: usize = 0x232_4020;
const CAMERA_OF_ENTRY: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28];
/// The cast from the map's pixels to the world at a height.
const CAST: usize = 0x2a7_eb60;
const CAST_ENTRY: [u8; 8] = [0x48, 0x83, 0xec, 0x28, 0xc5, 0xf8, 0x28, 0xda];
/// In the map's camera: its viewport, and the height of the ground it is over.
const VIEWPORT: usize = 0x1c0;
const HEIGHT: usize = 0x308;

type Ask = extern "system" fn(usize, *const Vec4) -> u32;
type Answer = extern "system" fn(usize, *mut Vec4) -> u8;
type Cast = extern "system" fn(usize, *const Vec4, f32, *mut Vec4);
type CameraOf = extern "system" fn(usize) -> usize;

static BASE: AtomicUsize = AtomicUsize::new(0);
/// The viewport a place was last asked for, and the place.
static ASKED: Mutex<Option<(usize, Vec4)>> = Mutex::new(None);
/// Whether the press is caught, and so its own camera known.
static PRESS_CAUGHT: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The handler of the press under way on this thread, 0 for none.
    static PRESSING: Cell<usize> = const { Cell::new(0) };
}

/// Puts the fix in, whoever has the mouse and keyboard: it needs none of the
/// look's or the map's other hooks. Says in the log if it cannot be there.
///
/// # Safety
/// The title's image is mapped at `base`, and none of its code runs yet.
pub(super) unsafe fn install(base: usize) {
    // SAFETY: the caller's promise.
    match unsafe { hook(base) } {
        Ok(()) => tracing::info!("map: a marker goes where the cursor is"),
        Err(e) => tracing::warn!("map: a marker may go where an earlier one was set ({e})"),
    }
}

/// Puts both calls through here. Checks the code first.
///
/// # Safety
/// As [`install`].
unsafe fn hook(base: usize) -> Result<(), String> {
    // SAFETY: the caller's; mapped code, and the calls are compared first.
    unsafe {
        if std::slice::from_raw_parts((base + CAST) as *const u8, CAST_ENTRY.len()) != CAST_ENTRY
            || std::slice::from_raw_parts((base + ANSWER_SITE) as *const u8, 5) != ANSWER_CALL
        {
            return Err("not the code expected".into());
        }
        BASE.store(base, Ordering::Release);
        larp_loader::call_site(base + ASK_SITE, &ASK_CALL, ask as *const () as usize).map_err(|e| e.to_string())?;
        larp_loader::call_site(base + ANSWER_SITE, &ANSWER_CALL, answer as *const () as usize)
            .map_err(|e| e.to_string())?;
        // Without it the camera is the one the map hooks follow, if they are in.
        let camera_of = std::slice::from_raw_parts((base + CAMERA_OF) as *const u8, CAMERA_OF_ENTRY.len());
        if camera_of != CAMERA_OF_ENTRY {
            tracing::warn!("map: the press's camera is not the code expected; the marker fix uses the map hooks' camera");
        } else if let Err(e) = callhook::hook_entry(base + PRESS, &PRESS_ENTRY, pressed) {
            tracing::warn!("map: the press is not caught ({e}); the marker fix uses the map hooks' camera");
        } else {
            PRESS_CAUGHT.store(true, Ordering::Release);
        }
        Ok(())
    }
}

/// The press begins: its handler, for [`ask`] within it.
unsafe extern "C" fn pressed(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let handler = unsafe { (*regs).rcx } as usize;
    PRESSING.set(handler);
}

/// The camera that `viewport` is of: the press's own, as the title takes it,
/// else the one the map hooks follow.
///
/// # Safety
/// On the press's thread, within the press.
unsafe fn camera_for(base: usize, viewport: usize) -> Option<usize> {
    let of = |camera: usize| {
        // SAFETY: a camera of the title's, whose viewport it holds there.
        (camera != 0 && unsafe { *((camera + VIEWPORT) as *const usize) } == viewport).then_some(camera)
    };
    let handler = PRESSING.take();
    let own = (PRESS_CAUGHT.load(Ordering::Acquire) && handler != 0).then(|| {
        // SAFETY: the press's handler, live while it runs; the title's own
        // call, as the press made it just before.
        unsafe {
            let camera_of: CameraOf = std::mem::transmute(base + CAMERA_OF);
            camera_of(*((handler + 0x30) as *const usize))
        }
    });
    own.and_then(of).or_else(|| of(crate::mouselook::live_map_camera()))
}

extern "system" fn ask(viewport: usize, cursor: *const Vec4) -> u32 {
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: the title's own call; and its cast, with this call's viewport and
    // cursor, and the height its open map's camera has.
    let (id, at) = unsafe {
        let ask: Ask = std::mem::transmute(base + ASK);
        let id = ask(viewport, cursor);
        let camera = if viewport == 0 { None } else { camera_for(base, viewport) };
        let at = camera.map(|camera| {
            let cast: Cast = std::mem::transmute(base + CAST);
            let mut at = Vec4([f32::NAN; 4]);
            cast(viewport, cursor, *((camera + HEIGHT) as *const f32), &mut at);
            at
        });
        (id, at.filter(usable))
    };
    tracing::info!(at = ?at.map(|v| v.0), "map: a place is asked for under the cursor (none: the title's own answer is used)");
    *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = at.map(|at| (viewport, at));
    id
}

extern "system" fn answer(viewport: usize, out: *mut Vec4) -> u8 {
    let asked = ASKED.lock().unwrap_or_else(|e| e.into_inner()).take_if(|(of, _)| *of == viewport);
    match asked {
        Some((_, at)) => {
            // SAFETY: the title's own slot for the answer.
            unsafe { *out = at };
            1
        }
        None => {
            // SAFETY: the title's own call.
            let answer: Answer = unsafe { std::mem::transmute(BASE.load(Ordering::Acquire) + ANSWER) };
            answer(viewport, out)
        }
    }
}

/// A place on the map: finite, and not the cast's nothing.
fn usable(at: &Vec4) -> bool {
    at.0[..3].iter().all(|v| v.is_finite() && v.abs() < 50_000.0) && at.0[..2] != [0.0; 2]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_calls_go_to_the_functions_named() {
        for (site, call, to) in [(ASK_SITE, ASK_CALL, ASK), (ANSWER_SITE, ANSWER_CALL, ANSWER)] {
            let by = i32::from_le_bytes(call[1..].try_into().unwrap());
            assert_eq!((site + 5).wrapping_add_signed(by as isize), to);
        }
    }

    #[test]
    fn the_press_that_asks_is_the_one_caught() {
        // The ask's call is in the press, past the bytes its hook takes.
        assert!(PRESS + PRESS_ENTRY.len() <= ASK_SITE && ASK_SITE < PRESS + 0x73);
        // Its camera before it, from the call the press makes at `+0x1c`.
        let by = i32::from_le_bytes([0xaf, 0xfe, 0xff, 0xff]);
        assert_eq!((PRESS + 0x1c + 5).wrapping_add_signed(by as isize), CAMERA_OF);
        // Nothing caught on this thread, no map hooks: no camera.
        assert_eq!(unsafe { camera_for(0, 1) }, None);
    }

    #[test]
    fn the_answer_is_the_place_of_the_press() {
        let place = Vec4([-2878.0, 2367.0, 6.0, 0.0]);
        *ASKED.lock().unwrap() = Some((7, place));
        let mut out = Vec4::default();
        assert_eq!((answer(7, &mut out), out), (1, place));
        // Given once: the next answer is the next press's.
        assert_eq!(*ASKED.lock().unwrap(), None);
    }

    #[test]
    fn only_a_place_is_used() {
        assert!(usable(&Vec4([-2878.0, 2367.0, 6.0, 0.0])));
        assert!(!usable(&Vec4([f32::NAN; 4])) && !usable(&Vec4::default()) && !usable(&Vec4([1e9, 0.0, 0.0, 0.0])));
    }
}
