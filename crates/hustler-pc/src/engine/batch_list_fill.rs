// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) EngineHook / SavageCore contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Replaces the title's AVX masked-store (`vpmaskmovd`) batch-list fill loop at `+0x25D_88CD`
//! with plain `vmovdqu` + `vmovd` stores that write the exact same 32-bit words to the exact
//! same addresses, with zero runtime hook overhead.
//!
//! On AMD Ryzen processors `vpmaskmovd` costs ~42 µops per store even when the mask is full,
//! and the destination list lies in GPU-mapped memory. Plain `vmovdqu`/`vmovd` stores avoid
//! that stall on AMD while remaining equally fast and clean on Intel.
//!
//! Opt out with `LARP_BATCH_LIST_FILL=0`. Build 1.0.2.1 only; all 157 bytes of the set-up,
//! loop body, and exit trampoline are byte-verified before patching.

use super::title_code::{self, Site};

const SWITCH: &str = "LARP_BATCH_LIST_FILL";

/// Set-up before the loop (`+0x25D_8888`, 58 bytes).
const SET_UP: Site = Site {
    at: 0x25D_8888,
    bytes: &[
        0x44, 0x89, 0xE1, 0xC5, 0xFE, 0x6F, 0x7C, 0x24, 0x70, 0xC4, 0xE2, 0x7D, 0x22, 0x25, 0x66,
        0xAF, 0x96, 0x03, 0xC4, 0xE2, 0x7D, 0x22, 0x2D, 0x61, 0xAF, 0x96, 0x03, 0xC4, 0x41, 0x3D,
        0x76, 0xC0, 0x4C, 0x8D, 0x41, 0xFF, 0x48, 0x8D, 0x51, 0x07, 0xC4, 0xC1, 0xF9, 0x6E, 0xC0,
        0x48, 0x83, 0xE2, 0xF8, 0xC4, 0xE2, 0x7D, 0x59, 0xC8, 0xC5, 0xF9, 0x6E, 0xC0,
    ],
};

/// Last 11 bytes of set-up (`xor eax, eax; vpbroadcastd ymm0, xmm0; vpxor ymm1, ymm1, ymm1`)
/// followed by the 50 bytes of the loop start overwritten by [`plain_loop`] (`+0x25D_88C2`, 61 bytes).
const LOOP_HEAD: Site = Site {
    at: 0x25D_88C2,
    bytes: &[
        0x31, 0xC0, 0xC4, 0xE2, 0x7D, 0x58, 0xC0, 0xC5, 0xF5, 0xEF, 0xCF, 0xC4, 0xE1, 0xF9, 0x6E,
        0xD0, 0xC4, 0xE2, 0x7D, 0x59, 0xD2, 0xC5, 0xED, 0xEB, 0xDC, 0xC5, 0xED, 0xEB, 0xD5, 0xC5,
        0xED, 0xEF, 0xD7, 0xC5, 0xE5, 0xEF, 0xDF, 0xC4, 0xE2, 0x6D, 0x37, 0xD1, 0xC4, 0xE2, 0x65,
        0x37, 0xD9, 0xC5, 0xE5, 0x6B, 0xD2, 0xC5, 0xBD, 0xEF, 0xD2, 0xC4, 0xE3, 0x7D, 0x39, 0xD3,
        0x01,
    ],
};

/// Remainder of the loop (34 bytes) plus `jmp +2; xor ecx, ecx` (4 bytes) (`+0x25D_88FF`, 38 bytes).
const LOOP_END: Site = Site {
    at: 0x25D_88FF,
    bytes: &[
        0xC5, 0xE9, 0x6B, 0xD3, 0xC5, 0xF9, 0x70, 0xD2, 0xD8, 0xC4, 0xE2, 0x7D, 0x33, 0xD2, 0xC5,
        0xED, 0x72, 0xF2, 0x1F, 0xC4, 0xC2, 0x6D, 0x8E, 0x04, 0x86, 0x48, 0x83, 0xC0, 0x08, 0x48,
        0x39, 0xC2, 0x75, 0xAC, 0xEB, 0x02, 0x31, 0xC9,
    ],
};

const SITES: [&Site; 3] = [&SET_UP, &LOOP_HEAD, &LOOP_END];

/// Offset inside `LOOP_HEAD` where the original loop begins (`+0x25D_88CD`).
const LOOP_HEAD_PREFIX: usize = 11;
const PATCH_AT: usize = LOOP_HEAD.at + LOOP_HEAD_PREFIX;
const WRITTEN: usize = LOOP_HEAD.bytes.len() - LOOP_HEAD_PREFIX; // 50 bytes
const LOOP_LEN: usize = 84;
const FILL: u8 = 0xCC;

/// Plain-store replacement loop:
/// On entry: `ymm0` holds `value` broadcast across 8 lanes, `rcx = N >= 1` (zero-extended),
/// `r14 = dst`, `rax = 0`. Writes 8 dwords/iter via `vmovdqu`, then 1 dword/iter via `vmovd`,
/// preserving `rcx` and `r14` and exiting to `PATCH_AT + LOOP_LEN + 4` (`+0x25D_8925`).
const PLAIN: [u8; 45] = [
    0x48, 0x89, 0xCA, // mov rdx, rcx
    0x48, 0x83, 0xE2, 0xF8, // and rdx, -8
    0x74, 0x0F, // je the_rest
    0xC4, 0xC1, 0x7E, 0x7F, 0x04, 0x86, // eight: vmovdqu [r14+rax*4], ymm0
    0x48, 0x83, 0xC0, 0x08, // add rax, 8
    0x48, 0x39, 0xD0, // cmp rax, rdx
    0x75, 0xF1, // jne eight
    0x48, 0x39, 0xC8, // the_rest: cmp rax, rcx
    0x74, 0x3B, // je the_end (+0x25D_8925)
    0xC4, 0xC1, 0x79, 0x7E, 0x04, 0x86, // one: vmovd [r14+rax*4], xmm0
    0x48, 0xFF, 0xC0, // inc rax
    0x48, 0x39, 0xC8, // cmp rax, rcx
    0x75, 0xF2, // jne one
    0xEB, 0x2B, // jmp the_end (+0x25D_8925)
];

fn plain_loop() -> [u8; WRITTEN] {
    let mut out = [FILL; WRITTEN];
    out[..PLAIN.len()].copy_from_slice(&PLAIN);
    out
}

/// # Safety
/// `base` is the mapped title image and no title thread is running yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: caller's contract; compares all 157 bytes before writing anything.
    unsafe { title_code::compare(base, &SITES) }?;
    let old = &LOOP_HEAD.bytes[LOOP_HEAD_PREFIX..];
    let new = plain_loop();
    // SAFETY: whole instructions verified above; title has not started.
    unsafe { larp_loader::patch(base + PATCH_AT, old, &new) }.map_err(|e| format!("+{PATCH_AT:#x}: {e}"))
}

pub fn install(base: usize) {
    title_code::guard(
        SWITCH,
        "batch list fill (plain AVX stores)",
        "keeps masked-store batch fill",
        // SAFETY: called during engine::install before any title thread runs.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::title_code::image::Image;
    use std::ffi::c_void;
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};

    const AFTER: usize = 0x25D_8925;

    struct ExecPage {
        base: usize,
    }

    impl ExecPage {
        fn new(bytes: &[u8]) -> Self {
            // SAFETY: fresh executable test buffer, freed in Drop.
            let base = unsafe { VirtualAlloc(std::ptr::null(), 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE) } as usize;
            assert_ne!(base, 0);
            assert!(bytes.len() < 0x1000);
            // SAFETY: within committed page.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), base as *mut u8, bytes.len());
                *((base + bytes.len()) as *mut u8) = 0xC3; // ret
            }
            Self { base }
        }
    }

    impl Drop for ExecPage {
        fn drop(&mut self) {
            // SAFETY: allocated in new().
            unsafe { VirtualFree(self.base as *mut c_void, 0, MEM_RELEASE) };
        }
    }

    #[inline(never)]
    fn run_loop(code: &ExecPage, to: usize, n: u32, value: u32) -> (u64, usize, u64) {
        let last = u64::from(n).wrapping_sub(1) ^ (1 << 63);
        let (sign, last) = ([1u64 << 63; 4], [last; 4]);
        let (low, high, ones, values) = ([0u64, 1, 2, 3], [4u64, 5, 6, 7], [u64::MAX; 4], [value; 8]);
        let mark = 0x0123_4567_89AB_CDEFu64;
        let (rcx, r14, live): (u64, usize, u64);
        // SAFETY: leaf code matching the title's register setup at +0x25D_88CD.
        unsafe {
            std::arch::asm!(
                "vmovdqu ymm0, [{values}]",
                "vmovdqu ymm1, [{last}]",
                "vmovdqu ymm4, [{low}]",
                "vmovdqu ymm5, [{high}]",
                "vmovdqu ymm7, [{sign}]",
                "vmovdqu ymm8, [{ones}]",
                "vmovq xmm6, {mark}",
                "call {code}",
                "vmovq {live}, xmm6",
                "vzeroupper",
                values = in(reg) values.as_ptr(),
                last = in(reg) last.as_ptr(),
                low = in(reg) low.as_ptr(),
                high = in(reg) high.as_ptr(),
                sign = in(reg) sign.as_ptr(),
                ones = in(reg) ones.as_ptr(),
                mark = in(reg) mark,
                code = in(reg) code.base,
                live = lateout(reg) live,
                inout("rcx") u64::from(n) => rcx,
                inout("r14") to => r14,
                inout("rax") 0u64 => _,
                inout("rdx") (u64::from(n) + 7) & !7 => _,
                out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _,
                out("xmm4") _, out("xmm5") _, out("xmm6") _, out("xmm7") _, out("xmm8") _,
            );
        }
        (rcx, r14, live)
    }

    #[test]
    fn bytes_and_jump_offsets_match_build_1_0_2_1() {
        assert_eq!(SET_UP.at + SET_UP.bytes.len(), LOOP_HEAD.at);
        assert_eq!(LOOP_HEAD.at + LOOP_HEAD.bytes.len(), LOOP_END.at);
        assert_eq!(LOOP_END.at + LOOP_END.bytes.len(), AFTER);
        assert_eq!(PATCH_AT, 0x25D_88CD);
        assert_eq!(WRITTEN, 50);
        // Back-edge of original loop jumps -84 bytes to PATCH_AT.
        assert_eq!(&LOOP_END.bytes[32..34], &[0x75, 0u8.wrapping_sub(LOOP_LEN as u8)]);
        // Way-out bytes: jmp +2; xor ecx, ecx.
        assert_eq!(&LOOP_END.bytes[34..38], &[0xEB, 0x02, 0x31, 0xC9]);
        // Both exits in PLAIN (je at 27, jmp at 43) land exactly at AFTER.
        assert_eq!(PATCH_AT + 29 + usize::from(PLAIN[28]), AFTER);
        assert_eq!(PATCH_AT + 45 + usize::from(PLAIN[44]), AFTER);
    }

    #[test]
    fn plain_loop_matches_original_word_for_word_and_preserves_registers() {
        const GUARD: u32 = 0xA5A5_5A5A;
        let mut old_bytes = Vec::with_capacity(LOOP_LEN + 4);
        old_bytes.extend_from_slice(&LOOP_HEAD.bytes[LOOP_HEAD_PREFIX..]);
        old_bytes.extend_from_slice(LOOP_END.bytes);
        let mut new_bytes = old_bytes.clone();
        new_bytes[..WRITTEN].copy_from_slice(&plain_loop());
        let (old_exec, new_exec) = (ExecPage::new(&old_bytes), ExecPage::new(&new_bytes));

        for n in (1..=64u32).chain([127, 128, 129, 255, 256, 257, 1023, 1024, 1025, 4096, 4097]) {
            for shift in [0usize, 4, 8, 12, 28, 60, 1, 7] {
                let value = 0x8000_0001 ^ n.wrapping_mul(0x9E37_79B9);
                let fill = |exec: &ExecPage| {
                    let mut buf = vec![GUARD; n as usize + 64];
                    let dst = buf.as_mut_ptr() as usize + 64 + shift;
                    assert_eq!(run_loop(exec, dst, n, value), (u64::from(n), dst, 0x0123_4567_89AB_CDEF), "n={n} shift={shift}");
                    buf
                };
                assert_eq!(fill(&old_exec), fill(&new_exec), "n={n} shift={shift}");
            }
        }
    }

    #[test]
    fn refuses_any_single_byte_mismatch_without_writing() {
        let image = Image::new(&SITES);
        image.refuses_other_code(&SITES, place);
    }

    #[test]
    fn install_writes_only_the_loop_span() {
        let image = Image::new(&SITES);
        let before_setup = image.read(SET_UP.at, SET_UP.bytes.len());
        let before_prefix = image.read(LOOP_HEAD.at, LOOP_HEAD_PREFIX);
        let before_end = image.read(LOOP_END.at, LOOP_END.bytes.len());
        // SAFETY: test image, nothing runs in it.
        unsafe { place(image.base) }.expect("installed");
        assert_eq!(image.read(SET_UP.at, SET_UP.bytes.len()), before_setup);
        assert_eq!(image.read(LOOP_HEAD.at, LOOP_HEAD_PREFIX), before_prefix);
        assert_eq!(image.read(PATCH_AT, WRITTEN), plain_loop());
        assert_eq!(image.read(LOOP_END.at, LOOP_END.bytes.len()), before_end);
    }
}
