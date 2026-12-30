//! What keeps the window's pictures from the short way to the screen, for the log (`docs/PC_RENDER.md`, "Present").
//!
//! Windows shows a buffer by itself, or on a plane of the card's own, if the window and its buffers allow that. Else the desktop draws it into a
//! picture of its own together with everything else, and it is seen up to a frame later. No program can choose that; it can only make the short way
//! possible. So the log says what is known to stand in it, and again when that changes.
//!
//! Which way it really is, DXGI would say through `IDXGISwapChainMedia`. On both PCs that were asked (RTX 5080 and RTX 5090, Windows 11) the window's
//! buffers have no such thing, so it is not asked any more.
//!
//! After `presentsync.rs` of `prior-base` (`planes_support`).
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use crate::system::window;

/// How the window stands is looked at once in so many presents.
const EVERY: u32 = 120;
/// So many looks in a row say that it is so: a message that comes and goes is no change.
const SURE: u32 = 2;

/// What is known to keep a window from the short way. One that covers the screen needs no plane for it: its buffers are shown in place of the desktop's.
/// Only an ordinary one does (Microsoft: "For best performance, use DXGI flip model", DirectFlip).
#[derive(Clone, Copy, Debug, Default)]
struct Hindered {
    /// It is an ordinary window.
    ordinary: bool,
    /// Another one is in front.
    behind: bool,
    /// Its buffers are larger than the screen.
    larger: bool,
    /// Somebody switched planes off on this PC (`OverlayTestMode`, a tweak many guides give).
    off: bool,
    /// The driver offers an ordinary window none on this screen.
    none: bool,
}

impl Hindered {
    fn now(swap: &IDXGISwapChain3, [ordinary, behind, larger]: [bool; 3]) -> Hindered {
        let off = ordinary && switched_off();
        // (Only an ordinary window needs one.)
        let none = ordinary && !off && {
            // SAFETY: a live swap chain; the screen it is on, asked what it can do.
            let offered = unsafe { swap.GetContainingOutput().and_then(|o| o.cast::<IDXGIOutput6>()).and_then(|o| o.CheckHardwareCompositionSupport()) };
            offered.is_ok_and(|can| can & DXGI_HARDWARE_COMPOSITION_SUPPORT_FLAG_WINDOWED.0 as u32 == 0)
        };
        Hindered { ordinary, behind, larger, off, none }
    }

    fn known(self) -> Vec<&'static str> {
        let all = [
            (self.ordinary, "the window does not cover the screen"),
            (self.ordinary && self.off, "planes for such a window are switched off on this PC (OverlayTestMode in the registry)"),
            (self.ordinary && !self.off && self.none, "the driver offers such a window no plane on this screen"),
            (self.behind, "another window is in front"),
            (self.larger, "the pictures are larger than the screen"),
        ];
        all.into_iter().filter_map(|(is, what)| is.then_some(what)).collect()
    }
}

fn switched_off() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, name) = (wide("SOFTWARE\\Microsoft\\Windows\\Dwm"), wide("OverlayTestMode"));
    let (mut value, mut bytes) = (0u32, size_of::<u32>() as u32);
    // SAFETY: names that end and outlive the call, and room for the number.
    let failed = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&raw mut value).cast(), &mut bytes)
    };
    failed == 0 && value == 5
}

/// How the window stands, and what the log has of it.
#[derive(Default)]
pub(super) struct Ways {
    presents: u32,
    /// Whether it is an ordinary one, behind another, its buffers larger than the screen; and for how many looks in a row.
    stands: ([bool; 3], u32),
    said: Option<[bool; 3]>,
}

impl Ways {
    /// Another present, of buffers of `size`.
    pub(super) fn one(&mut self, swap: &IDXGISwapChain3, size: [u32; 2]) {
        self.presents = self.presents.wrapping_add(1);
        if !self.presents.is_multiple_of(EVERY) {
            return;
        }
        let stands = [!window::whole(), !window::in_front(), window::larger_than_screen(size)];
        if self.heard(stands) {
            tracing::info!("PC renderer: {}", told(&Hindered::now(swap, stands).known()));
        }
    }

    /// Whether the log is to have it that the window stands like this now.
    fn heard(&mut self, stands: [bool; 3]) -> bool {
        if self.stands.0 != stands {
            self.stands = (stands, 0);
        }
        self.stands.1 = (self.stands.1 + 1).min(SURE);
        let news = self.stands.1 == SURE && self.said != Some(stands);
        if news {
            self.said = Some(stands);
        }
        news
    }
}

fn told(known: &[&str]) -> String {
    if known.is_empty() {
        "nothing known keeps the pictures from the short way to the screen, past the desktop".into()
    } else {
        format!("the pictures may go through the desktop and be seen up to a frame later than they could: {}", known.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// At which of `looks` the log has something new.
    fn said(w: &mut Ways, looks: usize, stands: impl Fn(usize) -> [bool; 3]) -> Vec<usize> {
        (0..looks).filter(|&n| w.heard(stands(n))).collect()
    }

    #[test]
    fn the_log_has_how_the_window_stands_once_and_each_change_that_lasts() {
        let (free, ordinary) = ([false; 3], [true, false, false]);
        let mut w = Ways::default();
        assert_eq!(said(&mut w, 1000, |_| free), [1]);
        // (That it was one for a moment is not said, however often.)
        assert_eq!(said(&mut w, 1000, |n| if n % 50 == 49 { ordinary } else { free }), [0; 0]);
        assert_eq!(said(&mut w, 1000, |n| if (10..20).contains(&n) { ordinary } else { free }), [11, 21]);
        // Each of the three is a change.
        for stands in [ordinary, [false, true, false], [false, false, true], [true; 3]] {
            assert_eq!(said(&mut w, 1000, |_| stands), [1]);
        }
        // One that never stands the same twice says nothing.
        assert_eq!(said(&mut Ways::default(), 1000, |n| if n % 2 == 0 { free } else { ordinary }), [0; 0]);
    }

    #[test]
    fn what_stands_in_the_way_is_named() {
        assert!(Hindered::default().known().is_empty());
        let two = Hindered { ordinary: true, off: true, none: true, ..Default::default() };
        let off = "planes for such a window are switched off on this PC (OverlayTestMode in the registry)";
        assert_eq!(two.known(), ["the window does not cover the screen", off]);
        assert_eq!(Hindered { off: false, ..two }.known().last(), Some(&"the driver offers such a window no plane on this screen"));
        // One that covers the screen needs no plane.
        assert!(Hindered { ordinary: false, ..two }.known().is_empty());
        assert_eq!(Hindered { ordinary: false, larger: true, ..two }.known(), ["the pictures are larger than the screen"]);
        assert_eq!(told(&[]), "nothing known keeps the pictures from the short way to the screen, past the desktop");
        assert!(told(&["the one", "the other"]).ends_with("later than they could: the one, the other"));
    }
}
