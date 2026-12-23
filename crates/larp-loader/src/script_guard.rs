// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).

//! Series X 1.0.2.1 script interpreter null-reference guard.
//!
//! Certain scripts read an 8-, 16-, or 32-bit field through an uninitialized
//! reference (address < 64 KiB, where nothing is ever mapped). At the five
//! exact RAGE script interpreter load instructions below, this VEH guard
//! supplies `0` in `rdx` and advances `rip` past the load so the script
//! continues instead of terminating the title. Every other exception proceeds
//! through the normal crash handler.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use windows_sys::Win32::Foundation::EXCEPTION_ACCESS_VIOLATION;
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, EXCEPTION_RECORD, ReadProcessMemory,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const TITLE_HASH: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Exact `(rva, opcode_bytes)` pairs for the five interpreter loads
/// (`mov`/`movzx`/`movsx edx, [rdx]`) that feed `mov [rcx-8], edx`.
const LOADS: [(usize, &[u8]); 5] = [
    (0x3de4412, &[0x0f, 0xbe, 0x12]),
    (0x3de45d8, &[0x0f, 0xb6, 0x12]),
    (0x3de475c, &[0x0f, 0xbf, 0x12]),
    (0x3de4ae7, &[0x0f, 0xb7, 0x12]),
    (0x3de5030, &[0x8b, 0x12]),
];
const NEVER_MAPPED: u64 = 0x1_0000;

static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);

fn read_bytes<const N: usize>(address: usize) -> Option<[u8; N]> {
    let mut bytes = [0u8; N];
    let mut copied = 0usize;
    // SAFETY: ReadProcessMemory validates the source address range; destination is a live N-byte array.
    let ok = unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const _,
            bytes.as_mut_ptr().cast(),
            N,
            &mut copied,
        )
    };
    (ok != 0 && copied == N).then_some(bytes)
}

/// Enables the guard for a mapped Series X 1.0.2.1 title image whose bytes at
/// the five known RVAs match the expected load opcodes.
pub fn enable_script_guard(hash: &str, base: usize) -> bool {
    let enabled = hash == TITLE_HASH
        && base != 0
        && LOADS.iter().all(|&(rva, code)| {
            let Some(at) = base.checked_add(rva) else {
                return false;
            };
            match code.len() {
                2 => read_bytes::<2>(at).is_some_and(|b| b == code),
                _ => read_bytes::<3>(at).is_some_and(|b| b == code),
            }
        });
    TITLE_BASE.store(if enabled { base } else { 0 }, Ordering::Relaxed);
    enabled
}

pub(crate) fn recover(fault: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    let base = TITLE_BASE.load(Ordering::Relaxed);
    if base == 0 || !recover_for(base, fault, ctx) {
        return false;
    }
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            address = format_args!("{:#x}", fault.ExceptionInformation[1]),
            "script: a read through an empty reference gave 0 instead of ending the title (said once)"
        );
    }
    true
}

fn recover_for(base: usize, fault: &EXCEPTION_RECORD, ctx: &mut CONTEXT) -> bool {
    if fault.ExceptionCode != EXCEPTION_ACCESS_VIOLATION
        || fault.ExceptionFlags != 0
        || fault.NumberParameters != 2
        || fault.ExceptionInformation[0] != 0
        || fault.ExceptionInformation[1] as u64 != ctx.Rdx
        || ctx.Rdx >= NEVER_MAPPED
    {
        return false;
    }
    let Some(&(_, code)) = LOADS.iter().find(|(rva, _)| (base + rva) as u64 == ctx.Rip) else {
        return false;
    };
    ctx.Rdx = 0;
    ctx.Rip += code.len() as u64;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_load_through_an_empty_reference_reads_zero() {
        let first = LOADS[0].0;
        let mut image = vec![0u8; LOADS[4].0 - first + 3];
        for (rva, code) in LOADS {
            image[rva - first..][..code.len()].copy_from_slice(code);
        }
        let base = image.as_ptr() as usize - first;
        assert!(!enable_script_guard("other image", base));
        assert!(!enable_script_guard(TITLE_HASH, 0));
        assert!(enable_script_guard(TITLE_HASH, base));

        let at = |rva: usize, address: u64| {
            // SAFETY: Windows structs contain plain integers, pointers, and byte arrays.
            let (mut f, mut c): (EXCEPTION_RECORD, CONTEXT) =
                unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
            f.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
            f.NumberParameters = 2;
            f.ExceptionInformation[1] = address as usize;
            c.Rip = (base + rva) as u64;
            c.Rdx = address;
            (f, c)
        };
        for (rva, code) in LOADS {
            let (f, mut c) = at(rva, 0x2c);
            assert!(recover(&f, &mut c));
            assert_eq!((c.Rdx, c.Rip), (0, (base + rva + code.len()) as u64));
        }
        // Rejects another instruction, a real address, a write, or mismatched register.
        let (f, mut c) = at(0x3de5032, 0x2c);
        assert!(!recover(&f, &mut c));
        let (f, mut c) = at(0x3de5030, NEVER_MAPPED);
        assert!(!recover(&f, &mut c));
        let (mut f, mut c) = at(0x3de5030, 0x2c);
        f.ExceptionInformation[0] = 1;
        assert!(!recover(&f, &mut c));
        f.ExceptionInformation[0] = 0;
        c.Rdx = 0x30;
        assert!(!recover(&f, &mut c));
        assert_eq!(c.Rip, (base + 0x3de5030) as u64);

        image[LOADS[4].0 - first] ^= 1;
        assert!(!enable_script_guard(TITLE_HASH, base));
    }
}
