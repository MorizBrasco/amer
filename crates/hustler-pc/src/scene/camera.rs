//! A camera of the scene's own: the picture is taken from where the scene file
//! says, whatever the title's cameras do (they follow the player, turn by
//! themselves, and stand elsewhere in every run).
//!
//! Ported from PengVIn, GPL-3, crates/pengvin-loader/src/route/flight.rs (its
//! camera flight), cut to a camera that stands still.
//! 12-22. It is one of the title's script cameras, made and shown as its own
//! scripts do it, but for two things. The director makes them only while a
//! byte is 1 that is 0 once the world is up: ours is made behind that check
//! ([`make`]). And in every frame in which no script asks for a camera the
//! director stops showing them; no script knows of ours, so that one stop,
//! known by where it is called from, is left out while ours is up
//! ([`stop_showing`]).

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use super::natives::{Native, Natives};
use super::world::{cells, vector};

/// Where a picture is taken from: the place, how far up it looks, which way
/// (degrees; 0 is north, 90 west) and how much it sees (degrees, up and down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Pose {
    pub(super) at: [f32; 3],
    pub(super) pitch: f32,
    pub(super) heading: f32,
    pub(super) fov: f32,
}

/// `fn() -> director` of the script cameras.
const DIRECTOR: usize = 0x4ee_7630;
/// `fn(director, kind) -> camera`, -1 for none. Two pushes, the frame, the
/// check, and [`MAKE_BODY`] behind it.
const MAKE: usize = 0x5a7_34c0;
const MAKE_BODY: usize = MAKE + 0x0f;
/// `fn(director, camera)`; nothing happens for a camera it does not have.
const DESTROY: usize = 0x57f_3240;
/// `fn(director, milliseconds to blend, flag)`, both.
const SHOW: usize = 0x5b7_edc0;
const STOP: usize = 0x18e_dfa0;
/// Where the stop returns to that comes in every frame without a script's camera.
const EVERY_FRAME: usize = 0x18e_dde6;
/// The lock (it may be taken again by its holder) every native takes, and the
/// functions to enter and leave one.
const SCRIPTS: usize = 0xaad_44e0;
const ENTER: usize = 0x4b40;
const LEAVE: usize = 0x4d9_dab0;
/// In the director: 0 blending in, 1 shown, 2 blending out, 3 not shown.
const SHOWN: usize = 0x258;
/// The joaat hash of `DEFAULT_SCRIPTED_CAMERA`.
const KIND: u32 = 0x0192_86a9;

const STOP_HEAD: [u8; 12] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28];

/// What stands at the addresses, compared before anything is changed.
const SITES: [(&str, usize, &[u8]); 8] = [
    ("the director", DIRECTOR, &[0x48, 0x8b, 0x05, 0xb9, 0x76, 0xb1, 0x04, 0xc3]),
    (
        "making a camera",
        MAKE,
        &[
            0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x80, 0x3d, 0xcb, 0xc4, 0x10, 0x05, 0x01, 0x75, 0x66, 0x48, 0x89, 0xcf, 0x89, 0xd1, 0xba, 0x88, 0xce,
            0x12,
        ],
    ),
    ("destroying one", DESTROY, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30, 0x48, 0x89, 0xce, 0x89, 0xd1, 0xe8, 0x8f, 0x77, 0x34, 0xfc]),
    ("showing them", SHOW, &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x20, 0x85, 0xd2, 0x75, 0x15, 0xc7, 0x81, 0x58, 0x02]),
    ("stopping that", STOP, &STOP_HEAD),
    ("entering a lock", ENTER, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x8b, 0x69, 0x1c]),
    ("leaving it", LEAVE, &[0x48, 0x8b, 0x01, 0xff, 0x49, 0x10, 0x75, 0x2a, 0x49, 0xb8]),
    // `lea rdi, [the lock]` in SET_CAM_ACTIVE.
    ("the scripts' lock", 0x3cd_64af, &[0x48, 0x8d, 0x3d, 0x2a, 0xe0, 0xdf, 0x06]),
];

static BASE: OnceLock<usize> = OnceLock::new();
static STOP_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The director while our camera is up, else 0; how often it was stopped.
static KEPT: AtomicUsize = AtomicUsize::new(0);
static STOPS: AtomicU32 = AtomicU32::new(0);
static OURS: Mutex<Option<Ours>> = Mutex::new(None);
/// How often the title took the picture from the scene's camera, since the scene began.
static TAKEN: AtomicU32 = AtomicU32::new(0);

/// A picture from further off (metres) is not the scene's camera's; and it is only believed after so many ticks together, for a camera that has
/// just been made or put elsewhere shows a frame or two later.
const OFF_M: f32 = 10.0;
const OFF_TICKS: i32 = 4;
const LATE_TICKS: i32 = 10;

pub(super) fn times_taken() -> u32 {
    TAKEN.load(Ordering::Relaxed)
}

fn metres(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
}

/// Whether the title has taken the picture: the camera is gone, or what is shown has been from elsewhere for a while.
fn taken(off: &mut i32, there: bool, away: f32) -> bool {
    *off = if away > OFF_M { *off + 1 } else { 0 };
    !there || *off >= OFF_TICKS
}

struct Ours {
    base: usize,
    director: usize,
    camera: i32,
    /// How often it was shown again because something else had stopped it.
    again: u32,
    /// For how many ticks the picture has been from elsewhere (below 0: so many more are let pass, after a jump).
    off: i32,
    /// Where it was put last.
    at: [f32; 3],
}

/// The same prologue as [`MAKE`]'s, then on to `body`, which is behind its check.
///
/// # Safety
/// `body` is the code behind such a prologue, up to its epilogue.
#[unsafe(naked)]
unsafe extern "C" fn make(_director: usize, _kind: u32, _body: usize) -> i32 {
    core::arch::naked_asm!("push rsi", "push rdi", "sub rsp, 0x28", "jmp r8")
}

#[unsafe(naked)]
extern "C" fn stop_entry() {
    core::arch::naked_asm!("mov r9, [rsp]", "jmp {f}", f = sym stop_showing)
}

/// Whether a stop is the one left out: of our director, from the place that stops it in every frame.
fn left_out(kept: usize, director: usize, from: usize, base: usize) -> bool {
    kept != 0 && director == kept && from.wrapping_sub(base) == EVERY_FRAME
}

extern "C" fn stop_showing(director: usize, blend: u32, flag: u8, from: usize) {
    if left_out(KEPT.load(Ordering::Acquire), director, from, BASE.get().copied().unwrap_or(0)) {
        STOPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    // SAFETY: the function as it was, kept by the detour before it went in.
    let original: extern "C" fn(usize, u32, u8) = unsafe { std::mem::transmute(STOP_ORIGINAL.load(Ordering::Acquire)) };
    original(director, blend, flag);
}

/// The first of the sites that does not hold what it should.
fn other_code(image: impl Fn(usize, usize) -> Option<Vec<u8>>) -> Option<String> {
    SITES.iter().find_map(|&(what, at, want)| {
        let is = image(at, want.len());
        (is.as_deref() != Some(want)).then(|| format!("{what} (+{at:#x}) is {is:02x?}, not {want:02x?}"))
    })
}

/// Makes ready for [`show`]: compares the title's code at `base` (an image of `size` bytes) and takes over its stop. Call before the
/// title runs.
pub(super) fn install(base: usize, size: usize) -> Result<(), String> {
    // SAFETY: inside the mapped image.
    let image = |at: usize, len: usize| (at + len <= size).then(|| unsafe { std::slice::from_raw_parts((base + at) as *const u8, len) }.to_vec());
    if let Some(why) = other_code(image) {
        return Err(format!("the scene's camera: {why}"));
    }
    BASE.set(base).map_err(|_| "the scene's camera is there already")?;
    // SAFETY: whole instructions, compared above, that name nothing by place; no title code runs yet.
    unsafe { larp_loader::detour(base + STOP, &STOP_HEAD, &[], stop_entry as *const () as usize, &STOP_ORIGINAL) }
        .map_err(|e| format!("the scene's camera: title+{STOP:#x}: {e}"))
}

impl Ours {
    /// # Safety
    /// `at` is a function of the title's that takes these.
    unsafe fn on_or_off(&self, at: usize) {
        // SAFETY: by contract; the bytes were compared at install.
        let f: extern "C" fn(usize, u32, u8) = unsafe { std::mem::transmute(self.base + at) };
        f(self.director, 0, 1);
    }

    fn new(n: &Natives<'_>, pose: &Pose) -> Result<Ours, String> {
        let base = *BASE.get().ok_or("the scene's camera was not made ready")?;
        // SAFETY: compared at install, as all below.
        let director = unsafe { std::mem::transmute::<usize, extern "C" fn() -> usize>(base + DIRECTOR) }();
        if director < 0x1_0000 {
            return Err(format!("the title has no script cameras now ({director:#x})"));
        }
        // SAFETY: the live director, and the body behind the check it skips.
        let camera = locked(base, || unsafe { make(director, KIND, base + MAKE_BODY) });
        if camera < 0 {
            return Err("the title made no camera".into());
        }
        let ours = Ours { base, director, camera, again: 0, off: -LATE_TICKS, at: pose.at };
        ours.place(n, pose);
        n.call(Native::SetCamActive, &mut cells(&[camera as u32 as u64, 1]), 2, 0);
        STOPS.store(0, Ordering::Relaxed);
        KEPT.store(director, Ordering::Release);
        // SAFETY: as above.
        unsafe { ours.on_or_off(SHOW) };
        tracing::info!("scene: a camera of its own ({camera}): {pose:?}");
        Ok(ours)
    }

    /// Coordinates: the camera, a vector in two cells, a flag. Turn: the camera, a vector (pitch, roll, heading, in radians), the order
    /// of the turns, a flag.
    fn place(&self, n: &Natives<'_>, pose: &Pose) {
        let camera = u64::from(self.camera as u32);
        let at = vector(pose.at);
        n.call(Native::SetCamCoord, &mut cells(&[camera, at[0], at[1], 0]), 4, 0);
        let turn = vector([pose.pitch.to_radians(), 0.0, pose.heading.to_radians()]);
        n.call(Native::SetCamRot, &mut cells(&[camera, turn[0], turn[1], 2, 0]), 5, 0);
        n.call(Native::SetCamFov, &mut cells(&[camera, u64::from(pose.fov.to_bits())]), 2, 0);
    }
}

impl Ours {
    /// # Safety
    /// The camera is one this director made. (Nothing happens for one it does not have any more.)
    unsafe fn away(&self) {
        KEPT.store(0, Ordering::Release);
        // SAFETY: by contract; compared at install.
        unsafe {
            self.on_or_off(STOP);
            let destroy: extern "C" fn(usize, i32) = std::mem::transmute(self.base + DESTROY);
            locked(self.base, || destroy(self.director, self.camera));
        }
    }
}

fn locked<R>(base: usize, f: impl FnOnce() -> R) -> R {
    // SAFETY: both compared at install, and the instruction that names the lock.
    let [enter, leave] = [ENTER, LEAVE].map(|at| unsafe { std::mem::transmute::<usize, extern "C" fn(usize)>(base + at) });
    enter(base + SCRIPTS);
    let r = f();
    leave(base + SCRIPTS);
    r
}

/// Shows the picture from there. To be asked on every tick of the title's script thread.
pub(super) fn show(n: &Natives<'_>, pose: &Pose) -> Result<(), String> {
    let mut kept = OURS.lock().unwrap_or_else(PoisonError::into_inner);
    let ours = match &mut *kept {
        Some(o) => o,
        None => kept.insert(Ours::new(n, pose)?),
    };
    ours.place(n, pose);
    // SAFETY: a word of the live director.
    let state = unsafe { ((ours.director + SHOWN) as *const u32).read_volatile() };
    if state > 1 {
        ours.again += 1;
        if ours.again <= 3 {
            tracing::warn!("scene: the title stopped showing its camera (state {state}); shown again");
        }
        // SAFETY: as in `new`.
        unsafe { ours.on_or_off(SHOW) };
    }
    // The title does away with a camera now and then (with the hour, a script of its own that ends), says nothing, and shows the player's view.
    let there = n.call(Native::DoesCamExist, &mut cells(&[u64::from(ours.camera as u32)]), 1, 1).0[0] & 0xFF != 0;
    let r = n.call(Native::GetFinalRenderedCamCoord, &mut cells(&[]), 0, 2);
    let shown = [r.0[0] as u32, (r.0[0] >> 32) as u32, r.0[1] as u32].map(f32::from_bits);
    let away = metres(shown, pose.at);
    if metres(ours.at, pose.at) > OFF_M {
        ours.off = -LATE_TICKS;
    }
    ours.at = pose.at;
    if taken(&mut ours.off, there, away) {
        if there {
            // SAFETY: as in `end`.
            unsafe { ours.away() };
        }
        *kept = Some(Ours::new(n, pose)?);
        let times = TAKEN.fetch_add(1, Ordering::Relaxed) + 1;
        let how = if there { "showed something else" } else { "had done away with it" };
        tracing::warn!("scene: the title had taken the picture from the scene's camera ({how}, {away:.0} m off); given back, {times} time(s) now");
    }
    Ok(())
}

/// Hands the picture back to the title's cameras.
pub(super) fn end() {
    let Some(ours) = OURS.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
    // SAFETY: as in `new`; the camera is one this director made.
    unsafe { ours.away() };
    tracing::info!("scene: the title's cameras again; {} stops of ours left out, shown again {} times", STOPS.load(Ordering::Relaxed), ours.again);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_from_elsewhere_is_taken_back_after_a_few_ticks_and_a_camera_that_is_gone_at_once() {
        let mut off = 0;
        assert!(!taken(&mut off, true, 0.3) && taken(&mut off, false, 0.3));
        // One frame from elsewhere is none, and a picture that is right in between begins the count again.
        let mut off = 0;
        assert!((0..OFF_TICKS - 1).all(|_| !taken(&mut off, true, 4000.0)));
        assert!(!taken(&mut off, true, 0.3) && !taken(&mut off, true, 4000.0));
        let after = |mut off: i32| (0..100).position(|_| taken(&mut off, true, 4000.0));
        assert_eq!(after(0), Some(OFF_TICKS as usize - 1));
        // One that was just made, or put 4 km further, shows some frames later: that is no theft.
        assert_eq!(after(-LATE_TICKS), Some((LATE_TICKS + OFF_TICKS) as usize - 1));
    }

    #[test]
    fn only_the_stop_of_every_frame_is_left_out_and_only_while_ours_is_up() {
        let base = 0x7ff0_0000_0000;
        assert!(left_out(0x1234_0000, 0x1234_0000, base + EVERY_FRAME, base));
        assert!(!left_out(0, 0x1234_0000, base + EVERY_FRAME, base), "ours is not up");
        assert!(!left_out(0, 0, base + EVERY_FRAME, base));
        assert!(!left_out(0x1234_0000, 0x5678_0000, base + EVERY_FRAME, base), "another director's");
        assert!(!left_out(0x1234_0000, 0x1234_0000, base + EVERY_FRAME + 5, base), "a script's own stop");
    }

    #[test]
    fn other_code_is_told_by_its_first_difference() {
        let good = |at: usize, len: usize| SITES.iter().find(|s| s.1 == at).map(|s| s.2[..len].to_vec());
        assert_eq!(other_code(good), None);
        let one_off = |at: usize, len: usize| good(at, len).map(|mut b| { b[len - 1] ^= u8::from(at == SHOW); b });
        assert!(other_code(one_off).is_some_and(|e| e.contains("showing them")));
        assert!(other_code(|_, _| None).is_some_and(|e| e.contains("the director")));
        // The check that is skipped ends where the body begins; what the detour moves is whole.
        assert_eq!(MAKE_BODY - MAKE, 6 + 7 + 2);
        assert_eq!((SITES[4].2, STOP_HEAD[8..].to_vec()), (&STOP_HEAD[..], vec![0x48, 0x83, 0xec, 0x28]));
        assert_eq!(KIND, super::super::joaat("default_scripted_camera"));
    }

    /// The thunk builds the frame the body takes down.
    #[test]
    fn a_body_behind_the_check_runs_in_the_frame_it_expects() {
        #[unsafe(naked)]
        extern "C" fn whole() {
            core::arch::naked_asm!("push rsi", "push rdi", "sub rsp, 0x28", "lea eax, [rcx + rdx]", "add rsp, 0x28", "pop rdi", "pop rsi", "ret")
        }
        // (Two pushes of one byte and four of the frame: the body begins at the seventh.)
        // SAFETY: the code above.
        assert_eq!(unsafe { make(40, 2, whole as *const () as usize + 6) }, 42);
    }
}
