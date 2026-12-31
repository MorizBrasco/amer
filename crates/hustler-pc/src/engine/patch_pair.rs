// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Verified startup changes. Rollback adapted from LMB v0.9.0 async_order_ring.rs (GPL-3.0-or-later).

pub(super) struct SavedPatch {
    pub(super) addr: usize,
    pub(super) orig: Vec<u8>,
}

impl SavedPatch {
    /// Restores the original code bytes at `addr` and verifies the readback matches.
    ///
    /// # Safety
    /// Called only pre-title on the single installing thread when rolling back a failed transaction.
    pub(super) unsafe fn restore(&self) -> Result<(), String> {
        use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
        use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let len = self.orig.len();
        if len == 0 {
            return Ok(());
        }
        unsafe {
            let mut old = 0u32;
            if VirtualProtect(self.addr as *const _, len, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
                return Err(format!("VirtualProtect RWX failed at {:#x}", self.addr));
            }
            std::ptr::copy_nonoverlapping(self.orig.as_ptr(), self.addr as *mut u8, len);
            let prot_ok = VirtualProtect(self.addr as *const _, len, old, &mut old) != 0;
            let flush_ok =
                FlushInstructionCache(GetCurrentProcess(), self.addr as *const _, len) != 0;
            let readback = std::slice::from_raw_parts(self.addr as *const u8, len);
            if readback != self.orig.as_slice() {
                return Err(format!(
                    "byte restoration verify mismatch at {:#x}",
                    self.addr
                ));
            }
            if !prot_ok || !flush_ok {
                return Err(format!(
                    "post-restore finalize failed at {:#x} (prot_ok={prot_ok}, flush_ok={flush_ok})",
                    self.addr
                ));
            }
        }
        Ok(())
    }
}

/// Both byte ranges must match before either write. A refused write is optional,
/// but a failure to restore a partially installed pair must stop title startup.
///
/// # Safety
/// Both sites are in the verified, idle image. Each write changes only the
/// specified bytes and leaves the site untouched on failure.
pub(super) unsafe fn apply(
    base: usize,
    what: &str,
    sites: [(usize, &[u8]); 2],
    mut write: impl FnMut(usize, usize, &[u8]) -> Result<(), String>,
) -> Result<(), String> {
    for (rva, old) in sites {
        if !super::image::matches(base, rva, old) {
            tracing::warn!("{what}: unexpected bytes at title+{rva:#x}, keeping original code");
            return Ok(());
        }
    }
    for (i, (rva, old)) in sites.into_iter().enumerate() {
        if let Err(why) = write(i, base + rva, old) {
            if i == 1 {
                let (first, bytes) = sites[0];
                let saved = SavedPatch {
                    addr: base + first,
                    orig: bytes.to_vec(),
                };
                // SAFETY: the first write succeeded, and no title thread is running.
                unsafe { saved.restore() }
                    .map_err(|e| format!("{what}: {why}, rollback failed: {e}"))?;
            }
            tracing::warn!("{what}: {why}, keeping original code");
            return Ok(());
        }
    }
    tracing::info!("{what}: installed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sites_are_checked_first_and_a_refused_second_write_restores_the_first() {
        let mut code = [1u8, 2, 3, 4];
        let base = code.as_mut_ptr() as usize;
        let sites: [(usize, &[u8]); 2] = [(0, &[1, 2]), (2, &[3, 4])];
        for byte in 0..code.len() {
            code[byte] ^= 1;
            // SAFETY: reads only the test array.
            unsafe { apply(base, "test", sites, |_, _, _| panic!("unexpected write")) }.unwrap();
            code[byte] ^= 1;
        }
        // SAFETY: no other thread can access the test array.
        unsafe {
            apply(base, "test", sites, |i, at, _| {
                if i == 1 {
                    return Err("refused".into());
                }
                (at as *mut u8).write(42);
                Ok(())
            })
        }
        .unwrap();
        assert_eq!(code, [1, 2, 3, 4]);
    }
}
