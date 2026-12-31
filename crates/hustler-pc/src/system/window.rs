// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The game's window (docs/PC_SYSTEM.md, "The window"): an ordinary one, or one that covers the screen it is on.
//!
//! The engine makes one window as it starts and asks Windows for its messages once a frame, on the same thread; its own procedure only hands them
//! on to Windows. So the window is made here, in the way the player wants it, and what comes for it is looked at here first: a wish to close it
//! ends the game, Alt+Enter changes its way, keys and the mouse are the input side's, and the rest is Windows'.
use std::ffi::c_void;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL,
    MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MONITORINFOEXW, MonitorFromRect, MonitorFromWindow,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC_EX, MapVirtualKeyW, VK_F10};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::imports::Ours;
use super::tasks::lock;

/// What the input side does with a message; an answer: it was for it, and nobody else sees it.
pub type Messages = fn(window: *mut c_void, message: u32, wparam: usize, lparam: isize) -> Option<isize>;
static MESSAGES: OnceLock<Messages> = OnceLock::new();

/// The game's window, once there is one.
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// It is to cover the screen when it comes.
static BEGINS_WHOLE: AtomicBool = AtomicBool::new(true);
/// It covers its screen; which that is, and where that lay when the window was put over it.
static WHOLE: AtomicBool = AtomicBool::new(false);
static SCREEN: Mutex<(isize, [i32; 4])> = Mutex::new((0, [0; 4]));
/// The screen it was on when somebody last looked, and how many pictures a second that one shows (0: not known).
static SHOWN_ON: AtomicIsize = AtomicIsize::new(0);
static REFRESH: AtomicU32 = AtomicU32::new(0);
/// The size of the pictures it shows: width, height.
static PICTURE: AtomicU64 = AtomicU64::new(0);
/// Somebody moves it or pulls at its edge.
static MOVED: AtomicBool = AtomicBool::new(false);
/// Where it was as an ordinary window.
static BEFORE: Mutex<Option<RECT>> = Mutex::new(None);

const ORDINARY: u32 = WS_OVERLAPPEDWINDOW;
const BARE: u32 = WS_POPUP;

pub(super) fn imports() -> Vec<Ours> {
    const WINDOWS: &str = "ext-ms-win-rtcore-ntuser-window-ansi-l1-1-0.dll";
    vec![
        (WINDOWS, "CreateWindowExA", create as *const () as usize),
        (WINDOWS, "DefWindowProcA", procedure as *const () as usize),
        ("ext-ms-win-rtcore-ntuser-window-l1-1-0.dll", "ShowWindow", show as *const () as usize),
    ]
}

/// Who gets the messages for keys and the mouse. Before the game runs.
pub(super) fn tell(messages: Messages) {
    let _ = MESSAGES.set(messages);
}

/// What the engine calls once a frame to say that its first thread goes on. When nobody has for half a minute, another thread of its own ends the game.
static GOES_ON: OnceLock<extern "C" fn()> = OnceLock::new();

/// # Safety
/// `base` is where the build all of this is for is mapped.
pub(super) unsafe fn watched(base: usize) {
    const SAYS_SO: usize = 0x221_59F0;
    // SAFETY: a function of the engine's without arguments, by contract.
    let _ = GOES_ON.set(unsafe { std::mem::transmute::<usize, extern "C" fn()>(base + SAYS_SO) });
}

/// Says it for a frame that takes long for a good reason. (Any thread may.)
pub(crate) fn goes_on() {
    GOES_ON.get().inspect(|says| says());
}

fn ours() -> Option<HWND> {
    let window = WINDOW.load(Acquire);
    (window != 0).then_some(window as HWND)
}

// ---- Where it stands ---------------------------------------------------------------------------------------------------------------------

/// Whether it is to cover the screen or to be an ordinary one: when it comes, or from now on. (The player's setting.)
pub(crate) fn covers(whole: bool) {
    BEGINS_WHOLE.store(whole, Release);
    if let Some(window) = ours() {
        // (Its own thread changes it.)
        // SAFETY: a message for the game's window, without anything that would have to live until it comes.
        unsafe { PostMessageA(window, COVERS, 0, 0) };
    }
}

/// A message of ours: it is to be as [`covers`] says.
const COVERS: u32 = WM_APP + 0x850;

/// Presses a key and lets it go, the way Windows tells the window of it. (For scenes.)
pub(crate) fn press(vk: u8) {
    const GONE_UP: isize = 0b11 << 30;
    let Some(window) = ours() else { return };
    // SAFETY: a plain question, and messages for the game's window.
    unsafe {
        let scan = MapVirtualKeyW(vk.into(), MAPVK_VK_TO_VSC_EX);
        let key = 1 | (scan as isize & 0xff) << 16 | isize::from(scan >> 8 != 0) << 24;
        // (F10 is one of the system's keys, as those are that go down with Alt.)
        let (down, up) = if vk == VK_F10 as u8 { (WM_SYSKEYDOWN, WM_SYSKEYUP) } else { (WM_KEYDOWN, WM_KEYUP) };
        PostMessageA(window, down, vk.into(), key);
        PostMessageA(window, up, vk.into(), key | GONE_UP);
    }
}

fn size(r: &RECT) -> [i32; 2] {
    [r.right - r.left, r.bottom - r.top]
}

/// `[width, height]` made smaller to lie in `room`, its shape kept.
fn within(size: [i32; 2], room: [i32; 2]) -> [i32; 2] {
    let [w, h] = size.map(|n| i64::from(n.max(1)));
    let [across, down] = room.map(|n| i64::from(n.max(1)));
    if w <= across && h <= down {
        return size;
    }
    let made = if w * down > h * across { [across, h * across / w] } else { [w * down / h, down] };
    made.map(|n| n.max(1) as i32)
}

/// Where an ordinary window stands whose inside is as large as the pictures, or as large as `work` (what the taskbar leaves of the screen) has
/// room for: in the middle. `frame`: what its edges and its title take.
fn place(picture: [i32; 2], work: &RECT, frame: [i32; 2]) -> RECT {
    let room = size(work);
    let inside = within(picture, [room[0] - frame[0], room[1] - frame[1]]);
    let [w, h] = [inside[0] + frame[0], inside[1] + frame[1]];
    let (left, top) = (work.left + (room[0] - w) / 2, work.top + (room[1] - h) / 2);
    RECT { left, top, right: left + w, bottom: top + h }
}

/// A screen: all of it, and what the taskbar leaves of it.
fn screen(of: HWND, otherwise: u32) -> (HMONITOR, RECT, RECT) {
    // SAFETY: plain questions; the answer goes into a structure that says its size.
    unsafe {
        let monitor = MonitorFromWindow(of, otherwise);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        GetMonitorInfoW(monitor, &mut info);
        (monitor, info.rcMonitor, info.rcWork)
    }
}

/// How a screen shows its pictures now, if Windows knows.
fn mode_of(monitor: HMONITOR) -> Option<DEVMODEW> {
    // SAFETY: plain questions; the answers go into structures that say their size.
    let (known, mode) = unsafe {
        let mut info: MONITORINFOEXW = std::mem::zeroed();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        let mut mode: DEVMODEW = std::mem::zeroed();
        mode.dmSize = size_of::<DEVMODEW>() as u16;
        let known = GetMonitorInfoW(monitor, (&raw mut info).cast()) != 0 && EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) != 0;
        (known, mode)
    };
    known.then_some(mode)
}

/// How many pictures a second a screen shows, if Windows knows.
fn refresh_of(monitor: HMONITOR) -> Option<u32> {
    // (0 and 1 are Windows' names for whatever the screen likes.)
    mode_of(monitor).map(|mode| mode.dmDisplayFrequency).filter(|&hz| hz > 1)
}

/// Width and height of the screen the window will be on, in its own pixels.
pub(crate) fn screen_size() -> Option<(u32, u32)> {
    let mode = mode_of(screen(std::ptr::null_mut(), MONITOR_DEFAULTTOPRIMARY).0)?;
    Some((mode.dmPelsWidth, mode.dmPelsHeight)).filter(|&(w, h)| w > 0 && h > 0)
}

/// Looks whether it is on another screen than before; `anew`: the screens themselves have changed.
fn look_at_screen(window: HWND, anew: bool) {
    // SAFETY: a plain question.
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    if SHOWN_ON.swap(monitor as isize, AcqRel) == monitor as isize && !anew {
        return;
    }
    let hz = refresh_of(monitor).unwrap_or(0);
    // (As it comes, it is on the screen the settings were told of before.)
    if REFRESH.swap(hz, AcqRel) != hz && ours().is_some() {
        crate::settings::screen_changed();
    }
}

fn picture() -> [i32; 2] {
    let packed = PICTURE.load(Acquire);
    [(packed >> 32) as i32, packed as u32 as i32]
}

fn ordinary_place(of: HWND) -> RECT {
    let mut frame = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: a plain question.
    unsafe { AdjustWindowRectEx(&mut frame, ORDINARY, 0, 0) };
    place(picture(), &screen(of, MONITOR_DEFAULTTOPRIMARY).2, size(&frame))
}

fn move_to(window: HWND, r: &RECT, more: SET_WINDOW_POS_FLAGS) {
    let [w, h] = size(r);
    // SAFETY: the game's window, on its thread or asked of it.
    unsafe { SetWindowPos(window, std::ptr::null_mut(), r.left, r.top, w, h, SWP_NOZORDER | SWP_NOOWNERZORDER | more) };
}

/// The screen it is on, and where that lies.
fn its_screen(window: HWND) -> (isize, [i32; 4]) {
    let (monitor, r, _) = screen(window, MONITOR_DEFAULTTONEAREST);
    (monitor as isize, [r.left, r.top, r.right, r.bottom])
}

/// Lets it cover the screen it is on.
fn cover(window: HWND, more: SET_WINDOW_POS_FLAGS) {
    let on = its_screen(window);
    // (Before it moves: that brings messages which ask for it.)
    *lock(&SCREEN) = on;
    let [left, top, right, bottom] = on.1;
    move_to(window, &RECT { left, top, right, bottom }, more);
}

/// (Nothing can be done about where it stands then: Windows brings it back as it was.)
fn is_small(window: HWND) -> bool {
    // SAFETY: a plain question.
    unsafe { IsIconic(window) != 0 }
}

/// Whether some of a place is on a screen there is.
fn on_a_screen(r: &RECT) -> bool {
    // SAFETY: a plain question.
    unsafe { !MonitorFromRect(r, MONITOR_DEFAULTTONULL).is_null() }
}

/// From the one way to the other. On the window's thread.
fn change(window: HWND, whole: bool) {
    let style = |style: u32| {
        // SAFETY: the game's window, on its own thread.
        unsafe { SetWindowLongPtrA(window, GWL_STYLE, (style | WS_VISIBLE) as isize) };
    };
    WHOLE.store(whole, Release);
    if whole {
        let mut now = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: as above.
        let known = unsafe { IsZoomed(window) == 0 && IsIconic(window) == 0 && GetWindowRect(window, &mut now) != 0 };
        *lock(&BEFORE) = known.then_some(now);
        style(BARE);
        cover(window, SWP_FRAMECHANGED);
    } else {
        // (The screen it was on may have gone since.)
        let before = lock(&BEFORE).take().filter(on_a_screen);
        style(ORDINARY);
        move_to(window, &before.unwrap_or_else(|| ordinary_place(window)), SWP_FRAMECHANGED);
    }
    tracing::info!("window: {}", if whole { "it covers its screen" } else { "an ordinary one" });
}

// ---- What the engine calls ---------------------------------------------------------------------------------------------------------------

/// The engine asks for a window as large as its pictures.
extern "system" fn create(
    more: u32,
    class: *const u8,
    name: *const u8,
    _style: u32,
    _x: i32,
    _y: i32,
    width: i32,
    height: i32,
    _parent: HWND,
    _menu: HMENU,
    instance: *mut c_void,
    _own: *const c_void,
) -> HWND {
    PICTURE.store(u64::from(width as u32) << 32 | u64::from(height as u32), Release);
    let whole = BEGINS_WHOLE.load(Acquire);
    let at = if whole { screen(std::ptr::null_mut(), MONITOR_DEFAULTTOPRIMARY).1 } else { ordinary_place(std::ptr::null_mut()) };
    let [w, h] = size(&at);
    let style = if whole { BARE } else { ORDINARY };
    let none = std::ptr::null_mut();
    // SAFETY: the engine's class and name; a window of the thread that asks for it.
    let window = unsafe { CreateWindowExA(more, class, name, style, at.left, at.top, w, h, none, none, instance, std::ptr::null()) };
    if !window.is_null() {
        WHOLE.store(whole, Release);
        *lock(&SCREEN) = its_screen(window);
        // (Before anybody can ask for it.)
        look_at_screen(window, true);
        WINDOW.store(window as isize, Release);
        tracing::info!("window: {w}x{h} at {},{} for pictures of {width}x{height}; {}", at.left, at.top, if whole { "it covers its screen" } else { "an ordinary one" });
    }
    window
}

/// (It is shown, and comes to the front, however the engine wishes to show it.)
extern "system" fn show(window: HWND, _how: i32) -> i32 {
    // SAFETY: the engine's window.
    unsafe {
        let was = ShowWindow(window, SW_SHOW);
        SetForegroundWindow(window);
        crate::panels::waiting::over();
        super::on_top::shown(window);
        was
    }
}

/// All messages for windows of the engine's.
extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let answer = if ours() == Some(window) { looked_at(window, message, wparam, lparam) } else { None };
    // SAFETY: as Windows gave them.
    answer.unwrap_or_else(|| unsafe { DefWindowProcA(window, message, wparam, lparam) })
}

/// What a message asks for that Windows would not do, or not so.
#[derive(Debug, PartialEq)]
enum Wish {
    End,
    /// Alt+Enter, and what else comes of that key while it is down.
    Change,
    /// It would do harm: Alt or F10 alone, or a click on the title's right or left end, opens a menu and holds the thread until something closes it. The
    /// engine takes a thread that is held for half a minute for a dead one ([`GOES_ON`]).
    Nothing,
}

/// In what comes with a key: it was down already.
const STILL_DOWN: isize = 1 << 30;
/// Live diagnostic capture hotkey (`LARP_CAPTURE=<folder>`).
const F6: usize = 0x75;
/// The key for looking through the eyes of the person played.
const F7: usize = 0x76;
/// The name of a timer.
const HELD: usize = 0x850;

fn wish(message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<Wish> {
    const ALT: isize = 1 << 29;
    const ENTER: usize = 13;
    const SC_SCREENSAVE: u32 = 0xF140;
    /// (Windows' own name for what a click on the taskbar asks for.)
    const WM_POPUPSYSTEMMENU: u32 = 0x0313;
    match message {
        WM_CLOSE | WM_DESTROY => Some(Wish::End),
        WM_SYSCOMMAND => match (wparam & 0xFFF0) as u32 {
            SC_CLOSE => Some(Wish::End),
            SC_KEYMENU | SC_MOUSEMENU | SC_SCREENSAVE | SC_MONITORPOWER => Some(Wish::Nothing),
            _ => None,
        },
        // (Two clicks on the icon close a window; one opens that menu.)
        WM_NCLBUTTONDOWN if wparam as u32 == HTSYSMENU => Some(Wish::Nothing),
        WM_NCRBUTTONDOWN | WM_NCRBUTTONUP | WM_POPUPSYSTEMMENU => Some(Wish::Nothing),
        WM_SYSKEYDOWN if wparam == ENTER && lparam & (ALT | STILL_DOWN) == ALT => Some(Wish::Change),
        WM_SYSKEYDOWN | WM_SYSCHAR if wparam == ENTER && lparam & ALT != 0 => Some(Wish::Nothing),
        _ => None,
    }
}

fn looked_at(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    match wish(message, wparam, lparam) {
        Some(Wish::End) => {
            super::ending::end("the window was closed");
            return Some(0);
        }
        Some(Wish::Change) => {
            change(window, !WHOLE.load(Acquire));
            return Some(0);
        }
        Some(Wish::Nothing) => return Some(0),
        None => {}
    }
    if message == COVERS {
        let whole = BEGINS_WHOLE.load(Acquire);
        if whole != WHOLE.load(Acquire) {
            change(window, whole);
        }
        return Some(0);
    }
    if crate::panels::message(message, wparam, lparam) {
        return Some(0);
    }
    if message == WM_KEYDOWN && wparam == F6 && lparam & STILL_DOWN == 0 {
        crate::render::capture_diag();
    }
    if message == WM_KEYDOWN && wparam == F7 && lparam & STILL_DOWN == 0 {
        crate::settings::change_first_person();
    }
    if let Some(answer) = MESSAGES.get().and_then(|messages| messages(window, message, wparam, lparam)) {
        return Some(answer);
    }
    if matches!(message, WM_DISPLAYCHANGE | WM_WINDOWPOSCHANGED) && !is_small(window) {
        look_at_screen(window, message == WM_DISPLAYCHANGE);
    }
    let whole = WHOLE.load(Acquire);
    match message {
        // (All of it is painted anew with every frame.)
        WM_ERASEBKGND => return Some(1),
        WM_DISPLAYCHANGE | WM_DPICHANGED if whole && !is_small(window) => cover(window, SWP_NOACTIVATE),
        // SAFETY: Windows sends the place it proposes along.
        WM_DPICHANGED if !whole && lparam != 0 => move_to(window, unsafe { &*(lparam as *const RECT) }, SWP_NOACTIVATE),
        // Somebody moved it to another screen; or it comes back, and its screen is as large as that no longer.
        WM_WINDOWPOSCHANGED if whole && !is_small(window) => {
            let before = *lock(&SCREEN);
            if its_screen(window) != before {
                cover(window, SWP_NOACTIVATE);
            }
        }
        // Windows holds this thread for as long as somebody moves an ordinary window or pulls at its edge. Meanwhile it says that it goes on.
        WM_ENTERSIZEMOVE => {
            MOVED.store(true, Release);
            // SAFETY: a plain call for the game's window, on its own thread.
            unsafe { SetTimer(window, HELD, 1000, None) };
        }
        WM_EXITSIZEMOVE => {
            MOVED.store(false, Release);
            // SAFETY: as above.
            unsafe { KillTimer(window, HELD) };
        }
        WM_TIMER if wparam == HELD => {
            goes_on();
            return Some(0);
        }
        _ => {}
    }
    None
}

// ---- What the renderer asks --------------------------------------------------------------------------------------------------------------

/// The game's window, if there is one yet.
pub(crate) fn handle() -> Option<usize> {
    ours().map(|window| window as usize)
}

pub(crate) fn lives(window: usize) -> bool {
    // SAFETY: Windows takes any number for a window.
    unsafe { IsWindow(window as HWND) != 0 }
}

/// How large the inside of a window is. None: it is minimised, or somebody pulls at the game's just now and it has another size every moment.
pub(crate) fn inside(window: usize) -> Option<[u32; 2]> {
    if MOVED.load(Acquire) && WINDOW.load(Acquire) == window as isize {
        return None;
    }
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: a plain question; Windows takes any number for a window. (Of a minimised one nothing is left.)
    let known = unsafe { GetClientRect(window as HWND, &mut r) } != 0;
    let [w, h] = size(&r).map(|n| n.max(0) as u32);
    (known && w > 0 && h > 0).then_some([w, h])
}

/// It shows pictures of this size from here on.
pub(crate) fn shows([width, height]: [u32; 2]) {
    PICTURE.store(u64::from(width) << 32 | u64::from(height), Release);
}

/// How many pictures a second the screen it is on shows; before there is a window, the one it will be on.
pub(crate) fn refresh() -> Option<u32> {
    match ours() {
        Some(_) => Some(REFRESH.load(Acquire)).filter(|&hz| hz > 0),
        None => refresh_of(screen(std::ptr::null_mut(), MONITOR_DEFAULTTOPRIMARY).0),
    }
}

/// Whether it covers its screen.
pub(crate) fn whole() -> bool {
    WHOLE.load(Acquire)
}

/// Whether it is the one in front.
pub(crate) fn in_front() -> bool {
    // SAFETY: a plain question.
    ours().is_some_and(|window| unsafe { GetForegroundWindow() } == window)
}

/// Whether pictures of this size are larger than its screen. (Windows then has to make them smaller itself.)
pub(crate) fn larger_than_screen([width, height]: [u32; 2]) -> bool {
    let Some(window) = ours() else { return false };
    let [w, h] = size(&screen(window, MONITOR_DEFAULTTONEAREST).1).map(|n| n.max(0) as u32);
    w > 0 && h > 0 && (width > w || height > h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    #[test]
    fn an_ordinary_window_has_room_for_the_picture_or_for_as_much_as_there_is() {
        assert_eq!(within([1280, 720], [2560, 1440]), [1280, 720]);
        assert_eq!(within([3840, 2160], [2560, 1400]), [2488, 1400]);
        assert_eq!(within([3840, 2160], [1000, 1400]), [1000, 562]);
        assert_eq!(within([0, 0], [100, 100]), [0, 0]);
        let at = |r: RECT| [r.left, r.top, r.right, r.bottom];
        // In the middle of what the taskbar leaves; the frame comes on top of the picture.
        assert_eq!(at(place([1280, 720], &rect(0, 0, 2560, 1400), [16, 40])), [632, 320, 1928, 1080]);
        // As large as the screen: smaller, with its shape kept.
        assert_eq!(at(place([2560, 1440], &rect(100, 0, 2660, 1400), [16, 40])), [163, 0, 2596, 1400]);
    }

    #[test]
    fn a_screen_says_how_many_pictures_a_second_it_shows() {
        // (Which number that is, is the PC's; a screen that does not say it, or none, is nothing to count on.)
        assert!(refresh().is_none_or(|hz| (2..=1000).contains(&hz)), "{:?}", refresh());
        assert_eq!(refresh_of(std::ptr::null_mut()), None);
        let [w, h] = size(&screen(std::ptr::null_mut(), MONITOR_DEFAULTTOPRIMARY).1);
        // (In a test Windows may tell the rectangle in larger units than the screen's pixels.)
        assert!(screen_size().is_none_or(|(sw, sh)| sw >= w as u32 && sh >= h as u32), "{:?} {w}x{h}", screen_size());
    }

    #[test]
    fn a_window_has_no_size_while_it_is_minimised_or_somebody_pulls_at_it() {
        let name: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let none = std::ptr::null_mut();
        // SAFETY: a plain creation, with a class of the system's.
        let window = unsafe { CreateWindowExW(0, name.as_ptr(), std::ptr::null(), WS_POPUP, 0, 0, 320, 180, none, none, none, std::ptr::null()) };
        assert!(!window.is_null(), "{}", std::io::Error::last_os_error());
        let of = || inside(window as usize);
        assert_eq!(of(), Some([320, 180]));
        // (Nothing but the game's own window is told from this.)
        let before = WINDOW.swap(window as isize, AcqRel);
        MOVED.store(true, Release);
        assert_eq!(of(), None);
        WINDOW.store(before, Release);
        assert_eq!(of(), Some([320, 180]));
        MOVED.store(false, Release);
        // SAFETY: a window of this thread's.
        unsafe { ShowWindow(window, SW_SHOWMINNOACTIVE) };
        assert_eq!(of(), None);
        // SAFETY: as above.
        unsafe { DestroyWindow(window) };
        assert_eq!(of(), None);
    }

    #[test]
    fn a_place_no_screen_shows_is_none_to_go_back_to() {
        let all = screen(std::ptr::null_mut(), MONITOR_DEFAULTTOPRIMARY).1;
        assert!(on_a_screen(&rect(all.left + 10, all.top + 10, all.left + 700, all.top + 500)));
        assert!(!on_a_screen(&rect(-30_000, -30_000, -29_000, -29_500)));
    }

    #[test]
    fn messages_are_told_apart() {
        const ALT: isize = 1 << 29;
        let of = |message, wparam: u32, lparam| wish(message, wparam as usize, lparam);
        assert_eq!(of(WM_CLOSE, 0, 0), Some(Wish::End));
        // (Windows uses the lowest four bits itself.)
        assert_eq!(of(WM_SYSCOMMAND, SC_CLOSE | 3, 0), Some(Wish::End));
        assert_eq!(of(WM_SYSCOMMAND, SC_KEYMENU, 0), Some(Wish::Nothing));
        assert_eq!(of(WM_SYSCOMMAND, SC_MINIMIZE, 0), None);
        // What holds the thread until a key or a click ends it.
        assert_eq!(of(WM_SYSCOMMAND, SC_MOUSEMENU | 3, 0), Some(Wish::Nothing));
        assert_eq!((of(WM_NCRBUTTONUP, HTCAPTION, 0), of(WM_NCLBUTTONDOWN, HTSYSMENU, 0)), (Some(Wish::Nothing), Some(Wish::Nothing)));
        assert_eq!((of(WM_NCLBUTTONDOWN, HTCAPTION, 0), of(WM_NCLBUTTONDOWN, HTCLOSE, 0)), (None, None));
        assert_eq!(of(WM_SYSKEYDOWN, 13, ALT), Some(Wish::Change));
        assert_eq!(of(WM_SYSKEYDOWN, 13, ALT | 1 << 30), Some(Wish::Nothing));
        assert_eq!(of(WM_SYSCHAR, 13, ALT), Some(Wish::Nothing));
        assert_eq!(of(WM_SYSKEYDOWN, 13, 0), None);
        assert_eq!(of(WM_KEYDOWN, 13, ALT), None);
    }
}
