// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Tequila / Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! No VRAM backing behind the dead console RTAS builder scratch buffer (`LARP_PC_RAY_SCRATCH=0` restores backing).
//!
//! The engine allocates one 64 MiB (40 MiB on smaller console) UAV-only scratch buffer for its console RTAS builder
//! and passes its address to the build functions. Our PC renderer replaces those builders (`super::rays`) and uses
//! its own shared scratch bench, so nothing ever reads or writes this buffer. Leaving it unbacked saves 40–64 MiB
//! of pure VRAM on all GPUs while keeping the engine's buffer object and virtual address intact.
use std::sync::OnceLock;

use super::State;
use crate::render::buffers::Buffers;
use crate::render::space::Space;
use crate::title::get;

/// Global pointer where the engine keeps the console RTAS builder scratch buffer object.
const KEPT: usize = 0x842_07B0;
/// Console builder scratch buffer sizes (engine function at `+0x7_5420`).
const SIZES: [u64; 2] = [64 << 20, 40 << 20];
/// 4-byte raw UAV-only GPU buffer descriptor fields.
const STRIDE: u16 = 4;
const BIND: u16 = 0x80;
const FLAGS: u16 = 0x1381;

fn enabled_from(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// `LARP_PC_RAY_SCRATCH=0`: back the buffer with VRAM like any other buffer.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = enabled_from(std::env::var("LARP_PC_RAY_SCRATCH").ok().as_deref());
        if !on {
            tracing::info!("PC renderer: console RTAS scratch buffer keeps VRAM backing (LARP_PC_RAY_SCRATCH=0)");
        }
        on
    })
}

/// Whether `object` is the dead console RTAS scratch buffer and was left unbacked.
///
/// # Safety
/// `object` is a live engine buffer object for the duration of the call.
pub(super) unsafe fn left_bare(s: &State, object: usize) -> bool {
    // SAFETY: the caller's, and a live engine global variable.
    on() && unsafe { bare(object, || get(s.base + KEPT), &s.r.space, &s.buffers) }
}

/// # Safety
/// As [`left_bare`].
unsafe fn bare(object: usize, kept: impl FnOnce() -> usize, space: &Space, buffers: &Buffers) -> bool {
    // SAFETY: the caller's.
    let Some((address, len)) = (unsafe { looks_right(object) }) else { return false };
    if kept() != object || !Space::holds(address, len) || space.in_arena(address) || space.any_shown(address, len) {
        return false;
    }
    // Release any previous backing if this buffer object address was reused.
    buffers.released(object);
    tracing::info!(
        "PC renderer: {} MiB dead console RTAS scratch at {address:#x} left unbacked (LARP_PC_RAY_SCRATCH=0 disables)",
        len >> 20,
    );
    true
}

/// Validates exact stride, size, bind, and memory flags of the engine's console RTAS scratch buffer.
///
/// # Safety
/// As [`left_bare`].
unsafe fn looks_right(object: usize) -> Option<(u64, u64)> {
    // SAFETY: the caller's.
    unsafe {
        let stride = get::<u16>(object + 0xc) & 0xfff;
        let len = u64::from(get::<u32>(object + 8)) * u64::from(stride);
        let right = stride == STRIDE && SIZES.contains(&len) && get::<u16>(object + 0xe) == BIND && get::<u16>(object + 0x10) == FLAGS;
        right.then(|| (get(object + 0x18), len))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering::Relaxed;

    use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

    use super::*;
    use crate::render::testgpu::Gpu;

    fn object(address: u64, len: u64, stride: u16, bind: u16, flags: u16) -> Box<[u64; 9]> {
        let mut o = Box::new([0u64; 9]);
        o[1] = len / u64::from(stride) | u64::from(stride) << 32 | u64::from(bind) << 48;
        o[2] = u64::from(flags);
        o[3] = address;
        o
    }

    fn at(o: &[u64; 9]) -> usize {
        o.as_ptr() as usize
    }

    #[test]
    fn env_switch_defaults_on_and_honors_disable() {
        assert!([None, Some(""), Some("1"), Some("on")].into_iter().all(enabled_from));
        assert!([Some("0"), Some("off"), Some("FALSE"), Some(" no ")].into_iter().all(|v| !enabled_from(v)));
    }

    #[test]
    fn only_what_looks_as_it_always_does_is_taken_for_it() {
        const AT: u64 = 0x18_57be_0000;
        // SAFETY: objects of the test's.
        let looks = |o: Box<[u64; 9]>| unsafe { looks_right(at(&o)) };
        assert_eq!(looks(object(AT, 64 << 20, 4, BIND, FLAGS)), Some((AT, 64 << 20)));
        assert_eq!(looks(object(AT, 40 << 20, 4, BIND, FLAGS)), Some((AT, 40 << 20)));
        for other in [
            object(AT, 63 << 20, 4, BIND, FLAGS),
            object(AT, 64 << 20, 16, BIND, FLAGS),
            object(AT, 64 << 20, 4, BIND | 8, FLAGS),
            object(AT, 64 << 20, 4, BIND, FLAGS | 2),
        ] {
            assert_eq!(looks(other), None);
        }
    }

    #[test]
    fn it_has_an_address_without_memory_and_all_others_have_both() {
        let Some(gpu) = Gpu::get() else { return };
        const LEN: u64 = 64 << 20;
        // SAFETY: a reservation of the test's own.
        let memory = unsafe { VirtualAlloc(None, LEN as usize, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!memory.is_null());
        let address = memory as u64;
        let space = Arc::new(Space::new(&gpu.device).expect("the space"));
        let buffers = Buffers::new(space.clone(), Box::new(|_| {}), Box::new(|_, _| {}));
        let (it, twin) = (object(address, LEN, 4, BIND, FLAGS), object(address, LEN, 4, BIND, FLAGS));
        let backed = || space.counts.backed.load(Relaxed);

        // SAFETY: objects of the test's, here and below.
        unsafe {
            assert!(bare(at(&it), || at(&it), &space, &buffers));
            assert_eq!(backed(), 0);
            assert!(space.place_of_any(address).is_some() && space.va(address) != 0 && !space.backed(address, 4));

            // Matching shape at another slot or before KEPT is written still gets backed normally.
            assert!(!bare(at(&twin), || at(&it), &space, &buffers) && !bare(at(&twin), || 0, &space, &buffers));
            buffers.created(at(&twin));
            assert!(space.backed(address, LEN) && backed() == LEN);

            // Reusing an object that had backing releases it cleanly when matched as the scratch buffer.
            buffers.released(at(&twin));
            buffers.created(at(&it));
            assert!(bare(at(&it), || at(&it), &space, &buffers));
            assert!(buffers.all().is_empty(), "nobody holds memory any more");
        }
        drop((buffers, space));
        // SAFETY: the test's own reservation, which nobody uses any more.
        unsafe { VirtualFree(memory, 0, MEM_RELEASE).expect("given back") };
    }
}
