//! The keyboard and the mouse's buttons, read once a frame.
//!
//! Windows says at any moment what is down, and that is what a frame gets, read for that frame. A key pressed and let go between two frames
//! would be missed that way, so the window's messages count the presses: one that no frame has shown is shown in the next one, and two are
//! shown as down, up, down.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

/// The mouse's buttons, as virtual keys.
pub(crate) const MOUSE: Keys = Keys([1 << 1 | 1 << 2 | 1 << 4 | 1 << 5 | 1 << 6, 0, 0, 0]);
/// The keys the game may be given: of Shift, Ctrl and Alt the side, never the key without one. F7, F9 and F10 are not among them, which are the
/// program's own (first person, the figures' panel, the settings).
const GAME_KEYS: Keys = {
    let mut keys = MOUSE;
    let mut vk = 0x08;
    while vk < 0xFF {
        if !matches!(vk, 0x10..=0x12 | 0x76 | 0x78 | 0x79) {
            keys.insert(vk);
        }
        vk += 1;
    }
    keys
};

/// Whether a key does something of the program's: F5 to F10. An action that is given one of them would not hear of it, or both would happen.
pub(crate) const fn is_the_programs(vk: u8) -> bool {
    matches!(vk, 0x74..=0x79)
}

/// Some of the virtual keys, a bit each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Keys([u64; 4]);

impl Keys {
    const EVERY: Self = Self([u64::MAX; 4]);

    pub(crate) const fn has(self, vk: u8) -> bool {
        self.0[(vk / 64) as usize] >> (vk % 64) & 1 != 0
    }

    pub(crate) const fn insert(&mut self, vk: u8) {
        self.0[(vk / 64) as usize] |= 1 << (vk % 64);
    }

    pub(crate) const fn remove(&mut self, vk: u8) {
        self.0[(vk / 64) as usize] &= !(1 << (vk % 64));
    }

    pub(crate) fn is_empty(self) -> bool {
        self == Self::default()
    }

    fn or(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i] | other.0[i]))
    }

    pub(crate) fn and(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i] & other.0[i]))
    }

    pub(crate) fn without(self, other: Self) -> Self {
        Self(std::array::from_fn(|i| self.0[i] & !other.0[i]))
    }

    pub(crate) fn iter(self) -> impl Iterator<Item = u8> {
        self.0.into_iter().zip([0, 64, 128, 192]).flat_map(|(mut word, first)| {
            std::iter::from_fn(move || {
                let next = (word != 0).then(|| first + word.trailing_zeros() as u8);
                word &= word.wrapping_sub(1);
                next
            })
        })
    }

    /// The two keys of each pair change places.
    pub(crate) fn swapped(self, pairs: &[(u8, u8)]) -> Self {
        let mut out = self;
        for &(a, b) in pairs {
            for (from, to) in [(a, b), (b, a)] {
                if self.has(from) {
                    out.insert(to);
                } else {
                    out.remove(to);
                }
            }
        }
        out
    }

    /// The mouse's buttons among them, a bit per virtual key.
    pub(crate) const fn buttons(self) -> u32 {
        (self.0[0] & MOUSE.0[0]) as u32
    }
}

impl FromIterator<u8> for Keys {
    fn from_iter<T: IntoIterator<Item = u8>>(keys: T) -> Self {
        let mut all = Self::default();
        keys.into_iter().for_each(|vk| all.insert(vk));
        all
    }
}

/// How many presses of one key wait for a frame to show them, and how long (milliseconds).
#[derive(Clone, Copy)]
pub(crate) struct Keep {
    presses: u8,
    ms: i32,
}

/// On foot every press counts, through the long frames of a busy scene. (A load's are longer.) How many wait and how long is as in larpcity/larp's
/// `taps.rs` (commit a5be5808, GPL-3.0-or-later).
pub(crate) const ALL: Keep = Keep { presses: 8, ms: 1000 };
/// In menus and vehicles only the last one, and only for a moment: what it was meant for may be gone.
pub(crate) const LAST: Keep = Keep { presses: 1, ms: 250 };

pub(crate) struct Latch {
    /// What the last frame was given.
    shown: Keys,
    /// The keys with presses that no frame has shown, how many, and when the newest was.
    pressed: Keys,
    presses: [u8; 256],
    pressed_at: [u32; 256],
    /// The keys some frame has seen down, and when it was the last time.
    seen: Keys,
    seen_at: [u32; 256],
}

/// `a` is no later than `b`, by a clock of milliseconds that begins anew every 49 days.
const fn no_later(a: u32, b: u32) -> bool {
    a.wrapping_sub(b) as i32 <= 0
}

impl Latch {
    pub(crate) const NEW: Self = Self {
        shown: Keys([0; 4]),
        pressed: Keys([0; 4]),
        presses: [0; 256],
        pressed_at: [0; 256],
        seen: Keys([0; 4]),
        seen_at: [0; 256],
    };

    /// The window heard that a key went down at `at`.
    pub(crate) fn press(&mut self, vk: u8, at: u32) {
        let i = usize::from(vk);
        // A frame may have seen the key down before the window heard of it. That press is shown already.
        if self.seen.has(vk) && no_later(at, self.seen_at[i]) {
            return;
        }
        self.presses[i] = if self.pressed.has(vk) { self.presses[i].saturating_add(1) } else { 1 };
        self.pressed_at[i] = at;
        self.pressed.insert(vk);
    }

    /// What the frame made at `now` is given, `down` being down.
    pub(crate) fn frame(&mut self, down: Keys, now: u32, keep: Keep) -> Keys {
        let mut shown = down;
        for vk in self.pressed.iter() {
            let i = usize::from(vk);
            if now.wrapping_sub(self.pressed_at[i]) as i32 > keep.ms {
                self.pressed.remove(vk);
                continue;
            }
            if self.shown.has(vk) {
                // The next press needs a release before it.
                shown.remove(vk);
                continue;
            }
            shown.insert(vk);
            self.presses[i] = self.presses[i].min(keep.presses) - 1;
            if self.presses[i] == 0 {
                self.pressed.remove(vk);
            }
        }
        for vk in down.iter() {
            self.seen.insert(vk);
            self.seen_at[usize::from(vk)] = now;
        }
        self.shown = shown;
        shown
    }

    /// Forgets the presses of `keys` that no frame has shown.
    pub(crate) fn forget(&mut self, keys: Keys) {
        self.pressed = self.pressed.without(keys);
    }
}

/// Which keys a frame asks Windows about. A question takes half a microsecond and there are 240 keys, of which a player uses a few dozen. So
/// a frame asks about those that were down once since the program began, and about 16 of all in turn. That finds every key that is held; of
/// a press before its turn the window's messages tell.
struct Asked {
    known: Keys,
    turn: u8,
}

impl Asked {
    const NEW: Self = Self { known: MOUSE, turn: 0 };

    fn down(&mut self, is_down: impl Fn(u8) -> bool) -> Keys {
        let mut ask = self.known;
        ask.0[usize::from(self.turn / 64)] |= 0xFFFF << (self.turn % 64);
        self.turn = self.turn.wrapping_add(16);
        let down = ask.and(GAME_KEYS).iter().filter(|&vk| is_down(vk)).collect();
        self.known = self.known.or(down);
        down
    }
}

static ASKED: Mutex<Asked> = Mutex::new(Asked::NEW);
static LATCH: Mutex<Latch> = Mutex::new(Latch::NEW);
/// The window lost the focus since the last frame.
static UNFOCUSED: AtomicBool = AtomicBool::new(false);
/// What the frame being made is given.
static HELD: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn asked() -> MutexGuard<'static, Asked> {
    ASKED.lock().unwrap_or_else(PoisonError::into_inner)
}

fn latch() -> MutexGuard<'static, Latch> {
    LATCH.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The window in front, if it is this program's.
pub(crate) fn window() -> Option<HWND> {
    let mut process = 0;
    // SAFETY: plain queries; without a window there is no process either.
    unsafe {
        let window = wm::GetForegroundWindow();
        wm::GetWindowThreadProcessId(window, &mut process);
        (process == GetCurrentProcessId()).then_some(window)
    }
}

/// What [`GetAsyncKeyState`] is asked for `vk`. It knows the mouse's buttons by where they are, everything else in Windows by what they do: for a
/// player who has the two `swapped` there, the left one is the right one.
const fn placed(vk: u8, swapped: bool) -> u8 {
    match vk {
        1 if swapped => 2,
        2 if swapped => 1,
        _ => vk,
    }
}

/// What is down now, for the game.
pub(crate) fn down() -> Keys {
    // SAFETY: a plain query.
    let swapped = unsafe { wm::GetSystemMetrics(wm::SM_SWAPBUTTON) } != 0;
    // SAFETY: as above.
    asked().down(|vk| unsafe { GetAsyncKeyState(placed(vk, swapped).into()) } < 0)
}

/// What this frame is given, `down` being down: the presses since the frame before are in it.
pub(crate) fn frame(down: Keys, keep: Keep) -> Keys {
    // SAFETY: a plain query. After `down` was read, so that no press in it is younger than this.
    let now = unsafe { GetTickCount() };
    let held = latch().frame(down, now, keep);
    for (word, bits) in HELD.iter().zip(held.0) {
        word.store(bits, Relaxed);
    }
    held
}

/// What the frame being made was given.
pub(crate) fn held() -> Keys {
    Keys(std::array::from_fn(|i| HELD[i].load(Relaxed)))
}

/// A key or a button went down, by the message the window's procedure is at.
pub(crate) fn press(vk: u8) {
    // SAFETY: a plain query, on the window's thread.
    latch().press(vk, unsafe { wm::GetMessageTime() } as u32);
}

/// Forgets the presses of `keys` that no frame has shown.
pub(crate) fn forget(keys: Keys) {
    latch().forget(keys);
}

/// Forgets every press that no frame has shown.
pub(crate) fn forget_all() {
    forget(Keys::EVERY);
}

/// Whether the window lost the focus since this was last asked, however short.
pub(crate) fn was_unfocused() -> bool {
    UNFOCUSED.swap(false, Relaxed)
}

/// The key of a message, with its side.
fn key(vk: u8, lparam: isize) -> u8 {
    let extended = lparam & 1 << 24 != 0;
    match vk {
        0x10 if (lparam >> 16) & 0xFF == 0x36 => 0xA1,
        0x10 => 0xA0,
        0x11 | 0x12 => (vk - 0x11) * 2 + if extended { 0xA3 } else { 0xA2 },
        _ => vk,
    }
}

/// The window's messages about keys. The buttons' go through [`crate::mnk`], which knows the clicks that are not the game's.
pub(crate) fn window_message(message: u32, wparam: usize, lparam: isize) {
    match message {
        wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN => {
            let vk = key(wparam as u8, lparam);
            if GAME_KEYS.has(vk) {
                asked().known.insert(vk);
                // Only a key that was up before: one held down repeats itself.
                if lparam & 1 << 30 == 0 && !crate::held_out() {
                    press(vk);
                }
            }
        }
        wm::WM_KILLFOCUS => {
            forget_all();
            UNFOCUSED.store(true, Relaxed);
        }
        _ => {}
    }
}

/// Keeps from the game what was pressed while something else had the input, until it is let go.
#[derive(Default)]
pub(crate) struct Kept {
    out: bool,
    before: Keys,
    ignored: Keys,
}

impl Kept {
    /// What of `down` is the game's, nothing while the input is held `out`.
    pub(crate) fn pass(&mut self, out: bool, down: Keys) -> Keys {
        let was_out = std::mem::replace(&mut self.out, out);
        if out {
            // What was held as it began may go on afterwards.
            self.before = self.before.and(down);
            return Keys::default();
        }
        // The key that closed a panel can be down in the first frame after it and in none before: by the time a frame looks, the panel is
        // gone. So that frame's new ones are the panel's too.
        self.ignored = if was_out { down.without(self.before) } else { self.ignored.and(down) };
        self.before = down.without(self.ignored);
        self.before
    }

    /// The same for a pad's buttons.
    pub(crate) fn pass_buttons(&mut self, out: bool, down: u32) -> u32 {
        self.pass(out, Keys([down.into(), 0, 0, 0])).0[0] as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(vks: &[u8]) -> Keys {
        vks.iter().copied().collect()
    }

    /// Frames every `step` ms from `from`, nothing being down: which of them show W.
    fn frames(latch: &mut Latch, from: u32, step: u32, keep: Keep) -> Vec<bool> {
        (0..6).map(|i| latch.frame(Keys::default(), from + i * step, keep).has(b'W')).collect()
    }

    #[test]
    fn a_press_between_two_frames_is_shown_once() {
        let mut latch = Latch::NEW;
        assert!(latch.frame(Keys::default(), 0, LAST).is_empty());
        latch.press(b'W', 5);
        assert_eq!(frames(&mut latch, 16, 16, LAST), [true, false, false, false, false, false]);
    }

    #[test]
    fn a_held_key_is_shown_from_its_first_frame_to_its_last() {
        let w = keys(b"W");
        let mut latch = Latch::NEW;
        // The window hears of the press before the frame, or after it.
        for early in [true, false] {
            let start = if early { 0 } else { 1000 };
            if early {
                latch.press(b'W', start + 10);
            }
            assert_eq!(latch.frame(w, start + 16, ALL), w);
            if !early {
                latch.press(b'W', start + 10);
            }
            for i in 2..6 {
                assert_eq!(latch.frame(w, start + 16 * i, ALL), w, "early {early}");
            }
            assert_eq!(latch.frame(Keys::default(), start + 100, ALL), Keys::default());
        }
    }

    #[test]
    fn presses_in_one_long_frame_are_shown_one_by_one_on_foot() {
        let mut latch = Latch::NEW;
        for at in [10, 90, 170] {
            latch.press(b'W', at);
        }
        assert_eq!(frames(&mut latch, 200, 33, ALL), [true, false, true, false, true, false]);
        for at in [1010, 1090, 1170] {
            latch.press(b'W', at);
        }
        assert_eq!(frames(&mut latch, 1200, 33, LAST), [true, false, false, false, false, false]);
    }

    #[test]
    fn a_key_let_go_and_pressed_again_shows_the_release() {
        let w = keys(b"W");
        let mut latch = Latch::NEW;
        latch.press(b'W', 5);
        assert_eq!(latch.frame(w, 16, ALL), w);
        latch.press(b'W', 30); // up and down again before the next frame
        assert_eq!(latch.frame(w, 50, ALL), Keys::default());
        assert_eq!(latch.frame(w, 66, ALL), w);
        assert_eq!(latch.frame(w, 83, ALL), w);
        assert_eq!(latch.frame(Keys::default(), 100, ALL), Keys::default());
    }

    #[test]
    fn old_presses_are_dropped_and_the_number_is_limited() {
        let mut latch = Latch::NEW;
        latch.press(b'W', 0);
        assert_eq!(frames(&mut latch, 251, 16, LAST), [false; 6]);
        latch.press(b'W', 1000);
        assert_eq!(frames(&mut latch, 1900, 16, ALL)[..2], [true, false]);
        latch.press(b'W', 3000);
        latch.press(b'X', 3100);
        assert_eq!(latch.frame(Keys::default(), 4001, ALL), keys(b"X"));
        assert_eq!(frames(&mut latch, 4018, 16, ALL), [false; 6]);
        for i in 0..20 {
            latch.press(b'W', 5000 + i);
        }
        let shown = (0..40).filter(|i| latch.frame(Keys::default(), 5020 + 16 * i, ALL).has(b'W')).count();
        assert_eq!(shown, usize::from(ALL.presses));
    }

    #[test]
    fn the_clock_may_begin_anew() {
        let mut latch = Latch::NEW;
        let w = keys(b"W");
        assert_eq!(latch.frame(w, u32::MAX - 3, ALL), w);
        latch.press(b'W', u32::MAX - 10); // that frame's
        assert_eq!(latch.frame(w, 5, ALL), w);
        latch.press(b'W', 9);
        assert_eq!(latch.frame(w, 20, ALL), Keys::default());
        assert_eq!(latch.frame(w, 36, ALL), w);
    }

    #[test]
    fn keys_have_sides() {
        let scan = |code: isize, extended: isize| code << 16 | extended << 24;
        assert_eq!(key(0x10, scan(0x2A, 0)), 0xA0);
        assert_eq!(key(0x10, scan(0x36, 0)), 0xA1);
        assert_eq!([key(0x11, scan(0x1D, 0)), key(0x11, scan(0x1D, 1))], [0xA2, 0xA3]);
        assert_eq!([key(0x12, scan(0x38, 0)), key(0x12, scan(0x38, 1))], [0xA4, 0xA5]);
        assert_eq!(key(b'W', scan(0x11, 0)), b'W');
    }

    #[test]
    fn what_a_panel_was_told_does_not_reach_the_game_when_it_closes() {
        let mut kept = Kept::default();
        let (w, esc, both) = (keys(b"W"), keys(&[0x1B]), keys(&[b'W', 0x1B]));
        assert_eq!(kept.pass(false, w), w);
        assert_eq!(kept.pass(true, w), Keys::default());
        assert_eq!(kept.pass(true, both), Keys::default());
        // W has been down all the time, Esc closed the panel and is still down.
        assert_eq!(kept.pass(false, both), w);
        assert_eq!(kept.pass(false, w), w);
        assert_eq!(kept.pass(false, both), both);
        // A key let go and pressed again meanwhile was not meant for the game.
        assert_eq!(kept.pass(true, esc), Keys::default());
        assert_eq!(kept.pass(true, both), Keys::default());
        assert_eq!(kept.pass(false, both), esc);
    }

    #[test]
    fn a_key_no_frame_saw_while_a_panel_was_open_is_the_panels_too() {
        let mut kept = Kept::default();
        let (w, both) = (keys(b"W"), keys(&[b'W', 0x1B]));
        assert_eq!(kept.pass(false, w), w);
        assert_eq!(kept.pass(true, w), Keys::default());
        // Esc went down after the last frame with the panel, and closed it.
        assert_eq!(kept.pass(false, both), w);
        assert_eq!(kept.pass(false, both), w);
        assert_eq!(kept.pass(false, w), w);
        assert_eq!(kept.pass(false, both), both);
    }

    #[test]
    fn the_keys_of_a_pair_change_places_and_no_other() {
        let pairs = [(b'F', b'E')];
        for (down, want) in [(&b"F"[..], &b"E"[..]), (b"E", b"F"), (b"EF", b"EF"), (b" W", b" W"), (b"", b"")] {
            assert_eq!(keys(down).swapped(&pairs), keys(want));
        }
    }

    #[test]
    fn a_pads_buttons_follow_the_same_rule() {
        let mut kept = Kept::default();
        assert_eq!(kept.pass_buttons(false, 5), 5);
        assert_eq!(kept.pass_buttons(true, 5), 0);
        assert_eq!(kept.pass_buttons(false, 0x8000_0007), 5);
        assert_eq!(kept.pass_buttons(false, 0), 0);
        assert_eq!(kept.pass_buttons(false, 0x8000_0000), 0x8000_0000);
    }

    #[test]
    fn a_held_key_is_found_in_its_turn_and_at_once_from_then_on() {
        let mut asked = Asked::NEW;
        for vk in [b'W', 0xA0, 0xFE, 0x08] {
            let held = |key| key == vk;
            let frames = 1 + (0..16).position(|_| asked.down(held).has(vk)).unwrap();
            assert!(frames <= 16, "{vk:#x}");
            for _ in 0..20 {
                assert_eq!(asked.down(held), keys(&[vk]));
                assert!(asked.down(|_| false).is_empty());
            }
        }
        // The mouse's buttons are asked about from the beginning.
        let mut asked = Asked::NEW;
        for button in MOUSE.iter() {
            assert_eq!(asked.down(|key| key == button), keys(&[button]));
        }
    }

    #[test]
    fn a_round_asks_about_every_key_of_the_games_and_no_other() {
        let mut asked = Asked::NEW;
        let seen = std::cell::Cell::new(Keys::default());
        for _ in 0..16 {
            let count = std::cell::Cell::new(0);
            asked.down(|vk| {
                seen.set(seen.get().or(keys(&[vk])));
                count.set(count.get() + 1);
                false
            });
            assert!(count.get() <= 16 + 5);
        }
        assert_eq!(seen.get(), GAME_KEYS);
        for vk in [0, 3, 7, 0x10, 0x11, 0x12, 0x76, 0x78, 0x79, 0xFF] {
            assert!(!GAME_KEYS.has(vk));
        }
        assert_eq!(GAME_KEYS.iter().count(), 5 + 247 - 6);
    }

    /// Windows' messages say which button it is by what it does, [`GetAsyncKeyState`] by where it is.
    #[test]
    fn a_click_is_one_button_with_the_two_swapped() {
        let on_the_mouse = |down: &[u8], swapped| {
            let down = keys(down);
            let mut asked = Asked::NEW;
            asked.down(|vk| down.has(placed(vk, swapped)))
        };
        for (swapped, right) in [(false, 2), (true, 1)] {
            let shown = on_the_mouse(&[2], swapped);
            assert_eq!(shown, keys(&[right]));
            // The message that comes with it is of the same button, so there is no second press.
            let mut latch = Latch::NEW;
            assert_eq!(latch.frame(shown, 100, ALL), keys(&[right]));
            latch.press(right, 99);
            assert_eq!(latch.frame(shown, 116, ALL), keys(&[right]));
            assert_eq!(latch.frame(keys(&[]), 132, ALL), keys(&[]));
        }
        assert_eq!(on_the_mouse(&[1, 4, 5, 6], true), keys(&[2, 4, 5, 6]));
    }

    #[test]
    fn all_keys_are_counted_out() {
        let some = [0, 1, 63, 64, 127, 128, 200, 255];
        assert!(keys(&some).iter().eq(some));
        assert!(Keys::EVERY.iter().eq(0..=255));
        assert_eq!(Keys::default().iter().next(), None);
    }

    #[test]
    #[ignore = "measures this computer"]
    fn asking_about_keys() {
        let mut asked = Asked::NEW;
        for more in [0, 40] {
            asked.known = MOUSE.or((b'0'..b'0' + more).collect());
            let mut times: Vec<_> = (0..2000)
                .map(|_| {
                    let begun = std::time::Instant::now();
                    // SAFETY: a plain query.
                    std::hint::black_box(asked.down(|vk| unsafe { GetAsyncKeyState(vk.into()) } < 0));
                    begun.elapsed()
                })
                .collect();
            times.sort();
            println!("{more} keys known: {:?} as a rule, at worst {:?}", times[1000], times[1999]);
        }
    }
}
