//! What the host launcher hands to the mods: its inline-detour helper (as in bbc-wardrobe) and
//! a writer for pointer slots in the mapped executable (vtable slots), done here with
//! `VirtualProtect`.
//!
//! From fxceless's bbc-mods (GPL-3.0-or-later), changed; see `lib.rs`.

use std::sync::OnceLock;
use std::sync::atomic::AtomicUsize;

/// The host's inline detour: patch `target` (whose first bytes must equal `entry`, with
/// `rip_rel` listing RIP-relative instruction offsets inside them) to jump to `hook`, and store a
/// trampoline to the original in `original`.
pub type DetourFn = fn(target: usize, entry: &[u8], rip_rel: &[usize], hook: usize, original: &AtomicUsize) -> Result<(), String>;

static DETOUR: OnceLock<DetourFn> = OnceLock::new();

/// Stores the host's detour helper (once; later calls keep the first).
pub fn set_detour(detour: DetourFn) {
    let _ = DETOUR.set(detour);
}

/// Places an inline detour through the host's helper (see `set_detour`).
pub fn detour(target: usize, entry: &[u8], hook: usize, original: &AtomicUsize) -> Result<(), String> {
    match DETOUR.get() {
        Some(d) => d(target, entry, &[], hook, original),
        // Built into larp frontier: the layer's own detour (before the title runs, as the mods install).
        // SAFETY: the mods call this from their `install`, before any title code runs, with whole instructions.
        None => unsafe { larp_loader::detour(target, entry, &[], hook, original) }.map_err(|e| e.to_string()),
    }
}

/// Reads a pointer-sized slot at `addr`.
///
/// # Safety
/// `addr` must be readable (inside the mapped executable).
pub(crate) unsafe fn read_slot(addr: usize) -> usize {
    unsafe { std::ptr::read_volatile(addr as *const usize) }
}

/// Writes a pointer-sized slot at `addr` (read-only pages are unprotected for the write).
///
/// # Safety
/// `addr` must be a pointer slot inside the mapped executable, written before other threads use it.
pub(crate) unsafe fn write_slot(addr: usize, value: usize) -> Result<(), String> {
    use windows_sys::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};
    let mut old: PAGE_PROTECTION_FLAGS = 0;
    let size = std::mem::size_of::<usize>();
    if unsafe { VirtualProtect(addr as *const _, size, PAGE_READWRITE, &mut old) } == 0 {
        return Err(format!("VirtualProtect failed at {addr:#x}"));
    }
    unsafe { std::ptr::write_volatile(addr as *mut usize, value) };
    let mut ignored: PAGE_PROTECTION_FLAGS = 0;
    unsafe { VirtualProtect(addr as *const _, size, old, &mut ignored) };
    Ok(())
}
