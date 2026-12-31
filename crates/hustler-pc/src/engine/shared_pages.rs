// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) MochaMishu / LarpSandwich Native & Hustler contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Resolution and DLSS changes rebuild the title's lists of render targets
//! sharing 64 KiB pages. Replace only its nested equality scan, leaving page
//! placement, resource lifetimes, barrier lists and their order to the title.
//! Adapted from LarpSandwich Native (MochaMishu), engine/shared_pages.rs,
//! GPL-3.0-or-later.

use std::sync::Mutex;

use super::image;

// Include the surrounding instructions that supply the counts, use r15b
// and advance to the next target, not just the loop being replaced.
const CHECK: std::ops::Range<usize> = 0x247_4223..0x247_42B5;
const HASH: &str = "1373676c01cbc6debea340f08290ed9cda7a9333af0e27d0090a0002aa3e1a96";
const START: usize = 0x247_423D;
const END: usize = 0x247_4288;

const PAGES: usize = 1 << 16;
struct Marks {
    pages: Vec<u64>,
    bits: [u64; PAGES / 64],
}

impl Marks {
    const fn new() -> Self {
        Self {
            pages: Vec::new(),
            bits: [0; PAGES / 64],
        }
    }

    fn mark(&mut self, pages: &[u64]) -> bool {
        // Each outer target is compared with all subsequent targets. Storage
        // can be reused even within one rebuild, so compare the contents.
        if self.pages == pages {
            return true;
        }
        let additional = pages.len().saturating_sub(self.pages.len());
        if pages.iter().any(|&p| p >= PAGES as u64) || self.pages.try_reserve(additional).is_err() {
            return false;
        }
        self.bits.fill(0);
        self.pages.clear();
        self.pages.extend_from_slice(pages);
        for &p in pages {
            self.bits[p as usize / 64] |= 1 << (p % 64);
        }
        true
    }

    fn contains(&self, page: u64) -> bool {
        self.bits
            .get(page as usize / 64)
            .is_some_and(|word| word & (1 << (page % 64)) != 0)
    }
}

fn shares(a: &[u64], b: &[u64]) -> bool {
    static MARKS: Mutex<Marks> = Mutex::new(Marks::new());
    if a.len().saturating_mul(b.len()) > 64
        && let Ok(mut marks) = MARKS.lock()
        && marks.mark(a)
    {
        return b.iter().any(|&page| marks.contains(page));
    }
    // Small inputs, unknown page IDs or unavailable scratch memory. Keep
    // the full 64-bit comparison even if the pool grows in another build.
    a.iter().any(|p| b.contains(p))
}

/// # Safety
/// Each nonempty list contains the stated number of page IDs.
unsafe extern "system" fn share(a: *const u64, n: u32, b: *const u64, m: u32) -> u32 {
    if n == 0 || m == 0 {
        return 0;
    }
    // SAFETY: the title takes both counts from 32-bit byte sizes shifted by 16.
    let (a, b) = unsafe {
        (
            std::slice::from_raw_parts(a, n as usize),
            std::slice::from_raw_parts(b, m as usize),
        )
    };
    shares(a, b).into()
}

/// Called at START with indices in rax/r9, page counts in r8d/r11d and
/// page lists at [rbp+10h]. Save the live volatile registers. Five pushes
/// restore 16-byte alignment before the Win64 shadow space and inner call.
/// The caller moves the answer from volatile ecx to r15d.
#[unsafe(naked)]
unsafe extern "system" fn compare() {
    core::arch::naked_asm!(
        "push rax", "push rdx", "push r8", "push r9", "push r10",
        "mov rcx, [rbp + 0x10]",
        "mov edx, r8d",
        "mov r8, [rcx + r9*8]",
        "mov rcx, [rcx + rax*8]",
        "mov r9d, r11d",
        "sub rsp, 0x20",
        "call {share}",
        "add rsp, 0x20",
        "mov ecx, eax",
        "pop r10", "pop r9", "pop r8", "pop rdx", "pop rax", "ret",
        share = sym share,
    )
}

fn replacement() -> [u8; END - START] {
    let mut code = [0xCC; END - START];
    // mov rcx, compare / call rcx / mov r15d, ecx / jmp END.
    code[..2].copy_from_slice(&[0x48, 0xB9]);
    code[2..10].copy_from_slice(&(compare as *const () as usize).to_le_bytes());
    code[10..17].copy_from_slice(&[0xFF, 0xD1, 0x41, 0x89, 0xCF, 0xEB, (END - START - 17) as u8]);
    code
}

/// # Safety
/// The verified retail image is mapped at base and no title thread runs yet.
pub(super) unsafe fn install(hash: &str, base: usize) {
    if hash != image::BUILD || base == 0 || !super::enabled("LARP_SHARED_PAGES") {
        return;
    }
    let mut code = [0; CHECK.end - CHECK.start];
    if !image::read(base + CHECK.start, &mut code) || blake3::hash(&code).to_hex().as_str() != HASH
    {
        tracing::warn!(
            "shared pages: unexpected code at title+{:#x}, keeping original scan",
            CHECK.start
        );
        return;
    }
    let old = &code[START - CHECK.start..END - CHECK.start];
    // SAFETY: the verified loop has a single entry and rejoins at END.
    match unsafe {
        super::change(
            base,
            START,
            old,
            &replacement(),
            "shared render target pages",
        )
    } {
        Ok(()) => tracing::info!("shared pages: indexed render target overlap checks installed"),
        Err(why) => tracing::warn!("shared pages: keeping original scan: {why}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_lists_and_word_boundaries() {
        // SAFETY: neither empty list needs backing storage.
        unsafe {
            assert_eq!(share(std::ptr::null(), 0, std::ptr::null(), 0), 0);
        }
        for p in [0, 63, 64, 65, 65535, 65536, u64::MAX] {
            let a = [p; 9];
            for n in [1, 8, 9] {
                assert!(shares(&a, &a[..n]));
                assert!(!shares(&a, &[p ^ 64; 9][..n]));
            }
        }
    }

    #[test]
    fn same_address_new_contents_and_out_of_range_ids() {
        let mut a = [1; 9];
        let b = [1; 9];
        assert!(shares(&a, &b));
        a.fill(2);
        assert!(!shares(&a, &b));
        assert!(shares(&a, &[2; 9]));
        a[0] = u64::MAX;
        assert!(shares(&a, &[u64::MAX; 9]));
        assert!(!shares(&a, &b));
        a[0] = 2;
        assert!(!shares(&a, &[u64::MAX; 9]));
        assert!(shares(&a, &[2; 9]));
    }

    #[test]
    fn both_orders_match_the_nested_scan() {
        let mut seed = 7u64;
        let mut matches = 0;
        for round in 0..4000 {
            let limit = if round % 10 == 0 { PAGES + 400 } else { 3000 };
            let mut list = |n| {
                (0..n)
                    .map(|_| {
                        seed = seed
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(1442695040888963407);
                        limit as u64 - 1 - (seed >> 33) % 3000
                    })
                    .collect::<Vec<_>>()
            };
            let (a, b) = (list(round % 91), list(round % 38));
            let want = a.iter().any(|p| b.contains(p));
            matches += usize::from(want);
            assert_eq!((shares(&a, &b), shares(&b, &a)), (want, want));
        }
        assert!((400..3600).contains(&matches));
    }

    #[test]
    fn jump_rejoins_at_the_original_test_and_mismatched_context_is_untouched() {
        let code = replacement();
        assert_eq!(&code[10..16], &[0xFF, 0xD1, 0x41, 0x89, 0xCF, 0xEB]);
        assert_eq!(START + 17 + code[16] as usize, END);
        let test = super::super::title_code::image::Image::new(&[]);
        test.write(CHECK.start, &[0x90; CHECK.end - CHECK.start]);
        // SAFETY: the test image covers the entire checked region.
        unsafe { install(image::BUILD, test.base) };
        assert_eq!(test.read(CHECK.start, CHECK.len()), vec![0x90; CHECK.len()]);
    }
}
