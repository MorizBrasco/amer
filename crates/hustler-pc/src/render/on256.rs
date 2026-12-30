//! Where the engine asks for room for constants: on multiples of 256 now (`docs/PC_RENDER.md`, "Constants").
//!
//! The console takes constants from every multiple of 16 on, so that is what the engine asks its allocators for: by a number in the code in front
//! of the call. A PC card takes them on multiples of 256.
use std::sync::atomic::{AtomicUsize, Ordering::Acquire, Ordering::Release};

/// Where the multiple goes into `r8d` (`mov r8d, <it>`), and what it was.
const ASKED: [(usize, u8); 17] = [
    // Of the arena, graphics and dispatches alone in turn: a slot's constants, a copy made at once, what a function of the caller's fills in.
    (0x4D9_F530, 16),
    (0x4EE_CCD0, 16),
    (0x3_78DD, 16),
    (0x4_C11D, 16),
    (0x248_D6ED, 16),
    (0x248_D79D, 16),
    // Counts, flags and offsets kept with a draw, which a later call binds.
    (0x49_474F, 16),
    // Of the frame heaps, 16 to 736 bytes at a time. (1 is "any"; they give multiples of 16 then.)
    (0x1F_1CE2, 1),
    (0x22_A4DE, 1),
    (0x22_A572, 1),
    (0x22_FAFB, 1),
    (0x2A_8A99, 1),
    (0x2E_AD44, 1),
    (0x3A_E752, 1),
    (0x2BD_271A, 1),
    (0x501_7CC8, 1),
    (0x52E_52A0, 1),
];
/// One more asks a function that says "any" for all its callers: this call of it goes to [`from_the_top`]. (224 bytes for a draw, beside a list
/// that needs no multiple.)
const THROUGH: (usize, [u8; 5]) = (0x39F_2261, [0xE8, 0x5A, 0xF7, 0x43, 0x01]);
/// The frame heaps' allocator: bytes, whether from the top down, whose, the multiple, which heap.
const ALLOCATOR: usize = 0x3_1E30;

static ALLOCATE: AtomicUsize = AtomicUsize::new(0);

extern "system" fn from_the_top(bytes: usize, whose: u32, heap: u32) -> usize {
    // SAFETY: the engine's allocator, which has these arguments.
    let allocate: extern "system" fn(usize, u8, u32, usize, u32) -> usize = unsafe { std::mem::transmute(ALLOCATE.load(Acquire)) };
    allocate(bytes, 1, whose, 256, heap)
}

const fn ask(multiple: u32) -> [u8; 6] {
    let m = multiple.to_le_bytes();
    [0x41, 0xB8, m[0], m[1], m[2], m[3]]
}

/// # Safety
/// As [`super::hooks::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    ALLOCATE.store(base + ALLOCATOR, Release);
    // SAFETY: the caller's: code of the image that nobody runs yet; each place is compared before it is changed.
    unsafe {
        for (place, was) in ASKED {
            larp_loader::patch(base + place, &ask(was.into()), &ask(256)).map_err(|e| format!("the room for constants at {place:#x}: {e}"))?;
        }
        larp_loader::call_site(base + THROUGH.0, &THROUGH.1, from_the_top as *const () as usize)
            .map_err(|e| format!("the room for constants at {:#x}: {e}", THROUGH.0))
    }
}

/// The places and what stands there.
#[cfg(test)]
pub(super) fn places() -> Vec<(usize, &'static [u8])> {
    const ANY: [u8; 6] = ask(1);
    const SIXTEEN: [u8; 6] = ask(16);
    ASKED.iter().map(|&(place, was)| (place, if was == 1 { &ANY[..] } else { &SIXTEEN[..] })).chain([(THROUGH.0, &THROUGH.1[..])]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "system" fn allocator(bytes: usize, down: u8, whose: u32, multiple: usize, heap: u32) -> usize {
        assert_eq!((bytes, down, whose, multiple, heap), (224, 1, 3, 256, 2));
        0x5000
    }

    #[test]
    fn what_says_any_for_all_says_256_for_this_one() {
        ALLOCATE.store(allocator as *const () as usize, Release);
        assert_eq!(from_the_top(224, 3, 2), 0x5000);
        assert_eq!((ask(16), ask(256)), ([0x41, 0xB8, 16, 0, 0, 0], [0x41, 0xB8, 0, 1, 0, 0]));
    }
}
