// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The end of the game (docs/PC_SYSTEM.md, "The end").
//!
//! The player closes the window, the game ends itself or begins anew, or something in it breaks. In each case what it wants kept has to be on
//! disk and what the gamepads do has to stop; then the process goes at once, with all of its threads as they are: nothing of theirs is
//! taken down, for they run until the last moment.
use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessId, TerminateProcess, WaitForSingleObject};

use super::imports::Ours;
use super::tasks::lock;
use super::{saves, text};

/// How long the engine may take to put itself aside, and how long the saves may. (They wait for others: [`super::patience`].)
const ASIDE: Duration = Duration::from_secs(1);
const SAVES: Duration = Duration::from_secs(8);

pub(super) fn imports() -> Vec<Ours> {
    const NOTICES: [&str; 2] = ["api-ms-win-core-psm-appnotify-l1-1-0.dll", "api-ms-win-core-psm-appnotify-l1-1-1.dll"];
    const RUNTIME: &str = "api-ms-win-crt-runtime-l1-1-0.dll";
    const DEBUG: &str = "api-ms-win-core-debug-l1-1-0.dll";
    vec![
        (NOTICES[0], "RegisterAppStateChangeNotification", when_put_aside as *const () as usize),
        (NOTICES[0], "UnregisterAppStateChangeNotification", no_longer as *const () as usize),
        (NOTICES[1], "RegisterAppConstrainedChangeNotification", never as *const () as usize),
        (NOTICES[1], "UnregisterAppConstrainedChangeNotification", no_longer as *const () as usize),
        (RUNTIME, "exit", leave as *const () as usize),
        (RUNTIME, "abort", given_up as *const () as usize),
        (RUNTIME, "terminate", given_up as *const () as usize),
        ("api-ms-win-core-processthreads-l1-1-0.dll", "TerminateProcess", terminate as *const () as usize),
        ("api-ms-win-core-errorhandling-l1-1-0.dll", "SetUnhandledExceptionFilter", filter as *const () as usize),
        (DEBUG, "OutputDebugStringA", said as *const () as usize),
    ]
}

/// Where the engine writes to address nought on purpose, to end itself: when it has made no progress for half a minute ([`super::window`]).
/// (The third is what its watch over the renderer does.)
const STOOD_STILL: [usize; 3] = [0x221_5C35, 0x221_5DA9, 0x23C_F683];

/// Ours has its say when the game ends without being asked.
pub(super) fn install() {
    larp_loader::before_a_crash_ends_it(crashed);
}

/// The process is about to end, for the code at `at` crashed. What was handed in to be saved still goes to disk, and nothing goes on shaking.
fn crashed(at: usize) {
    // (The thread that ends the game only looks at the clock. What the others wait for is what one wants to know.)
    if STOOD_STILL.contains(&at.wrapping_sub(super::base())) {
        tracing::error!("the game has stood still for half a minute and ends itself; this is where its threads are:");
        for what in [crate::engine::order::standing(), crate::render::standing()].into_iter().flatten() {
            tracing::error!("{what}");
        }
        larp_loader::dump_stacks();
    }
    within(Duration::from_secs(4), last_things);
}

/// Has a thread of its own do it, and waits so long for that at the most: whoever crashed may hold what it needs. Whether it was done.
fn within(time: Duration, f: impl FnOnce() + Send + 'static) -> bool {
    let (done, ready) = mpsc::channel();
    let f = move || {
        f();
        let _ = done.send(());
    };
    std::thread::Builder::new().name("pc-end".into()).spawn(f).is_ok() && ready.recv_timeout(time).is_ok()
}

/// What else is to stop at the end: gamepads that shake.
static STOPS: OnceLock<fn()> = OnceLock::new();
pub(super) fn stops(stop: fn()) {
    let _ = STOPS.set(stop);
}

// ---- The engine's side -------------------------------------------------------------------------------------------------------------------

/// The engine's routine for the console's notice that a game is put aside (1) or goes on (0).
type Routine = extern "system" fn(aside: u8, context: usize);
static ROUTINES: Mutex<Vec<(u64, Routine, usize)>> = Mutex::new(Vec::new());
static NUMBER: AtomicU64 = AtomicU64::new(1);

extern "system" fn when_put_aside(routine: Option<Routine>, context: usize, out: *mut u64) -> u32 {
    const REFUSED: u32 = 87;
    let (Some(routine), false) = (routine, out.is_null()) else { return REFUSED };
    let number = NUMBER.fetch_add(1, Relaxed);
    lock(&ROUTINES).push((number, routine, context));
    // SAFETY: the engine's place for it.
    unsafe { out.write(number) };
    0
}

/// (A PC takes nothing away from a game that is not in front.)
extern "system" fn never(_: usize, _: usize, out: *mut u64) -> u32 {
    if !out.is_null() {
        // SAFETY: as above.
        unsafe { out.write(NUMBER.fetch_add(1, Relaxed)) };
    }
    0
}

extern "system" fn no_longer(number: u64) {
    lock(&ROUTINES).retain(|routine| routine.0 != number);
}

// ---- The end -----------------------------------------------------------------------------------------------------------------------------

/// Ends the game: it is told, its saves go to disk, and the process ends. Returns at once; a second wish changes nothing.
pub fn end(why: &str) {
    end_then(why, || {});
}

/// The same, and `then` right before the process is gone.
fn end_then(why: &str, then: impl FnOnce() + Send + 'static) {
    static ENDS: AtomicBool = AtomicBool::new(false);
    if ENDS.swap(true, AcqRel) {
        return;
    }
    tracing::info!("the game ends: {why}");
    // (Not on the thread that asks: the engine may wait for that one while it puts itself aside.)
    let end = move || {
        let routines = lock(&ROUTINES).clone();
        let (done, ready) = mpsc::channel();
        let told = move || {
            for (_, routine, context) in routines {
                routine(1, context);
            }
            let _ = done.send(());
        };
        if std::thread::Builder::new().name("pc-aside".into()).spawn(told).is_ok() && ready.recv_timeout(ASIDE).is_err() {
            tracing::info!("the engine did not put itself aside in time");
        }
        last_things();
        then();
        gone(0);
    };
    if std::thread::Builder::new().name("pc-end".into()).spawn(end).is_err() {
        gone(1);
    }
}

#[allow(unexpected_cfgs)]
fn last_things() {
    if !saves::settle(SAVES) {
        tracing::warn!("saves: not everything handed in is on disk yet, and the game ends");
    }
    if let Some(stop) = STOPS.get() {
        stop();
    }
    #[cfg(pgo_gen)]
    {
        unsafe extern "C" {
            fn __llvm_profile_write_file() -> i32;
        }
        // SAFETY: linked by `-Cprofile-generate`; flushes `.profraw` before `TerminateProcess` skips CRT `atexit`.
        let rc = unsafe { __llvm_profile_write_file() };
        tracing::info!("PGO: flushed profile data before exit (rc={rc})");
    }
}

/// The process ends at once. (In good order the drivers in it would clean up first: that takes seconds, is of no use to anybody, and may fail.)
pub(crate) fn gone(code: u32) -> ! {
    // SAFETY: this process; nothing runs on after it.
    unsafe { TerminateProcess(GetCurrentProcess(), code) };
    unreachable!("the process has ended")
}

/// The game ends itself.
extern "system" fn leave(code: i32) -> ! {
    tracing::info!("the game ends itself ({code}), asked at {}", from());
    last_things();
    gone(code as u32)
}

extern "system" fn terminate(process: HANDLE, code: u32) -> i32 {
    // SAFETY: plain questions about a handle of the game's.
    let own = unsafe { GetProcessId(process) } == std::process::id();
    if own {
        leave(code as i32);
    }
    // SAFETY: as the game wants it.
    unsafe { TerminateProcess(process, code) }
}

/// The game or a library of it cannot go on.
extern "system" fn given_up() -> ! {
    const ABORTED: u32 = 3;
    larp_loader::log_crash(&format!("the game gave up, at {}", from()));
    last_things();
    gone(ABORTED)
}

/// The card stopped answering: what is known of that is written down, and the game ends.
pub(crate) fn lost(what: &str) -> ! {
    const REMOVED: u32 = 0x887A_0005;
    tracing::error!("{}: {what}", crate::session::LOST);
    larp_loader::log_crash(&format!("larp: host GPU failure: {what}"));
    last_things();
    gone(REMOVED)
}

/// Who called whoever calls this, in the log's words.
fn from() -> String {
    let mut up = [std::ptr::null_mut::<c_void>(); 4];
    // SAFETY: room for as many as asked for.
    let n = unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(2, 4, up.as_mut_ptr(), std::ptr::null_mut()) };
    up[..usize::from(n)].iter().map(|&at| larp_loader::locate(at as usize)).collect::<Vec<_>>().join(" < ")
}

/// The game's own reporter of crashes would send them somewhere: it is kept, and never called. (Ours writes them down.)
extern "system" fn filter(theirs: usize) -> usize {
    static THEIRS: AtomicUsize = AtomicUsize::new(0);
    THEIRS.swap(theirs, AcqRel)
}

/// What the game tells a debugger is kept for the report of a crash.
extern "system" fn said(line: *const c_char) {
    if let Some(line) = text(line) {
        larp_loader::note_title_output(&line);
    }
}

// ---- Anew --------------------------------------------------------------------------------------------------------------------------------

/// For the new process: a handle of the one before it, which has to be gone first.
const AFTER: &str = "HUSTLER_AFTER";

/// The game ends and begins anew with other arguments. (The program is the one that runs, whatever the console's name for it.)
pub(super) fn anew(_program: &str, arguments: &str) {
    use std::os::windows::process::CommandExt;
    let arguments = arguments.to_owned();
    end_then("it begins anew", move || {
        let mut this: HANDLE = std::ptr::null_mut();
        // SAFETY: a handle of this process that the new one inherits.
        let handed = unsafe {
            let own = GetCurrentProcess();
            DuplicateHandle(own, own, own, &mut this, 0, 1, DUPLICATE_SAME_ACCESS) != 0
        };
        let begun = std::env::current_exe().and_then(|exe| {
            let mut new = std::process::Command::new(exe);
            new.raw_arg(&arguments);
            if handed {
                new.env(AFTER, (this as usize).to_string());
            }
            new.spawn()
        });
        if let Err(e) = begun {
            tracing::error!("the game could not begin anew: {e}");
        }
    });
}

/// In a game begun anew: waits until the one before is gone, for the two must not have the same files.
pub fn after_the_one_before() {
    const AT_MOST: u32 = 30_000;
    let Some(before) = std::env::var(AFTER).ok().and_then(|handle| handle.parse::<usize>().ok()) else { return };
    // SAFETY: the process has one thread yet; the handle was inherited for this.
    unsafe {
        std::env::remove_var(AFTER);
        WaitForSingleObject(before as HANDLE, AT_MOST);
        CloseHandle(before as HANDLE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What crashed may never let go of a lock.
    #[test]
    fn the_end_waits_for_a_while_only() {
        let held = std::sync::Arc::new(Mutex::new(false));
        let mine = held.lock().unwrap();
        let theirs = held.clone();
        let began = std::time::Instant::now();
        assert!(!within(Duration::from_millis(60), move || *theirs.lock().unwrap() = true));
        assert!(began.elapsed() < Duration::from_secs(5) && !*mine);
        drop(mine);
        assert!(within(Duration::from_secs(20), || ()));
    }

    #[test]
    fn the_engines_routines_are_kept_until_it_takes_them_back() {
        extern "system" fn routine(_: u8, _: usize) {}
        let mut number = 0;
        assert_eq!(when_put_aside(None, 0, &mut number), 87);
        assert_eq!(when_put_aside(Some(routine), 7, std::ptr::null_mut()), 87);
        assert_eq!(when_put_aside(Some(routine), 7, &mut number), 0);
        assert!(number != 0 && lock(&ROUTINES).iter().any(|r| r.0 == number && r.2 == 7));
        no_longer(number);
        assert!(!lock(&ROUTINES).iter().any(|r| r.0 == number));
        let mut other = 0;
        assert_eq!(never(1, 2, &mut other), 0);
        assert!(other > number);
    }

    #[test]
    fn the_games_reporter_is_kept_and_given_back() {
        assert_eq!(filter(5), 0);
        assert_eq!(filter(6), 5);
        assert_eq!(filter(0), 6);
    }

    #[test]
    fn who_asked_can_be_said() {
        assert!(!from().is_empty());
    }
}
