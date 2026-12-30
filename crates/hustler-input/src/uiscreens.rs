//! The title's menu screens, looked at once a frame: for what the mouse points at ([`crate::menuhover`]), for a click on a menu's tab
//! ([`crate::menutabs`]) and for the game behind PC Config ([`crate::seethrough`]). Only with one of the three is anything of this in the title.
//!
//! The title's two loops over its screens run when a message comes, not each frame. So its message handler tells which UI systems there are,
//! and the look at them is at the entry of its per-frame input broadcaster, on the thread that updates the interface. A system or a widget may
//! be gone by then: every read here is a copy that fails where no memory is.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use larp_loader::callhook::{self, Regs};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::{menuhover, menutabs, seethrough};

/// The UI systems' message handler; `rcx` is the system.
const HANDLER: usize = 0x583_f9b0;
const HANDLER_ENTRY: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57];
const SYSTEM_VTABLE: u64 = 0x619_e180;
/// The menus' input broadcaster, a job of each frame.
const FRAME_JOB: usize = 0xca_b350;
const FRAME_JOB_ENTRY: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28];
/// A widget's bounds: x, y, width, height.
const GET_BOUNDS: usize = 0x108_abf0;
const GET_BOUNDS_ENTRY: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0x48];

static BASE: AtomicUsize = AtomicUsize::new(0);
static SYSTEMS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// When a frame last looked: milliseconds by [`clock`] and one (0: never).
static LOOKED: AtomicU64 = AtomicU64::new(0);

fn clock() -> u64 {
    static BEGAN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    BEGAN.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Where the title's image is; 0 before it is known.
pub(crate) fn base() -> u64 {
    BASE.load(Ordering::Relaxed) as u64
}

/// The screens are looked at in these frames: a question to them will be answered.
pub(crate) fn running() -> bool {
    let at = LOOKED.load(Ordering::Relaxed);
    at != 0 && clock().saturating_sub(at) < 200
}

/// Whether the code at `at` is `bytes`.
pub(crate) fn same(base: usize, at: usize, bytes: &[u8]) -> bool {
    // SAFETY: inside the title's mapped image, read only.
    unsafe { std::slice::from_raw_parts((base + at) as *const u8, bytes.len()) == bytes }
}

/// # Safety
/// `base` is where the program of this build is mapped, and nothing of it runs yet.
pub(crate) unsafe fn install(base: usize) {
    if !menutabs::enabled() && !seethrough::enabled() && !menuhover::enabled() {
        return;
    }
    if !same(base, GET_BOUNDS, &GET_BOUNDS_ENTRY) {
        tracing::warn!("menu screens: the widgets' code is not as expected; no pointing, no tab clicks, no game behind PC Config");
        return;
    }
    BASE.store(base, Ordering::Release);
    // SAFETY: the caller's; `hook_entry` compares the whole instructions it moves.
    let hooked = unsafe {
        callhook::hook_entry(base + HANDLER, &HANDLER_ENTRY, message).and_then(|()| callhook::hook_entry(base + FRAME_JOB, &FRAME_JOB_ENTRY, frame))
    };
    match hooked {
        Ok(()) => {
            // SAFETY: the caller's.
            unsafe {
                seethrough::install(base);
                menuhover::install(base);
            }
            tracing::info!("menu screens: looked at once a frame");
        }
        Err(e) => tracing::warn!("menu screens: not looked at ({e}); no pointing, no tab clicks, no game behind PC Config"),
    }
}

/// A UI system got a message: it is one.
unsafe extern "C" fn message(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let system = unsafe { (*regs).rcx };
    if !pointer(system) || u64_at(system) != BASE.load(Ordering::Relaxed) as u64 + SYSTEM_VTABLE {
        return;
    }
    let mut systems = SYSTEMS.lock().unwrap_or_else(PoisonError::into_inner);
    if !systems.contains(&system) {
        if systems.len() >= 16 {
            systems.remove(0);
        }
        systems.push(system);
    }
}

/// The screens of one entry of a system's stack: how many, and where their focus objects' wrappers are.
#[derive(Clone, Copy)]
pub(crate) struct Entry {
    pub(crate) count: u64,
    pub(crate) at: u64,
}

/// The title's image and, for each UI system, the entries of its stack, the top one first.
pub(crate) struct Screens {
    pub(crate) ui: Ui,
    pub(crate) systems: Vec<Vec<Entry>>,
}

unsafe extern "C" fn frame(_: *mut Regs) {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if BUSY.swap(true, Ordering::Acquire) {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        LOOKED.store(clock(), Ordering::Relaxed);
        let click = menutabs::asked();
        if !click && !menuhover::wants() && !seethrough::frame_wants() {
            return;
        }
        let ui = Ui { base: BASE.load(Ordering::Relaxed) as u64 };
        let known = {
            let mut known = SYSTEMS.lock().unwrap_or_else(PoisonError::into_inner);
            known.retain(|&system| u64_at(system) == ui.base + SYSTEM_VTABLE);
            known.clone()
        };
        let screens = Screens { ui, systems: known.into_iter().map(entries).collect() };
        let tab = if click { menutabs::look(&screens) } else { None };
        let on = tab.unwrap_or_else(|| menuhover::frame(&screens, click));
        if click {
            // (After the selection: the click's button is pressed in the frame after this answer.)
            menutabs::say(on);
        }
        seethrough::frame(&screens);
    });
    BUSY.store(false, Ordering::Release);
}

fn entries(system: u64) -> Vec<Entry> {
    let (depth, stack) = (u64::from(u32_at(system + 0x5c)), u64_at(system + 0x60));
    if depth > 64 || !pointer(stack) {
        return Vec::new();
    }
    (0..depth)
        .rev()
        .map(|i| u64_at(stack + i * 8))
        .filter(|&entry| pointer(entry))
        .map(|entry| Entry { count: u64::from(u32_at(entry + 0x2c)), at: u64_at(entry + 0x30) })
        .filter(|entry| (1..=64).contains(&entry.count) && pointer(entry.at))
        .collect()
}

pub(crate) fn pointer(at: u64) -> bool {
    at >= 0x1_0000 && at >> 47 == 0 && at % 4 == 0
}

/// A copy of what is at `at`, zeros where no memory is.
fn copy<const N: usize>(at: u64) -> [u8; N] {
    let (mut to, mut done) = ([0; N], 0);
    // SAFETY: a copy of this process's memory into a buffer of `N` bytes; it fails where a page is missing.
    let copied = at >= 0x1_0000 && unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const _, to.as_mut_ptr().cast(), N, &mut done) } != 0;
    if copied && done == N { to } else { [0; N] }
}

pub(crate) fn u64_at(at: u64) -> u64 {
    u64::from_le_bytes(copy(at))
}

pub(crate) fn u32_at(at: u64) -> u32 {
    u32::from_le_bytes(copy(at))
}

pub(crate) fn u16_at(at: u64) -> u16 {
    u16::from_le_bytes(copy(at))
}

pub(crate) fn u8_at(at: u64) -> u8 {
    copy::<1>(at)[0]
}

/// The title's widgets, by its image.
#[derive(Clone, Copy)]
pub(crate) struct Ui {
    pub(crate) base: u64,
}

impl Ui {
    /// An object of the title's: its class is in the image.
    pub(crate) fn object(self, at: u64) -> bool {
        pointer(at) && (self.base..self.base + 0x0c00_0000).contains(&u64_at(at))
    }

    pub(crate) fn visible(self, widget: u64) -> bool {
        self.object(widget) && u32_at(widget + 0x148) & 0x400 == 0 && u8_at(widget + 0x155) == 1
    }

    pub(crate) fn children(self, widget: u64) -> Vec<u64> {
        let (count, children) = (u64::from(u32_at(widget + 0x16c)), u64_at(widget + 0x170));
        if count > 512 || !pointer(children) { Vec::new() } else { (0..count).map(|i| u64_at(children + i * 8)).collect() }
    }

    pub(crate) fn visible_children(self, widget: u64) -> Vec<u64> {
        let (count, children) = (u64::from(u32_at(widget + 0x16c)), u64_at(widget + 0x170));
        if count > 256 || !pointer(children) {
            return Vec::new();
        }
        (0..count).map(|i| u64_at(children + i * 8)).filter(|&child| self.visible(child)).collect()
    }

    pub(crate) fn bounds(self, widget: u64) -> Option<[f32; 4]> {
        #[repr(C, align(16))]
        struct Rect([f32; 4]);
        // The title's function walks up to the top: all of the way has to be there.
        let mut at = widget;
        for _ in 0..32 {
            if !self.object(at) {
                return None;
            }
            let parent = u64_at(at + 0x70);
            if parent == 0 || parent == at {
                let mut rect = Rect([0.0; 4]);
                // SAFETY: the title's own function, its entry checked at install, on a widget that was there just now, on the interface's thread.
                unsafe {
                    let get: unsafe extern "C" fn(u64, *mut [f32; 4]) = std::mem::transmute(self.base as usize + GET_BOUNDS);
                    get(widget, &mut rect.0);
                }
                return (rect.0.iter().all(|v| v.is_finite()) && rect.0[2] > 1e-4 && rect.0[3] > 1e-4).then_some(rect.0);
            }
            at = parent;
        }
        None
    }

    /// The topmost widget of each screen of `entry`, with whether that screen has the focus.
    pub(crate) fn tops(self, entry: Entry) -> Vec<(u64, bool)> {
        let of = |i: u64| {
            let wrapper = u64_at(entry.at + i * 8);
            let object = Some(u64_at(wrapper)).filter(|&object| pointer(wrapper) && self.object(object))?;
            let focus = u64_at(object + 0x48);
            let holder = Some(u64_at(object + 0x30)).filter(|&holder| pointer(holder))?;
            let mut widget = Some(u64_at(holder + 0x10)).filter(|&widget| self.visible(widget))?;
            for _ in 0..16 {
                let parent = u64_at(widget + 0x70);
                if !pointer(parent) || parent == widget {
                    break;
                }
                widget = parent;
            }
            Some((widget, pointer(focus) && u8_at(focus + 0x20) != 0))
        };
        (0..entry.count).filter_map(of).collect()
    }
}

/// Whether `rect` holds the point.
pub(crate) fn holds(rect: [f32; 4], [px, py]: [f32; 2]) -> bool {
    let [x, y, w, h] = rect;
    (x..=x + w).contains(&px) && (y..=y + h).contains(&py)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_not_there_reads_as_nothing() {
        let value = 0x1122_3344_5566_7788_u64;
        let at = std::ptr::from_ref(&value) as u64;
        assert_eq!((u64_at(at), u32_at(at), u8_at(at)), (value, 0x5566_7788, 0x88));
        for gone in [0, 8, 0xffff, 0x7fff_ffff_0000, u64::MAX] {
            assert_eq!((u64_at(gone), u32_at(gone), u8_at(gone)), (0, 0, 0));
        }
        let ui = Ui { base: 0x1_4000_0000 };
        assert!(!ui.object(at) && !ui.visible(at) && ui.bounds(at).is_none());
        assert!(entries(at).is_empty() && ui.tops(Entry { count: 3, at }).is_empty());
    }
}
