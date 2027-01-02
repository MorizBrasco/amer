// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) EngineHook / Tequila / Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! RT BVH dynamic-piece defragmentation and SSE TLAS instance-row writer (`LARP_PC_BVH_MEM_EH=0` disables).
//!
//! Adapted from EngineHook `dfd0ad8` (`create/bvh-memory`, GPL-3.0-or-later) via Tequila v2.0.0:
//! * **Piece defragmentation (`Rays::instead_of_piece`):** allocates dynamic RTAS pieces from our shared
//!   `structures` [`Field`] so gaps left after initial load can be filled by other structures instead of
//!   pinning whole blocks of the engine's private stretch (-20 to -60 MiB VRAM fragmentation).
//! * **SSE TLAS instance-row writer (`write_rows`):** replaces the engine's scalar loop at `+0x7_5802`
//!   with SSE matrix transpose + packed 64-byte `D3D12_RAYTRACING_INSTANCE_DESC` writes (bit-exact).
use std::arch::x86_64::{
    _mm_loadu_ps, _mm_movehl_ps, _mm_movelh_ps, _mm_set_epi64x, _mm_storeu_ps, _mm_storeu_si128, _mm_unpackhi_ps, _mm_unpacklo_ps,
};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use super::{Rays, Taken};

fn enabled_from(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// `LARP_PC_BVH_MEM_EH=0`: the engine deals out its stretch and writes its instance lists by itself.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = enabled_from(std::env::var("LARP_PC_BVH_MEM_EH").ok().as_deref());
        if !on {
            tracing::info!("PC renderer: BVH piece defrag & SSE instance writer disabled (LARP_PC_BVH_MEM_EH=0)");
        }
        on
    })
}

impl Rays {
    /// Allocates a dynamic RTAS piece from the shared `structures` field instead of the engine's isolated stretch.
    /// Returns `None` to fall back to the engine's own allocator if disabled or out of room.
    pub(crate) fn instead_of_piece(&self, bytes: u64) -> Option<u64> {
        if on() { self.among_others(bytes) } else { None }
    }

    fn among_others(&self, bytes: u64) -> Option<u64> {
        if bytes == 0 {
            return None;
        }
        let stretch = self.dealt.lock().unwrap_or_else(|e| e.into_inner()).last()?.0;
        let at = self.structures.take(bytes).ok()?;
        self.counts.taken.fetch_add(1, Relaxed);
        self.notes("taken for a piece", at, bytes);
        self.taken().insert(at, Taken { len: bytes, instead: Some(stretch), ..Default::default() });
        Some(self.structures.va + at)
    }
}

/// Engine RT instance source entry (0x60 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct Source {
    columns: [[f32; 4]; 4],
    number: u32,
    _unused: u32,
    word: u64,
    address: u64,
    _rest: u64,
}

/// Engine TLAS instance-list build request.
#[repr(C)]
struct Request {
    sources: *const Source,
    _to: u64,
    count: u32,
    _flags: u32,
    structures: u64,
}

const _: () = assert!(size_of::<Source>() == 0x60 && std::mem::offset_of!(Source, word) == 0x48 && std::mem::offset_of!(Source, address) == 0x50);
const _: () = assert!(std::mem::offset_of!(Request, count) == 0x10 && std::mem::offset_of!(Request, structures) == 0x18);

const COUNT: u32 = (1 << 26) - 1;
const PLACE: u32 = (1 << 24) - 1;
const STRUCTURES: u64 = (1 << 35) - 1;

/// Cached API flags shifted into bits 24..31 for each 5-bit engine flag value.
static FLAGS: [AtomicU32; 32] = [const { AtomicU32::new(0) }; 32];

/// Bit-exact SSE replacement for the engine's TLAS `D3D12_RAYTRACING_INSTANCE_DESC` writer loop.
///
/// # Safety
/// `request` points to a valid engine request and `to` has room for up to `count & COUNT` 64-byte descriptors.
unsafe extern "system" fn write_rows(request: *const Request, to: *mut f32) -> u32 {
    // SAFETY: the caller's; inputs and output are not guaranteed 16-byte aligned.
    unsafe {
        let Request { sources, count, structures, .. } = request.read_unaligned();
        let mut written = 0;
        for i in 0..(count & COUNT) as usize {
            let source = sources.add(i);
            let word = (&raw const (*source).word).read_unaligned();
            if word >> 24 & structures & STRUCTURES == 0 {
                continue;
            }
            // Bit-exact transpose (no FP arithmetic — preserves NaNs and signed zeros identically).
            let from: *const f32 = (&raw const (*source).columns).cast();
            let [x, y, z, w] = [0, 4, 8, 12].map(|n| _mm_loadu_ps(from.add(n)));
            let (xy, zw) = (_mm_unpacklo_ps(x, y), _mm_unpacklo_ps(z, w));
            let last = _mm_movelh_ps(_mm_unpackhi_ps(x, y), _mm_unpackhi_ps(z, w));
            let number = (&raw const (*source).number).read_unaligned();
            let address = (&raw const (*source).address).read_unaligned();
            let place = word as u32 & PLACE | FLAGS[(word >> 59) as usize].load(Relaxed);
            let row = to.add(16 * written as usize);
            _mm_storeu_ps(row, _mm_movelh_ps(xy, zw));
            _mm_storeu_ps(row.add(4), _mm_movehl_ps(zw, xy));
            _mm_storeu_ps(row.add(8), last);
            _mm_storeu_si128(row.add(12).cast(), _mm_set_epi64x(address as i64, (u64::from(place) << 32 | u64::from(number)) as i64));
            written += 1;
        }
        written
    }
}

/// Engine loop RVA (`rsi` = request, `r12` = dst, `ebx` = written count) and post-loop join point.
const LOOP: usize = 0x7_5802;
const BEHIND: usize = 0x7_58DB;
#[rustfmt::skip]
const CODE: [u8; 179] = [
    0x45, 0x31, 0xED, 0x31, 0xED, 0x31, 0xDB, 0xC5, 0xF8, 0x57, 0xC0, 0xC5, 0xFC, 0x11, 0x44, 0x24, 0x40, 0xC5, 0xFC, 0x11, 0x44, 0x24, 0x30,
    0x4C, 0x8B, 0x36, 0x4F, 0x8B, 0x7C, 0x2E, 0x48, 0x4C, 0x89, 0xF9, 0x48, 0xC1, 0xE9, 0x18, 0x48, 0x23, 0x4E, 0x18, 0x48, 0xC1, 0xE1, 0x1D,
    0x74, 0x69, 0x4B, 0x8D, 0x14, 0x2E, 0x48, 0x8D, 0x4C, 0x24, 0x30, 0xC5, 0xF8, 0x77, 0xE8, 0xED, 0x75, 0x53, 0x05, 0x43, 0x8B, 0x44, 0x2E,
    0x40, 0x44, 0x89, 0xFF, 0x49, 0xC1, 0xEF, 0x3B, 0x44, 0x89, 0xF9, 0x81, 0xE7, 0xFF, 0xFF, 0xFF, 0x00, 0x89, 0x44, 0x24, 0x60, 0xE8, 0x4F,
    0x76, 0x53, 0x05, 0x0F, 0xB6, 0xC0, 0xC1, 0xE0, 0x18, 0x09, 0xF8, 0x89, 0x44, 0x24, 0x64, 0x4B, 0x8B, 0x44, 0x2E, 0x50, 0x48, 0x89, 0x44,
    0x24, 0x68, 0x89, 0xD8, 0xFF, 0xC3, 0xC5, 0xFC, 0x10, 0x44, 0x24, 0x30, 0x48, 0xC1, 0xE0, 0x06, 0xC4, 0xC1, 0x7C, 0x11, 0x04, 0x04, 0xC5,
    0xFC, 0x10, 0x44, 0x24, 0x50, 0xC4, 0xC1, 0x7C, 0x11, 0x44, 0x04, 0x20, 0x8B, 0x46, 0x10, 0x89, 0xC1, 0x48, 0xFF, 0xC5, 0x49, 0x83, 0xC5,
    0x60, 0x81, 0xE1, 0xFF, 0xFF, 0xFF, 0x03, 0x48, 0x39, 0xCD, 0x0F, 0x82, 0x56, 0xFF, 0xFF, 0xFF, 0xEB, 0x26,
];
const OVER: usize = 23;
const CALL: usize = 6;
const AIMLESS: [u8; 5] = [0xE8, 0, 0, 0, 0];

/// Installs [`write_rows`] over the engine's TLAS instance loop if enabled and all 179 bytes match.
///
/// # Safety
/// The game image is mapped at `base` and none of its code runs yet.
pub(in crate::render) unsafe fn install(base: usize, flags: extern "system" fn(u32) -> u64) {
    if !on() {
        return;
    }
    // SAFETY: the caller's.
    match unsafe { over_the_loop(base, flags) } {
        Ok(()) => tracing::info!("PC renderer: BVH piece defrag & SSE TLAS instance writer installed (LARP_PC_BVH_MEM_EH=0 disables)"),
        Err(why) => tracing::warn!("PC renderer: keeping engine TLAS instance loop: {why}"),
    }
}

unsafe fn over_the_loop(base: usize, flags: extern "system" fn(u32) -> u64) -> Result<(), String> {
    let at = base + LOOP;
    // SAFETY: the caller's.
    if unsafe { std::slice::from_raw_parts(at as *const u8, CODE.len()) } != CODE {
        return Err(format!("other code at +{LOOP:#x}"));
    }
    for (of, to) in FLAGS.iter().enumerate() {
        to.store((flags(of as u32) as u32) << 24, Relaxed);
    }
    let mut new = [0xCC; OVER];
    // mov rcx, rsi; mov rdx, r12; call write_rows; mov ebx, eax; jmp BEHIND
    new[..CALL].copy_from_slice(&[0x48, 0x89, 0xF1, 0x4C, 0x89, 0xE2]);
    new[CALL..CALL + 5].copy_from_slice(&AIMLESS);
    new[CALL + 5..CALL + 8].copy_from_slice(&[0x89, 0xC3, 0xE9]);
    new[CALL + 8..CALL + 12].copy_from_slice(&((BEHIND - LOOP - CALL - 12) as u32).to_le_bytes());
    // SAFETY: verified whole instructions; nothing jumps inside `[LOOP, LOOP + OVER)`.
    unsafe {
        larp_loader::patch(at, &CODE[..OVER], &new).map_err(|e| format!("the loop: {e}"))?;
        larp_loader::call_site(at + CALL, &AIMLESS, write_rows as *const () as usize).map_err(|e| {
            let back = larp_loader::patch(at, &new, &CODE[..OVER]);
            format!("the call: {e}{}", if back.is_err() { ", and its bytes are not back" } else { "" })
        })
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};

    use super::super::super::field::FRAMES;
    use super::super::super::mapper::Mapper;
    use super::super::super::testgpu::Gpu;
    use super::*;

    const TURN: usize = 0x55A_CE30;
    const KNOWS_FLAGS: usize = 0x55A_CEB0;
    const THUNK: usize = 0x100;
    const MIB: u64 = 1 << 20;

    fn rays() -> Option<(Gpu, Rays)> {
        let gpu = Gpu::get()?;
        let rays = Rays::new(&gpu.device, &Mapper::new(&gpu.device).unwrap()).expect("structures for rays");
        Some((gpu, rays))
    }

    fn chance(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    fn put(at: usize, bytes: &[u8]) {
        // SAFETY: executable test memory not currently running.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
    }

    fn jump(to: usize) -> Vec<u8> {
        [&[0xFF, 0x25, 0, 0, 0, 0][..], &to.to_le_bytes()].concat()
    }

    type Loop = unsafe extern "system" fn(*const Request, *mut f32) -> u32;

    fn callable(base: usize) -> Loop {
        let mut before = vec![0x53, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x48, 0x81, 0xEC, 0xC8, 0, 0, 0];
        before.extend([0x48, 0x89, 0xCE, 0x49, 0x89, 0xD4, 0x8B, 0x46, 0x10, 0xE9]);
        before.extend(((LOOP - THUNK - before.len() - 4) as u32).to_le_bytes());
        put(base + THUNK, &before);
        put(
            base + BEHIND,
            &[0x89, 0xD8, 0xC5, 0xF8, 0x77, 0x48, 0x81, 0xC4, 0xC8, 0, 0, 0, 0x41, 0x5F, 0x41, 0x5E, 0x41, 0x5D, 0x41, 0x5C, 0x5F, 0x5E, 0x5D, 0x5B, 0xC3],
        );
        // SAFETY: freshly written ABI-preserving thunk.
        unsafe { std::mem::transmute(base + THUNK) }
    }

    extern "system" fn turn(to: *mut [u32; 12], columns: *const [u32; 16]) {
        // SAFETY: test-allocated buffers.
        unsafe { to.write_unaligned(std::array::from_fn(|i| columns.read_unaligned()[i % 4 * 4 + i / 4])) };
    }

    extern "system" fn api_flags(of: u32) -> u64 {
        let side = if of & 4 != 0 { 1 } else { u64::from(of >> 2 & 2) };
        side | if of & 1 != 0 { 4 } else { u64::from(of << 2 & 8) }
    }

    fn image() -> usize {
        // SAFETY: test-owned executable reservation.
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), 0x55B_0000, MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
            assert_ne!(base, 0);
            for (at, bytes) in [(0, 0x1000), (LOOP, 0x200), (TURN, 0x200)] {
                assert!(!VirtualAlloc((base + at) as *const _, bytes, MEM_COMMIT, PAGE_EXECUTE_READWRITE).is_null());
            }
            put(base + LOOP, &CODE);
            put(base + TURN, &jump(turn as *const () as usize));
            put(base + KNOWS_FLAGS, &jump(api_flags as *const () as usize));
            base
        }
    }

    fn instances(count: usize, share: u64, seed: &mut u64) -> Vec<Source> {
        let one = |_| {
            let columns = std::array::from_fn(|_| std::array::from_fn(|_| f32::from_bits(chance(seed) as u32)));
            let goes = if chance(seed) % 100 < share { 1 } else { chance(seed) << 1 & STRUCTURES };
            Source {
                columns,
                number: chance(seed) as u32,
                _unused: chance(seed) as u32,
                word: chance(seed) & u64::from(PLACE) | goes << 24 | chance(seed) << 59,
                address: chance(seed),
                _rest: chance(seed),
            }
        };
        (0..count).map(one).collect()
    }

    fn request(of: &[Source], structures: u64) -> Request {
        Request { sources: of.as_ptr(), _to: 0, count: 0x1400_0000 | of.len() as u32, _flags: 0, structures }
    }

    #[test]
    fn env_switch_defaults_on_and_honors_disable() {
        assert!([None, Some(""), Some("1"), Some("on")].into_iter().all(enabled_from));
        assert!([Some("0"), Some("off"), Some("FALSE"), Some(" no ")].into_iter().all(|v| !enabled_from(v)));
    }

    #[test]
    fn our_rows_are_those_of_the_engines_loop() {
        let base = image();
        let engine = callable(base);
        let mut seed = 0x9E37_79B9_7F4A_7C15;
        let mut cases = Vec::new();
        let mut rows = 0;
        for turn in 0..300 {
            let of = instances(chance(&mut seed) as usize % 70 + 1, 40, &mut seed);
            let structures = [1, u64::MAX, 1 << 34, 1 << 35, 0][turn % 5];
            let mut to = vec![0xA5A5_A5A5u32; 16 * of.len() + 17];
            // SAFETY: test-owned request and buffer.
            let count = unsafe { engine(&request(&of, structures), to[1..].as_mut_ptr().cast()) };
            assert!(to[1 + 16 * count as usize..].iter().all(|&w| w == 0xA5A5_A5A5));
            rows += count;
            cases.push((of, structures, count, to));
        }
        assert!(rows > 3000, "{rows}");
        // SAFETY: test image not executing.
        unsafe { over_the_loop(base, api_flags) }.unwrap();
        put(base + LOOP + OVER, &[0xCC; CODE.len() - OVER]);
        for (of, structures, count, want) in cases {
            let mut to = vec![0xA5A5_A5A5u32; want.len()];
            // SAFETY: as above.
            assert_eq!(unsafe { engine(&request(&of, structures), to[1..].as_mut_ptr().cast()) }, count);
            assert!(to == want);
        }
        // SAFETY: test-owned reservation.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn other_code_in_the_loops_place_stays_as_it_is() {
        let base = image();
        for at in [0, OVER - 1, OVER, CODE.len() - 1] {
            let mut other = CODE;
            other[at] ^= 1;
            put(base + LOOP, &other);
            // SAFETY: test image not executing.
            unsafe {
                assert!(over_the_loop(base, api_flags).is_err());
                install(base, api_flags);
                assert_eq!(std::slice::from_raw_parts((base + LOOP) as *const u8, CODE.len()), other);
            }
        }
        // SAFETY: test-owned reservation.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn a_structure_in_place_of_a_piece_is_given_back_by_itself_or_with_the_stretch() {
        let Some((gpu, r)) = rays() else { return };
        let before = r.structures.bytes();
        assert_eq!(r.among_others(1000), None, "the engine has no stretch of ours");
        let stretch = r.take_stretch(64 * MIB).unwrap();
        assert_eq!(r.among_others(0), None);
        let [a, b, c] = [1000, 3 * MIB, 256].map(|bytes| r.among_others(bytes).unwrap());
        for (at, bytes) in [(a, 1000), (b, 3 * MIB), (c, 256)] {
            assert!(r.holds(at) && !(stretch..stretch + 64 * MIB).contains(&at) && at % super::super::ALIGN == 0);
            assert_eq!(r.at(at), Some((bytes, None)));
        }
        assert!(r.line().ends_with("; 3 MiB among all others in place of pieces"), "{}", r.line());
        assert!(r.given_back(a, "test"), "the engine's own function must not hear of it");
        assert!(r.at(a).is_none());
        (1..FRAMES).for_each(|_| r.frame());
        assert_ne!(r.among_others(1000), Some(a));
        r.frame();
        assert_eq!(r.among_others(1000), Some(a));
        // Freeing the stretch also retires all pieces allocated in place of it, without touching unrelated structures.
        let other = r.take(4096).unwrap();
        assert!(r.given_back(stretch, "test"));
        assert!([a, b, c].iter().all(|&at| r.at(at).is_none()) && r.at(other).is_some());
        assert_eq!(r.among_others(1000), None);
        let next = r.take_stretch(32 * MIB).unwrap();
        let d = r.among_others(512).unwrap();
        assert!(r.given_back(next, "test") && r.at(d).is_none() && r.given_back(other, "test"));
        (0..=FRAMES).for_each(|_| r.frame());
        assert_eq!(r.structures.bytes().0, before.0);
        assert_eq!(r.counts.taken.load(Relaxed), r.counts.given_back.load(Relaxed));
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }

    #[test]
    fn others_lie_between_what_is_left_of_the_pieces() {
        let Some((gpu, _)) = rays() else { return };
        const BYTES: u64 = 256 << 10;
        let memory = [false, true].map(|instead| {
            let r = Rays::new(&gpu.device, &Mapper::new(&gpu.device).unwrap()).unwrap();
            let stretch = r.take_stretch(64 * MIB).unwrap();
            let piece = |i: u64| {
                if instead {
                    return r.among_others(BYTES).unwrap();
                }
                assert!(r.piece(stretch + i * BYTES, BYTES));
                stretch + i * BYTES
            };
            let pieces: Vec<_> = (0..128).map(piece).collect();
            pieces.iter().enumerate().filter(|(i, _)| i % 8 != 0).for_each(|(_, &at)| assert_eq!(r.given_back(at, "test"), instead));
            (0..=FRAMES).for_each(|_| r.frame());
            (0..112).for_each(|_| assert!(r.take(BYTES).is_some()));
            r.structures.bytes().1 / MIB
        });
        assert_eq!(memory[1], 36);
        assert!(memory[0] >= memory[1] + 24, "{memory:?}");
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }
}
