// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) EngineHook / SavageCore contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Frame-rate independent rope physics (`LARP_ROPE_STEP=0` opt-out).
//!
//! The title passes real frame time to the rope manager for wind/attachments, but
//! hardcodes the rope solver step to `1/30 s`, so above 30 FPS ropes fall, swing,
//! damp, and age 2x-4x too fast.
//!
//! Hooks the per-frame step writer (`+0x476_CC10`) and replaces five solver sites
//! (air drag, wind push, water drag, contact friction, rope age) with frame-time
//! scaled equivalents. At `<= 30 FPS` every value is bit-identical to the title.
//! Build 1.0.2.1 only; all 6 sites are byte-verified before any write.

use std::arch::naked_asm;
use std::sync::atomic::Ordering::{Acquire, Release};
use std::sync::atomic::{AtomicU32, AtomicUsize};
use std::sync::{Mutex, PoisonError};

use super::title_code::{self, Site};

const SWITCH: &str = "LARP_ROPE_STEP";

/// Title's fixed step (`1/30 s`) and maximum safe solver step.
const TITLE_STEP: f32 = 1.0 / 30.0;
/// Maximum step growth factor between consecutive frames to keep Verlet velocity ratio stable.
const GROWTH: f32 = 4.0;
/// Fraction of velocity removed by water drag per `1/30 s`.
const WATER: f32 = 0.2;
/// Offset of `step` inside the rope manager struct.
const MANAGER_STEP: usize = 0x10;

const ROPE_STEP: Site = Site { at: 0x476_CC10, bytes: &[0xC7, 0x41, 0x10, 0x89, 0x88, 0x08, 0x3D] };
const ROPE_AIR_DRAG: Site = Site { at: 0x476_CD32, bytes: &[0xC4, 0xE2, 0x79, 0x18, 0xBE, 0xCC, 0x00, 0x00, 0x00] };
const ROPE_WIND_PUSH: Site = Site { at: 0x476_CE06, bytes: &[0xC5, 0x7A, 0x10, 0xAE, 0xC0, 0x00, 0x00, 0x00] };
const ROPE_WATER_DRAG: Site = Site { at: 0x476_CF6F, bytes: &[0xC4, 0xE2, 0x79, 0x18, 0x15, 0x14, 0xD0, 0x9E, 0x01] };
const ROPE_CONTACT_RUB: Site = Site { at: 0x476_D55D, bytes: &[0xC4, 0xC2, 0x79, 0x18, 0x44, 0x24, 0x0C] };
const ROPE_AGE: Site = Site { at: 0x0C6_9F56, bytes: &[0xFF, 0xC0, 0x89, 0x86, 0xEC, 0x00, 0x00, 0x00] };

const SITES: [&Site; 6] = [
    &ROPE_STEP,
    &ROPE_AIR_DRAG,
    &ROPE_WIND_PUSH,
    &ROPE_WATER_DRAG,
    &ROPE_CONTACT_RUB,
    &ROPE_AGE,
];

static ORIGINAL_STEP: AtomicUsize = AtomicUsize::new(0);
static PACE: Mutex<Pace> = Mutex::new(Pace::new());
static NOW: AtomicU32 = AtomicU32::new(TITLE_STEP.to_bits());
static OLDER: AtomicU32 = AtomicU32::new(1);

struct Pace {
    last: f32,
    part: f32,
}

impl Pace {
    const fn new() -> Self {
        Self { last: TITLE_STEP, part: 0.0 }
    }

    fn next(&mut self, time: f32) -> (f32, u32) {
        let mut step = time.clamp(0.0, TITLE_STEP);
        if self.last > 0.0 {
            step = step.min(self.last * GROWTH);
        }
        self.last = step;
        self.part += step * 30.0;
        let older = u32::from(self.part >= 1.0);
        self.part -= older as f32;
        (step, older)
    }
}

/// Converts a per-`1/30 s` fractional decay/push `share` to the equivalent over `step` seconds.
fn over(share: f32, step: f32) -> f32 {
    let thirtieths = step * 30.0;
    if thirtieths == 1.0 || share <= 0.0 || share >= 1.0 {
        return share;
    }
    -(thirtieths * (-share).ln_1p()).exp_m1()
}

fn now() -> f32 {
    f32::from_bits(NOW.load(Acquire))
}

extern "system" fn step_hook(manager: usize, time: f32) {
    // SAFETY: verified original function stored by larp_loader::detour.
    unsafe {
        let orig: extern "system" fn(usize, f32) = std::mem::transmute(ORIGINAL_STEP.load(Acquire));
        orig(manager, time);
    }
    // SAFETY: manager is the title's rope manager whose +0x10 field `orig` just wrote.
    unsafe { renew(manager, time) };
}

/// # Safety
/// `manager + MANAGER_STEP` is a valid writable `f32`.
unsafe fn renew(manager: usize, time: f32) {
    let (step, older) = PACE.lock().unwrap_or_else(PoisonError::into_inner).next(time);
    NOW.store(step.to_bits(), Release);
    OLDER.store(older, Release);
    // SAFETY: caller's contract.
    unsafe { ((manager + MANAGER_STEP) as *mut f32).write(step) };
}

extern "system" fn share_now(share: f32) -> f32 {
    over(share, now())
}

extern "system" fn wind_now(twice: f32) -> f32 {
    2.0 * over(0.5 * twice, now())
}

extern "system" fn water_now() -> f32 {
    over(WATER, now())
}

/// `jmp qword ptr [rip+0]; .quad hook` (14 bytes) for `larp_loader::call_stub`.
fn far_jump(hook: usize) -> [u8; 14] {
    let mut stub = [0u8; 14];
    stub[0] = 0xFF;
    stub[1] = 0x25;
    stub[6..14].copy_from_slice(&(hook as u64).to_le_bytes());
    stub
}

/// Replaces `vbroadcastss xmm7, [rsi+0xcc]` (air drag).
#[unsafe(naked)]
extern "system" fn air() {
    naked_asm!(
        "sub rsp, 0x38",
        "mov [rsp+0x20], rax",
        "vmovss xmm0, dword ptr [rsi+0xcc]",
        "call {share}",
        "vbroadcastss xmm7, xmm0",
        "mov rax, [rsp+0x20]",
        "add rsp, 0x38",
        "ret",
        share = sym share_now,
    )
}

/// Replaces `vmovss xmm13, [rsi+0xc0]` (wind push).
#[unsafe(naked)]
extern "system" fn wind() {
    naked_asm!(
        "sub rsp, 0x38",
        "vmovaps [rsp+0x20], xmm0",
        "mov [rsp+0x30], r8",
        "vmovss xmm0, dword ptr [rsi+0xc0]",
        "call {share}",
        "vinsertps xmm13, xmm0, xmm0, 0x0e",
        "mov r8, [rsp+0x30]",
        "vmovaps xmm0, [rsp+0x20]",
        "add rsp, 0x38",
        "ret",
        share = sym wind_now,
    )
}

/// Replaces `vbroadcastss xmm2, [0.2]` (water drag).
#[unsafe(naked)]
extern "system" fn water() {
    naked_asm!(
        "sub rsp, 0x48",
        "vmovaps [rsp+0x20], xmm1",
        "vmovaps [rsp+0x30], xmm5",
        "call {share}",
        "vbroadcastss xmm2, xmm0",
        "vmovaps xmm5, [rsp+0x30]",
        "vmovaps xmm1, [rsp+0x20]",
        "add rsp, 0x48",
        "ret",
        share = sym water_now,
    )
}

/// Replaces `vbroadcastss xmm0, [r12+0xc]` (contact friction).
#[unsafe(naked)]
extern "system" fn contact() {
    naked_asm!(
        "sub rsp, 0x58",
        "vmovaps [rsp+0x20], xmm1",
        "vmovaps [rsp+0x30], xmm2",
        "vmovaps [rsp+0x40], xmm4",
        "vmovss xmm0, dword ptr [r12+0xc]",
        "call {share}",
        "vbroadcastss xmm0, xmm0",
        "vmovaps xmm4, [rsp+0x40]",
        "vmovaps xmm2, [rsp+0x30]",
        "vmovaps xmm1, [rsp+0x20]",
        "add rsp, 0x58",
        "ret",
        share = sym share_now,
    )
}

/// Replaces `inc eax; mov [rsi+0xec], eax` (rope age counter).
#[unsafe(naked)]
extern "system" fn age() {
    naked_asm!(
        "add eax, dword ptr [rip+{older}]",
        "mov dword ptr [rsi+0xec], eax",
        "ret",
        older = sym OLDER,
    )
}

/// # Safety
/// `base` is the mapped title image and no title thread is running yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: verify all 6 sites before writing any byte.
    unsafe { title_code::compare(base, &SITES) }?;
    // SAFETY: verified 7-byte prologue with no RIP-relative operand.
    unsafe {
        larp_loader::detour(
            base + ROPE_STEP.at,
            ROPE_STEP.bytes,
            &[],
            step_hook as *const () as usize,
            &ORIGINAL_STEP,
        )
    }
    .map_err(|e| format!("+{:#x}: {e}", ROPE_STEP.at))?;

    for (site, hook) in [
        (&ROPE_AIR_DRAG, air as *const () as usize),
        (&ROPE_WIND_PUSH, wind as *const () as usize),
        (&ROPE_WATER_DRAG, water as *const () as usize),
        (&ROPE_CONTACT_RUB, contact as *const () as usize),
        (&ROPE_AGE, age as *const () as usize),
    ] {
        let stub = far_jump(hook);
        // SAFETY: verified whole instructions; title has not started.
        unsafe { larp_loader::call_stub(base + site.at, site.bytes, &stub) }
            .map_err(|e| format!("+{:#x}: {e}", site.at))?;
    }
    Ok(())
}

pub fn install(base: usize) {
    title_code::guard(
        SWITCH,
        "frame-rate independent rope physics",
        "ropes step at fixed 1/30s per frame above 30 FPS",
        // SAFETY: called during engine::install before any title thread runs.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::title_code::image::Image;
    use std::arch::asm;

    const TITLE_BITS: u32 = 0x3D08_8889;

    fn paced(times: impl IntoIterator<Item = f32>) -> (Vec<f32>, u32) {
        let mut pace = Pace::new();
        let mut total_age = 0;
        let steps = times
            .into_iter()
            .map(|t| {
                let (s, a) = pace.next(t);
                assert!(a <= 1);
                total_age += a;
                s
            })
            .collect();
        (steps, total_age)
    }

    #[test]
    fn pace_and_shares_match_title_below_30fps_and_scale_above() {
        assert_eq!(TITLE_STEP.to_bits(), TITLE_BITS);
        for fps in [30u16, 60, 120, 240] {
            let dt = 1.0 / f32::from(fps);
            let (steps, aged) = paced((0..fps * 3).map(|_| dt));
            assert!(steps.iter().all(|s| *s == dt), "fps={fps}");
            assert!((89..=90).contains(&aged), "fps={fps} aged={aged}");
        }
        // <= 30 FPS: bit-identical to title.
        for share in [0.0, 0.05, 0.2, 0.7, 1.0] {
            assert_eq!(over(share, TITLE_STEP).to_bits(), share.to_bits());
        }
        // Subdivision consistency: N short steps equal 1 full step.
        for share in [0.001f32, 0.03, 0.2, 0.5, 0.95] {
            for parts in [2u8, 4, 8] {
                let left = 1.0 - over(share, TITLE_STEP / f32::from(parts));
                let taken = 1.0 - left.powi(i32::from(parts));
                assert!((taken - share).abs() < 1e-5, "{share}/{parts}: {taken}");
            }
        }
        // Hitch ramp clamp (4x max growth).
        let (steps, _) = paced([0.002, 0.002, 0.3, 0.3, 0.3, 0.002]);
        assert_eq!(steps[1..], [0.002, 0.008, 0.032, TITLE_STEP, 0.002]);
    }

    #[repr(C, align(16))]
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Four([f32; 4]);

    #[test]
    fn naked_stubs_produce_scaled_values_and_preserve_live_registers() {
        const ONE: Four = Four([1.0, 2.0, 3.0, 4.0]);
        const TWO: Four = Four([5.0, 6.0, 7.0, 8.0]);
        const FOUR: Four = Four([9.0, 10.0, 11.0, 12.0]);
        let mut manager = [7.0f32; 8];
        let mut rope = [0.0f32; 0x40];
        rope[0xCC / 4] = 0.05;
        rope[0xC0 / 4] = 0.3;
        let touch = [0.0f32, 0.0, 0.0, 0.7];

        for dt in [TITLE_STEP, 1.0 / 60.0, 1.0 / 120.0] {
            // SAFETY: local arrays match engine struct offsets.
            unsafe { renew(manager.as_mut_ptr() as usize, dt) };
            assert_eq!(manager[4], dt);
            let mut out = [Four([0.0; 4]); 4];
            let mut kept = [ONE, TWO, FOUR];
            let (rax, r8): (u64, u64);
            // SAFETY: calling our naked stubs with matching register inputs.
            unsafe {
                asm!("call {f}", "vmovaps [rdi], xmm7", f = in(reg) air as *const () as usize, in("rdi") &raw mut out[0],
                    in("rsi") rope.as_ptr(), inout("rax") 0x1234_5678_9ABCu64 => rax, out("xmm7") _, clobber_abi("system"));
                asm!("vmovaps xmm0, [r13]", "call {f}", "vmovaps [rdi], xmm13", "vmovaps [r13], xmm0",
                    f = in(reg) wind as *const () as usize, in("rdi") &raw mut out[1], in("r13") &raw mut kept[0],
                    in("rsi") rope.as_ptr(), inout("r8") 0x8765_4321u64 => r8, out("xmm13") _, clobber_abi("system"));
                asm!("vmovaps xmm1, [r13]", "vmovaps xmm5, [r13+16]", "call {f}", "vmovaps [rdi], xmm2",
                    "vmovaps [r13], xmm1", "vmovaps [r13+16], xmm5",
                    f = in(reg) water as *const () as usize, in("rdi") &raw mut out[2], in("r13") kept.as_mut_ptr(),
                    clobber_abi("system"));
                asm!("vmovaps xmm1, [r13]", "vmovaps xmm2, [r13+16]", "vmovaps xmm4, [r13+32]", "call {f}",
                    "vmovaps [rdi], xmm0", "vmovaps [r13], xmm1", "vmovaps [r13+16], xmm2", "vmovaps [r13+32], xmm4",
                    f = in(reg) contact as *const () as usize, in("rdi") &raw mut out[3], in("r13") kept.as_mut_ptr(),
                    in("r12") touch.as_ptr(), clobber_abi("system"));
            }
            assert_eq!((rax, r8), (0x1234_5678_9ABC, 0x8765_4321));
            assert_eq!(kept, [ONE, TWO, FOUR]);
            assert_eq!(
                out,
                [
                    Four([over(0.05, dt); 4]),
                    Four([2.0 * over(0.15, dt), 0.0, 0.0, 0.0]),
                    Four([over(0.2, dt); 4]),
                    Four([over(0.7, dt); 4]),
                ]
            );
        }
        // Reset PACE/NOW to 120 FPS and verify 8 frames add 2 ticks of rope age.
        let mut ages = 0u32;
        for _ in 0..8 {
            // SAFETY: local buffer and naked age stub.
            let got: u32 = unsafe {
                renew(manager.as_mut_ptr() as usize, 1.0 / 120.0);
                let out_age: u32;
                asm!("call {f}", f = in(reg) age as *const () as usize, in("rsi") rope.as_mut_ptr(), inout("eax") 5u32 => out_age, clobber_abi("system"));
                out_age
            };
            assert_eq!(rope[0xEC / 4].to_bits(), got);
            ages += got - 5;
        }
        assert_eq!(ages, 2);
    }

    #[test]
    fn refuses_any_single_byte_mismatch_without_writing() {
        let image = Image::new(&SITES);
        image.refuses_other_code(&SITES, place);
    }
}
