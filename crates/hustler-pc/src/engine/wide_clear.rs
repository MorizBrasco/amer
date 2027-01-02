// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) EngineHook / SavageCore contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Skips the GPU effects-visibility tile-sort and shading pass when the pass began with
//! an empty effects set, freshly cleared its render target in this pass, and recorded
//! zero effect draws (`SharedPool`-Safe adaptation of EngineHook `policy/wide-clear`).
//!
//! **Why `clear` is intentionally kept (`SharedPool`-Safe):**
//! Unlike EngineHook, `amer-hustler` aliases transient render targets via `SharedPool`
//! (`LARP_POOL_SHARE=on`). Skipping a render-target clear across frames would be unsafe if
//! another transient pass reused the physical tiles between frames. Keeping the fast clear
//! intact guarantees 100% `SharedPool` & layout-tracker soundness while still eliminating
//! 100% of the expensive `target_read` tile-sort + shading compute work on empty passes.
//!
//! Opt out with `LARP_WIDE_CLEAR=0`. Build 1.0.2.1 only; all 7 sites are byte-verified
//! before any call is redirected.

use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize};

use super::title_code::{self, Site};

const SWITCH: &str = "LARP_WIDE_CLEAR";

/// Engine render target: pointer to its texture object.
const TARGET_TEXTURE: usize = 0x8;

/// Direct `call rel32` sites (all 5 bytes, verified against build 1.0.2.1).
const PASS_BEGINS: Site = Site { at: 0x335_5677, bytes: &[0xE8, 0x24, 0x01, 0xCC, 0xFE] }; // -> 0x201_57A0
const CLEAR_CALL: Site = Site { at: 0x0CF_0350, bytes: &[0xE8, 0x9B, 0x00, 0x00, 0x00] }; // -> 0x0CF_03F0
const TARGET_MADE: Site = Site { at: 0x577_A4DC, bytes: &[0xE8, 0xDF, 0xA8, 0x03, 0xFB] }; // -> 0x07B_4DC0
const TARGET_READ: Site = Site { at: 0x329_6527, bytes: &[0xE8, 0x24, 0x88, 0x27, 0xFE] }; // -> 0x150_ED50

/// Read-only probe sites verifying RIP-relative global addresses of effect/draw counts.
const ENTRIES_SITE: Site = Site { at: 0x044_5AA0, bytes: &[0xFF, 0x05, 0x26, 0x31, 0xD4, 0x08] }; // -> 0x918_8BCC
const DRAWN_MAIN_SITE: Site = Site { at: 0x4F8_0411, bytes: &[0x44, 0x8B, 0x35, 0xC4, 0x87, 0x20, 0x04] }; // -> 0x918_8BDC
const DRAWN_OTHER_SITE: Site = Site { at: 0x4F8_0520, bytes: &[0x44, 0x8B, 0x35, 0xB9, 0x86, 0x20, 0x04] }; // -> 0x918_8BE0

const SITES: [&Site; 7] = [
    &PASS_BEGINS,
    &CLEAR_CALL,
    &TARGET_MADE,
    &TARGET_READ,
    &ENTRIES_SITE,
    &DRAWN_MAIN_SITE,
    &DRAWN_OTHER_SITE,
];

const BEGIN_TARGET: usize = 0x201_57A0;
const CLEAR_TARGET: usize = 0x0CF_03F0;
const MAKE_TARGET: usize = 0x07B_4DC0;
const READ_TARGET: usize = 0x150_ED50;
const ENTRIES_GLOBAL: usize = 0x918_8BCC;
const DRAWN_MAIN_GLOBAL: usize = 0x918_8BDC;
const DRAWN_OTHER_GLOBAL: usize = 0x918_8BE0;

static BEGIN: AtomicUsize = AtomicUsize::new(0);
static CLEAR: AtomicUsize = AtomicUsize::new(0);
static MAKE: AtomicUsize = AtomicUsize::new(0);
static READ_CALL: AtomicUsize = AtomicUsize::new(0);
static ENTRIES: AtomicUsize = AtomicUsize::new(0);
static DRAWN: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

static READ_RAN: AtomicU64 = AtomicU64::new(0);
static READ_SKIPPED: AtomicU64 = AtomicU64::new(0);
static DRAWN_FROM_EMPTY: AtomicU64 = AtomicU64::new(0);
static REPORT_EVERY: u64 = 300;

static STATE: PassState = PassState::new();

/// Per-pass state guaranteeing `SharedPool` safety:
/// `target_read` may ONLY be skipped if THIS exact pass began with `effects == 0`,
/// executed a real `colour != 0` clear on a valid render target (`texture != 0`),
/// was not invalidated by `target_made`, and recorded `drew == false`.
struct PassState {
    cleared_this_pass: AtomicBool,
    effects_at_begin: AtomicU32,
}

impl PassState {
    const fn new() -> Self {
        Self {
            cleared_this_pass: AtomicBool::new(false),
            effects_at_begin: AtomicU32::new(u32::MAX),
        }
    }

    /// Called at the start of the effects visibility pass before the title zeroes its draw counts.
    /// Returns the previous pass's `effects` count so unexpected draws from an empty set are tracked.
    fn begins(&self, effects: u32) -> u32 {
        self.cleared_this_pass.store(false, Relaxed);
        self.effects_at_begin.swap(effects, Relaxed)
    }

    /// Called at `bind_and_clear`. `colour != 0 && texture != 0` proves the target was freshly
    /// cleared to zero during THIS pass (even if `SharedPool` aliased its tiles earlier).
    fn bound(&self, texture: usize, colour: u8) {
        self.cleared_this_pass.store(colour != 0 && texture != 0, Relaxed);
    }

    /// Called when the target is recreated: content is unknown.
    fn forget(&self) {
        self.cleared_this_pass.store(false, Relaxed);
        self.effects_at_begin.store(u32::MAX, Relaxed);
    }

    /// Consumes `cleared_this_pass` and returns `true` iff the target is guaranteed all-zero.
    fn consume_if_still_zero(&self, drew: bool) -> bool {
        let cleared = self.cleared_this_pass.swap(false, Relaxed);
        cleared && !drew && self.effects_at_begin.load(Relaxed) == 0
    }
}

#[inline]
fn read_global(slot: &AtomicUsize) -> u32 {
    let at = slot.load(Relaxed);
    if at == 0 {
        return 1; // fail-safe: treat as non-empty if somehow uninitialized
    }
    // SAFETY: verified global address stored by place() before any call site is patched.
    unsafe { (at as *const u32).read_volatile() }
}

#[inline]
fn drew() -> bool {
    read_global(&DRAWN[0]) != 0 || read_global(&DRAWN[1]) != 0
}

type PassFn = extern "system" fn(usize, usize, usize, usize) -> usize;
type ClearFn = extern "system" fn(usize, u32, *const usize, usize, u8, u8, u8) -> usize;

extern "system" fn pass_begins(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let drew_prev = drew();
    let effects_prev = STATE.begins(read_global(&ENTRIES));
    if effects_prev == 0 && drew_prev {
        DRAWN_FROM_EMPTY.fetch_add(1, Relaxed);
    }
    // SAFETY: verified original target stored with Release before patching.
    let orig = unsafe { std::mem::transmute::<usize, PassFn>(BEGIN.load(Acquire)) };
    orig(a1, a2, a3, a4)
}

extern "system" fn bind_and_clear(
    list: usize,
    count: u32,
    targets: *const usize,
    depth: usize,
    colour: u8,
    clear_depth: u8,
    read_only: u8,
) -> usize {
    let texture = if count != 0 && !targets.is_null() {
        // SAFETY: title's array of render target pointers (`count >= 1`).
        let target = unsafe { targets.read() };
        if target != 0 {
            // SAFETY: live title render target; texture pointer lies at +0x8.
            unsafe { ((target + TARGET_TEXTURE) as *const usize).read() }
        } else {
            0
        }
    } else {
        0
    };
    STATE.bound(texture, colour);
    // Always forward `colour` unchanged for 100% SharedPool & layout-tracker safety.
    // SAFETY: verified original target stored with Release before patching.
    let orig = unsafe { std::mem::transmute::<usize, ClearFn>(CLEAR.load(Acquire)) };
    orig(list, count, targets, depth, colour, clear_depth, read_only)
}

extern "system" fn target_made(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    STATE.forget();
    // SAFETY: verified original target stored with Release before patching.
    let orig = unsafe { std::mem::transmute::<usize, PassFn>(MAKE.load(Acquire)) };
    orig(a1, a2, a3, a4)
}

extern "system" fn target_read(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let skip = STATE.consume_if_still_zero(drew());
    let total = if skip {
        READ_SKIPPED.fetch_add(1, Relaxed) + 1 + READ_RAN.load(Relaxed)
    } else {
        READ_RAN.fetch_add(1, Relaxed) + 1 + READ_SKIPPED.load(Relaxed)
    };
    if total % REPORT_EVERY == 0 {
        let skipped = READ_SKIPPED.load(Relaxed);
        let ran = READ_RAN.load(Relaxed);
        let from_empty = DRAWN_FROM_EMPTY.load(Relaxed);
        tracing::info!(
            "the engine: wide_clear (SharedPool-safe): {skipped} empty read passes skipped, {ran} ran ({from_empty} drew-from-empty)"
        );
    }
    if skip {
        return 0;
    }
    // SAFETY: verified original target stored with Release before patching.
    let orig = unsafe { std::mem::transmute::<usize, PassFn>(READ_CALL.load(Acquire)) };
    orig(a1, a2, a3, a4)
}

/// # Safety
/// `base` is the mapped title image and no title thread is running yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: caller's contract; verify all 7 sites before redirecting any call.
    unsafe { title_code::compare(base, &SITES) }?;

    BEGIN.store(base + BEGIN_TARGET, Release);
    CLEAR.store(base + CLEAR_TARGET, Release);
    MAKE.store(base + MAKE_TARGET, Release);
    READ_CALL.store(base + READ_TARGET, Release);
    ENTRIES.store(base + ENTRIES_GLOBAL, Release);
    DRAWN[0].store(base + DRAWN_MAIN_GLOBAL, Release);
    DRAWN[1].store(base + DRAWN_OTHER_GLOBAL, Release);

    for (site, hook) in [
        (&PASS_BEGINS, pass_begins as *const () as usize),
        (&CLEAR_CALL, bind_and_clear as *const () as usize),
        (&TARGET_MADE, target_made as *const () as usize),
        (&TARGET_READ, target_read as *const () as usize),
    ] {
        let old: &[u8; 5] = site.bytes.try_into().map_err(|_| format!("+{:#x}: not a 5-byte call", site.at))?;
        // SAFETY: verified 5-byte direct call; title has not started.
        unsafe { larp_loader::call_site(base + site.at, old, hook) }.map_err(|e| format!("+{:#x}: {e}", site.at))?;
    }
    Ok(())
}

pub fn install(base: usize) {
    title_code::guard(
        SWITCH,
        "wide clear (SharedPool-safe empty pass skip)",
        "keeps full effects visibility read pass",
        // SAFETY: called during engine::install before any title thread runs.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::title_code::image::Image;
    use std::sync::atomic::Ordering::SeqCst;

    fn decode_rel32(site: &Site) -> usize {
        let disp = i32::from_le_bytes(*site.bytes.last_chunk().unwrap());
        ((site.at + site.bytes.len()) as i64 + i64::from(disp)) as usize
    }

    #[test]
    fn site_encodings_and_rip_targets_match_build_1_0_2_1() {
        assert_eq!(PASS_BEGINS.bytes[0], 0xE8);
        assert_eq!(CLEAR_CALL.bytes[0], 0xE8);
        assert_eq!(TARGET_MADE.bytes[0], 0xE8);
        assert_eq!(TARGET_READ.bytes[0], 0xE8);
        assert_eq!(decode_rel32(&PASS_BEGINS), BEGIN_TARGET);
        assert_eq!(decode_rel32(&CLEAR_CALL), CLEAR_TARGET);
        assert_eq!(decode_rel32(&TARGET_MADE), MAKE_TARGET);
        assert_eq!(decode_rel32(&TARGET_READ), READ_TARGET);
        assert_eq!(decode_rel32(&ENTRIES_SITE), ENTRIES_GLOBAL);
        assert_eq!(decode_rel32(&DRAWN_MAIN_SITE), DRAWN_MAIN_GLOBAL);
        assert_eq!(decode_rel32(&DRAWN_OTHER_SITE), DRAWN_OTHER_GLOBAL);
        assert_eq!(DRAWN_MAIN_GLOBAL, ENTRIES_GLOBAL + 0x10);
        assert_eq!(DRAWN_OTHER_GLOBAL, DRAWN_MAIN_GLOBAL + 4);
    }

    #[test]
    fn state_machine_is_shared_pool_safe() {
        const TEX: usize = 0x1000;
        let s = PassState::new();

        // Never skips before a clear in this pass.
        s.begins(0);
        assert!(!s.consume_if_still_zero(false), "never cleared");

        // Fresh colour=1 clear on empty pass with 0 draws -> skips once, then consumes.
        s.begins(0);
        s.bound(TEX, 1);
        assert!(s.consume_if_still_zero(false));
        assert!(!s.consume_if_still_zero(false), "must not skip twice without a fresh clear");

        // Even after an empty pass, a pass without clear (colour=0) must NOT skip (SharedPool safety).
        s.begins(0);
        s.bound(TEX, 0);
        assert!(!s.consume_if_still_zero(false), "colour=0 cannot assume target is still zero under SharedPool");

        // Effects > 0 must NOT skip.
        s.begins(2);
        s.bound(TEX, 1);
        assert!(!s.consume_if_still_zero(false));

        // Unexpected draw from an empty set must NOT skip.
        s.begins(0);
        s.bound(TEX, 1);
        assert!(!s.consume_if_still_zero(true));

        // Target recreated between clear and read must NOT skip.
        s.begins(0);
        s.bound(TEX, 1);
        s.forget();
        assert!(!s.consume_if_still_zero(false));

        // Null texture must NOT skip.
        s.begins(0);
        s.bound(0, 1);
        assert!(!s.consume_if_still_zero(false));
    }

    static SEEN: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];

    extern "system" fn mock_clear(a: usize, b: u32, c: *const usize, d: usize, e: u8, f: u8, g: u8) -> usize {
        for (slot, val) in SEEN.iter().zip([a, b as usize, c as usize, d, e as usize, f as usize, g as usize]) {
            slot.store(val, SeqCst);
        }
        77
    }

    extern "system" fn mock_pass(a: usize, _: usize, _: usize, _: usize) -> usize {
        a + 1
    }

    #[test]
    fn hooks_forward_all_arguments_unchanged_including_colour() {
        let entries = AtomicU32::new(0);
        let drawn0 = AtomicU32::new(0);
        let drawn1 = AtomicU32::new(0);
        ENTRIES.store(entries.as_ptr() as usize, SeqCst);
        DRAWN[0].store(drawn0.as_ptr() as usize, SeqCst);
        DRAWN[1].store(drawn1.as_ptr() as usize, SeqCst);
        BEGIN.store(mock_pass as *const () as usize, SeqCst);
        MAKE.store(mock_pass as *const () as usize, SeqCst);
        CLEAR.store(mock_clear as *const () as usize, SeqCst);
        READ_CALL.store(mock_pass as *const () as usize, SeqCst);
        STATE.forget();

        let target_obj = [0usize, 0x2000usize];
        let targets = [target_obj.as_ptr() as usize];

        // Pass 1: empty, colour=1 -> colour MUST stay 1, and target_read skips (returns 0).
        assert_eq!(pass_begins(4, 0, 0, 0), 5);
        assert_eq!(bind_and_clear(11, 1, targets.as_ptr(), 13, 1, 0, 1), 77);
        assert_eq!(SEEN.iter().map(|w| w.load(SeqCst)).collect::<Vec<_>>(), vec![11, 1, targets.as_ptr() as usize, 13, 1, 0, 1]);
        assert_eq!(target_read(6, 0, 0, 0), 0);

        // Pass 2: empty, colour=1 -> colour STILL stays 1 (never suppressed for SharedPool safety!), read skips.
        assert_eq!(pass_begins(4, 0, 0, 0), 5);
        assert_eq!(bind_and_clear(11, 1, targets.as_ptr(), 13, 1, 0, 1), 77);
        assert_eq!(SEEN[4].load(SeqCst), 1, "colour clear must never be suppressed");
        drawn0.store(1, SeqCst);
        assert_eq!(target_read(6, 0, 0, 0), 7, "drew=true must run target_read");
        drawn0.store(0, SeqCst);

        // Pass 3: count=0 / null targets must not deref and must run target_read.
        assert_eq!(pass_begins(4, 0, 0, 0), 5);
        assert_eq!(bind_and_clear(11, 0, std::ptr::null(), 13, 1, 0, 1), 77);
        assert_eq!(target_read(6, 0, 0, 0), 7);

        // Pass 4: target_made invalidates state -> target_read runs.
        assert_eq!(pass_begins(4, 0, 0, 0), 5);
        assert_eq!(bind_and_clear(11, 1, targets.as_ptr(), 13, 1, 0, 1), 77);
        assert_eq!(target_made(8, 0, 0, 0), 9);
        assert_eq!(target_read(6, 0, 0, 0), 7);
    }

    #[test]
    fn refuses_any_single_byte_mismatch_without_writing() {
        let image = Image::new(&SITES);
        image.refuses_other_code(&SITES, place);
    }
}
