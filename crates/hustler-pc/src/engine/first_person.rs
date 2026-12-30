//! The engine's own view through the player's eyes, which none of its controls reaches: the setting `first_person`, or F7.
//!
//! Its camera is chosen anew every frame, and one of the choices is made when the mode of the view is 2. While the setting is on the mode is held at
//! 2 from right before that choice; when it goes off, the engine has the mode back that was there.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};

use larp_game::hooks::Hooks;

const THROUGH_THE_EYES: u32 = 2;

static ON: AtomicBool = AtomicBool::new(false);
/// The mode is held, and what the engine's was.
static HELD: AtomicBool = AtomicBool::new(false);
static ENGINES: AtomicU32 = AtomicU32::new(0);

/// The engine's choice of the camera; its function that says where the state of the view is; where in that the mode is.
static CHOICE: AtomicUsize = AtomicUsize::new(0);
static STATE: AtomicUsize = AtomicUsize::new(0);
static MODE_AT: AtomicUsize = AtomicUsize::new(0);

pub fn set(on: bool) {
    ON.store(on, Release);
}

pub fn on() -> bool {
    ON.load(Acquire)
}

/// # Safety
/// `mode` is the engine's mode of the view, on the thread that chooses the camera.
unsafe fn hold(mode: *mut u32) {
    // SAFETY: by contract.
    let now = unsafe { mode.read_unaligned() };
    let then = if on() {
        if now == THROUGH_THE_EYES {
            return;
        }
        if !HELD.swap(true, Relaxed) {
            ENGINES.store(now, Relaxed);
        }
        THROUGH_THE_EYES
    } else if HELD.swap(false, Relaxed) {
        ENGINES.load(Relaxed)
    } else {
        return;
    };
    // SAFETY: by contract.
    unsafe { mode.write_unaligned(then) };
}

extern "C" fn choosing() {
    // SAFETY: the engine's own function, without arguments, on the thread it is for; what it gives is alive or nothing.
    unsafe {
        let state = std::mem::transmute::<usize, extern "C" fn() -> usize>(STATE.load(Acquire))();
        if state != 0 {
            hold((state + MODE_AT.load(Acquire)) as *mut u32);
        }
    }
}

/// In place of the engine's choice, of whose arguments nothing is known: everything a caller may pass something in is kept.
#[unsafe(naked)]
extern "C" fn choice() {
    core::arch::naked_asm!(
        "pushfq",
        "push rax",
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "sub rsp, 0x88",
        "movups [rsp + 0x20], xmm0",
        "movups [rsp + 0x30], xmm1",
        "movups [rsp + 0x40], xmm2",
        "movups [rsp + 0x50], xmm3",
        "movups [rsp + 0x60], xmm4",
        "movups [rsp + 0x70], xmm5",
        "call {choosing}",
        "movups xmm0, [rsp + 0x20]",
        "movups xmm1, [rsp + 0x30]",
        "movups xmm2, [rsp + 0x40]",
        "movups xmm3, [rsp + 0x50]",
        "movups xmm4, [rsp + 0x60]",
        "movups xmm5, [rsp + 0x70]",
        "add rsp, 0x88",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "pop rax",
        "popfq",
        "jmp qword ptr [rip + {engines}]",
        choosing = sym choosing,
        engines = sym CHOICE,
    )
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    const WHAT: &str = "the choice of the camera";
    let p = super::known(hooks.first_person.as_ref(), WHAT)?;
    STATE.store(base + p.view_state, Release);
    MODE_AT.store(p.view_mode_at, Release);
    // SAFETY: by contract; the hook keeps the function's registers and stack.
    unsafe { super::before(base, &p.select, choice as *const () as usize, &CHOICE, WHAT) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_view_is_held_and_given_back() {
        let mut mode = 1u32;
        // SAFETY: a number of the test's.
        let mut choose = || unsafe {
            hold(&mut mode);
            mode
        };
        assert_eq!(choose(), 1);
        set(true);
        // (A second look does not take the 2 for the engine's.)
        assert_eq!([choose(), choose()], [2, 2]);
        set(false);
        assert_eq!([choose(), choose()], [1, 1]);
    }
}
