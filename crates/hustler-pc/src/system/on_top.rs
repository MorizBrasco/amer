//! The game's window above all others for a whole run (`LARP_ON_TOP=1`), for measuring: under another window its pictures go through the desktop, and
//! the figures are of something else. The benchmark asks for it (`tools/bench.ps1`).
//!
//! After `LARP_ON_TOP` of larp frontier's earlier layer (`larp-gpu/src/ontop.rs`, GPL-3.0-or-later), with two differences. The window is made one of
//! those that Windows keeps above the ordinary ones, so a click into a program on another screen does not cover it and the game need not take the
//! keyboard back each time: that is the person's. And no key is pressed for the right to the foreground.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Between two looks, and for how long the foreground is asked for at the start.
const EVERY: Duration = Duration::from_millis(500);
const ASKS: Duration = Duration::from_secs(60);

fn wanted(says: Option<&str>) -> bool {
    says.is_some_and(|s| matches!(s.trim(), "1" | "keep"))
}

/// Above all ordinary windows, and above whoever else is there. Where it stands and who has the keyboard stay as they are.
fn above(window: HWND) -> bool {
    // SAFETY: a window's place among the others. (Asked of its thread, not waited for.)
    unsafe { SetWindowPos(window, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS) != 0 }
}

/// Whether the window in front is one of this program's.
fn in_front() -> bool {
    let mut process = 0;
    // SAFETY: plain questions; without a window the answer is nought.
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), &mut process);
        process == GetCurrentProcessId()
    }
}

/// Asks once to be the window in front, with the right of the one that is.
fn to_the_front(window: HWND) {
    // SAFETY: our own window, and a thread of ours whose input is its own again afterwards.
    unsafe {
        let (me, other) = (GetCurrentThreadId(), GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut()));
        let shared = other != 0 && other != me && AttachThreadInput(me, other, 1) != 0;
        SetForegroundWindow(window);
        if shared {
            AttachThreadInput(me, other, 0);
        }
    }
}

/// The game shows its window. A thread of its own keeps it above the others until it is gone: the window's thread may be waited for meanwhile.
pub(super) fn shown(window: HWND) {
    static BEGUN: AtomicBool = AtomicBool::new(false);
    if !wanted(std::env::var("LARP_ON_TOP").ok().as_deref()) || BEGUN.swap(true, Relaxed) {
        return;
    }
    let window = window as usize;
    let keeps = move || {
        let (window, since, mut reached) = (window as HWND, Instant::now(), false);
        // SAFETY: a plain question.
        while unsafe { IsWindow(window) } != 0 {
            // SAFETY: a plain question. (One that was made small on purpose stays so.)
            if unsafe { IsIconic(window) } == 0 {
                above(window);
                if !reached && since.elapsed() < ASKS {
                    if !in_front() {
                        to_the_front(window);
                    }
                    reached = in_front();
                    if reached {
                        tracing::info!("window: above all others and in front after {:.1} s (LARP_ON_TOP)", since.elapsed().as_secs_f32());
                    }
                }
            }
            std::thread::sleep(EVERY);
        }
    };
    if let Err(e) = std::thread::Builder::new().name("pc-on-top".into()).spawn(keeps) {
        tracing::warn!("window: nobody keeps it above the others: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_above_the_others_only_when_asked_for() {
        assert_eq!([None, Some(""), Some("0"), Some("off"), Some("1"), Some(" keep ")].map(wanted), [false, false, false, false, true, true]);
        let name: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let none = std::ptr::null_mut();
        // SAFETY: a window of this thread, never shown, of a class Windows has itself.
        unsafe {
            let window = CreateWindowExW(0, name.as_ptr(), name.as_ptr(), WS_POPUP, 0, 0, 10, 10, none, none, none, std::ptr::null());
            assert!(!window.is_null());
            let topmost = || GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0;
            assert!(!topmost());
            assert!(above(window) && topmost());
            DestroyWindow(window);
        }
    }
}
