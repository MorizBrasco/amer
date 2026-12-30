//! The driver's background threads kept off the title's cores
//! (`LARP_DRIVER_THREADS`, opt-in).
//!
//! The Direct3D 12 runtime does the driver's background work (shaders
//! compiled again, better, once their pipelines were made) on threads of
//! its own, named "D3D Background Thread 0" to "7" here, at idle priority.
//! After a compilation of the title's pipelines they are busy for minutes:
//! measured in the city on a Ryzen 7 7800X3D with an RTX 5070, three to four
//! processors' worth of time. At idle priority they never take a processor
//! the title asks for, but they run beside it: the other hardware thread of
//! a core shares its caches and execution units with the thread that records
//! the title's lists, and where the card waits for those lists the frame is
//! longer by it. Kept on one core and let free again by turns of eleven
//! seconds in one run: 24.3 ms a frame against 25.3 (four readings of each).
//!
//! The runtime's own way to stop that work
//! (`ID3D12Device6::SetBackgroundProcessingMode`) takes effect in Windows'
//! developer mode only, and the card may be slower with the shaders it then
//! keeps. So the work goes on, on the last core alone, and takes longer.
//!
//! The threads are the runtime's, made when there is work for them: looked
//! for by name at the frame-rate lines of the log, among this process's.

use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, LocalFree};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessAffinityMask, GetThreadDescription, GetThreadId, GetThreadTimes,
    SetThreadAffinityMask, THREAD_QUERY_INFORMATION, THREAD_SET_INFORMATION,
};

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// The thread after `thread` (null: the first) of `process`, as a new
    /// handle with `access`; negative behind the last.
    fn NtGetNextThread(
        process: HANDLE,
        thread: HANDLE,
        access: u32,
        attributes: u32,
        flags: u32,
        next: *mut HANDLE,
    ) -> i32;
}

/// What `LARP_DRIVER_THREADS` asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Unset, `0` or anything else: the threads run where Windows puts them.
    Free,
    /// `1` or `on`: on the last core.
    Kept,
    /// `ab`: kept and free by turns of two frame-rate lines, for a
    /// measurement in one run (`LARP_OPT_RECORD_PRIORITY=ab` changes at
    /// every line: both together give each of the four ways one line in four).
    Turns,
}

fn mode_of(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some(v) if v == "1" || v.eq_ignore_ascii_case("on") => Mode::Kept,
        Some(v) if v.eq_ignore_ascii_case("ab") => Mode::Turns,
        _ => Mode::Free,
    }
}

/// Of the processors `allowed` (a bit each), the last core's: the highest
/// two, which Windows numbers side by side for the two hardware threads of
/// one core. `None` with fewer than twelve, too few to give a core away.
fn last_core(allowed: usize) -> Option<usize> {
    if allowed.count_ones() < 12 {
        return None;
    }
    let highest = |mask: usize| 1usize << (usize::BITS - 1 - mask.leading_zeros());
    let first = highest(allowed);
    Some(first | highest(allowed & !first))
}

/// One of the runtime's threads; its handle stays open for the run.
struct Thread {
    id: u32,
    handle: isize,
    /// The processor time it had taken at the last line, in 100 ns.
    ran: u64,
}

#[derive(Default)]
struct State {
    threads: Vec<Thread>,
    /// Frame-rate lines so far.
    lines: u32,
    kept: bool,
    /// When the last line was.
    last: Option<std::time::Instant>,
    /// The work was seen under way; its end is told once.
    working: bool,
}

/// The processor time of `thread` so far, in 100 ns (0 if unreadable).
fn ran(thread: isize) -> u64 {
    let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
    let [made, gone, kernel, user] = &mut times;
    // SAFETY: an open handle of ours and four places to write to.
    if unsafe { GetThreadTimes(thread as HANDLE, made, gone, kernel, user) } == 0 {
        return 0;
    }
    let whole = |t: &FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    whole(kernel) + whole(user)
}

/// Whether `thread` is one of the runtime's background threads, by its name.
fn background(thread: HANDLE) -> bool {
    let mut text: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: an open handle; the text is ours to free.
    unsafe {
        if GetThreadDescription(thread, &mut text) < 0 || text.is_null() {
            return false;
        }
        let ours = "D3D Background Thread".encode_utf16().enumerate().all(|(i, c)| {
            // (the first character that differs, the text's end among them, ends the walk)
            *text.add(i) == c
        });
        LocalFree(text.cast());
        ours
    }
}

/// Adds the background threads made since the last look to `threads`.
fn look(threads: &mut Vec<Thread>) -> usize {
    let before = threads.len();
    let mut at: HANDLE = std::ptr::null_mut();
    let mut close = false;
    loop {
        let mut next: HANDLE = std::ptr::null_mut();
        // SAFETY: this process, and the last thread's handle, still open.
        let status = unsafe {
            NtGetNextThread(GetCurrentProcess(), at, THREAD_QUERY_INFORMATION | THREAD_SET_INFORMATION, 0, 0, &mut next)
        };
        if close {
            // SAFETY: a handle of this walk that no entry keeps.
            unsafe { CloseHandle(at) };
        }
        if status < 0 || next.is_null() {
            break;
        }
        at = next;
        // SAFETY: an open handle.
        let id = unsafe { GetThreadId(at) };
        let keep = background(at) && !threads.iter().any(|t| t.id == id);
        if keep {
            threads.push(Thread { id, handle: at as isize, ran: ran(at as isize) });
        }
        close = !keep;
    }
    threads.len() - before
}

/// At each frame-rate line of the log (about five seconds).
pub(crate) fn line() {
    static MODE: OnceLock<Mode> = OnceLock::new();
    static PLACES: OnceLock<Option<(usize, usize)>> = OnceLock::new();
    static STATE: Mutex<Option<State>> = Mutex::new(None);
    let mode = *MODE.get_or_init(|| mode_of(std::env::var("LARP_DRIVER_THREADS").ok().as_deref()));
    if mode == Mode::Free {
        return;
    }
    let places = *PLACES.get_or_init(|| {
        let (mut process, mut system) = (0usize, 0usize);
        // SAFETY: this process and two places to write to.
        let read = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) } != 0;
        let core = if read { last_core(process) } else { None };
        match core {
            Some(core) => tracing::info!(
                "the driver's background threads (LARP_DRIVER_THREADS): {} on processors {core:#x} of {process:#x}",
                if mode == Mode::Turns { "by turns kept" } else { "kept" },
            ),
            None => tracing::info!(
                "the driver's background threads (LARP_DRIVER_THREADS): left as they are, with {} processors",
                process.count_ones(),
            ),
        }
        core.map(|core| (process, core))
    });
    let Some((all, core)) = places else { return };
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = state.get_or_insert_with(|| State { kept: true, ..State::default() });
    let now = std::time::Instant::now();
    let passed = state.last.replace(now).map_or(0.0, |last| (now - last).as_secs_f64());
    let mut taken = 0u64;
    for t in &mut state.threads {
        let so_far = ran(t.handle);
        taken += so_far.saturating_sub(t.ran);
        t.ran = so_far;
    }
    let busy = if passed > 0.0 { taken as f64 / 1e7 / passed } else { 0.0 };
    let was = state.kept;
    let new = look(&mut state.threads);
    state.lines = state.lines.wrapping_add(1);
    if mode == Mode::Turns && state.lines.is_multiple_of(2) {
        state.kept = !state.kept;
    }
    if new > 0 || state.kept != was {
        let mask = if state.kept { core } else { all };
        for t in &state.threads {
            // SAFETY: an open handle with the right to set this.
            unsafe { SetThreadAffinityMask(t.handle as HANDLE, mask) };
        }
    }
    let way = |kept: bool| if kept { "on the last core" } else { "free" };
    if mode == Mode::Turns {
        tracing::info!(
            "the driver's background threads (LARP_DRIVER_THREADS=ab): {} over the line above, {} from now; {} of them, \
             {busy:.2} processors busy with them",
            way(was),
            way(state.kept),
            state.threads.len(),
        );
    } else if new > 0 {
        tracing::info!("the driver's background threads: {} found, {}", state.threads.len(), way(state.kept));
    } else if busy > 0.5 && !state.working {
        state.working = true;
        tracing::info!("the driver's background work is under way: {busy:.1} processors busy with it");
    } else if busy < 0.02 && state.working && passed > 0.0 {
        state.working = false;
        tracing::info!("the driver's background work has ended");
    }
}

#[cfg(test)]
mod tests {
    use super::{Mode, background, last_core, look, mode_of};

    #[test]
    fn the_switch_is_opt_in() {
        for (value, mode) in [
            (None, Mode::Free),
            (Some(""), Mode::Free),
            (Some("0"), Mode::Free),
            (Some("off"), Mode::Free),
            (Some("1"), Mode::Kept),
            (Some(" On "), Mode::Kept),
            (Some("ab"), Mode::Turns),
            (Some("AB\r\n"), Mode::Turns),
        ] {
            assert_eq!(mode_of(value), mode, "{value:?}");
        }
    }

    #[test]
    fn the_last_core_is_the_highest_two_processors_allowed() {
        assert_eq!(last_core(0xFFFF), Some(0xC000));
        assert_eq!(last_core(0x0FFF), Some(0x0C00));
        assert_eq!(last_core(0xFFFF_FFFF), Some(0xC000_0000));
        assert_eq!(last_core(usize::MAX), Some(0b11 << (usize::BITS - 2)));
        // A gap below the highest: still the highest two.
        assert_eq!(last_core(0b1011_1111_1111_1111), Some(0b1010_0000_0000_0000));
        // Too few to give a core away.
        assert_eq!(last_core(0x07FF), None);
        assert_eq!(last_core(0xFF), None);
        assert_eq!(last_core(0), None);
    }

    #[test]
    fn finds_threads_by_their_name_once_each() {
        use std::sync::mpsc::channel;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadDescription};

        let (named, ready) = channel();
        let mut hold = Vec::new();
        let mut made = Vec::new();
        for name in ["D3D Background Thread 0", "D3D Background Thread 1", "D3D Background", "larp-relay"] {
            let (go, wait) = channel::<()>();
            let named = named.clone();
            hold.push(go);
            made.push(std::thread::spawn(move || {
                let text: Vec<u16> = name.encode_utf16().chain([0]).collect();
                // SAFETY: this thread and a text that ends in zero.
                unsafe { SetThreadDescription(GetCurrentThread(), text.as_ptr()) };
                // SAFETY: the pseudo-handle of this thread.
                named.send(background(unsafe { GetCurrentThread() })).unwrap();
                let _ = wait.recv();
            }));
        }
        let mut answers: Vec<bool> = (0..4).map(|_| ready.recv().unwrap()).collect();
        answers.sort_unstable();
        assert_eq!(answers, [false, false, true, true]);

        let mut threads = Vec::new();
        assert_eq!(look(&mut threads), 2);
        assert_eq!(look(&mut threads), 0, "a thread known already is not added again");
        assert_eq!(threads.len(), 2);
        drop(hold);
        for t in made {
            t.join().unwrap();
        }
    }
}
